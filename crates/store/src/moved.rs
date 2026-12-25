//! One person's chat known under two addresses becomes one.

use crate::early::Early;
use crate::{Result, changes, chat_key, find_chat};
use app_core::ChatId;
use rusqlite::{Transaction, params};
use std::collections::{HashMap, HashSet};

/// Everything of chat `from` goes to `to`, and `from` as a sender becomes `to` in every chat.
pub fn merge(tx: &Transaction, from: &ChatId, to: &ChatId) -> Result<()> {
    if from == to || !is_known(tx, from)? {
        return Ok(());
    }
    let old = find_chat(tx, from)?;
    let new = match old {
        Some(_) => Some(chat_key(tx, to)?),
        None => find_chat(tx, to)?,
    };
    // Taken out first and applied again at the end: a message they wait for may be stored under the other address.
    let names = params![old, new, from.0, to.0];
    let mut early = Early::take(
        tx,
        "chat IN (?1, ?2)",
        [old, new],
        "chat IN (?1, ?2) OR target IN (?3, ?4)",
        "chat IN (?1, ?2) OR target IN (?3, ?4) OR sender = ?3",
        names,
    )?;
    if let (Some(old), Some(new)) = (old, new) {
        early.rename_chat(old, new);
    }
    early.rename_senders(&from.0, &to.0);
    rename_in_reactions_and_quotes(tx, from, to)?;
    let mut unread = Unread::default();
    rename_senders(tx, from, to, &mut unread)?;
    if let (Some(old), Some(new)) = (old, new) {
        move_messages(tx, old, new, &mut unread)?;
    }
    unread.save(tx)?;
    if let (Some(old), Some(new)) = (old, new) {
        tx.execute(
            "UPDATE chats SET name = coalesce(chats.name, o.name),
                 muted_until = coalesce(max(chats.muted_until, o.muted_until), chats.muted_until, o.muted_until)
             FROM chats o WHERE chats.key = ?2 AND o.key = ?1",
            [old, new],
        )?;
        tx.execute("DELETE FROM chats WHERE key = ?1", [old])?;
    }
    early.apply(tx)
}

/// The engine reports every person again on each start, nearly always with nothing to move.
/// So this uses an index for each place, and nothing is written when it finds none.
fn is_known(tx: &Transaction, address: &ChatId) -> Result<bool> {
    Ok(tx
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM chats WHERE jid = ?1)
                 OR EXISTS (SELECT 1 FROM messages WHERE sender = ?1)
                 OR EXISTS (SELECT 1 FROM messages WHERE quote_sender = ?1)
                 OR EXISTS (SELECT 1 FROM reactions WHERE sender = ?1)
                 OR EXISTS (SELECT 1 FROM early_changes WHERE target = ?1)
                 OR EXISTS (SELECT 1 FROM early_reactions WHERE target = ?1)
                 OR EXISTS (SELECT 1 FROM early_reactions WHERE sender = ?1)",
        )?
        .query_row([&address.0], |row| row.get(0))?)
}

fn rename_in_reactions_and_quotes(tx: &Transaction, from: &ChatId, to: &ChatId) -> Result<()> {
    tx.execute(
        "INSERT INTO reactions (message, sender, sender_name, from_me, emoji, timestamp)
         SELECT message, ?2, sender_name, from_me, emoji, timestamp FROM reactions WHERE sender = ?1
         ON CONFLICT DO UPDATE SET emoji = excluded.emoji, timestamp = excluded.timestamp,
             sender_name = coalesce(excluded.sender_name, sender_name)
         WHERE excluded.timestamp >= timestamp",
        [&from.0, &to.0],
    )?;
    tx.execute("DELETE FROM reactions WHERE sender = ?1", [&from.0])?;
    tx.execute("UPDATE messages SET quote_sender = ?2 WHERE quote_sender = ?1", [&from.0, &to.0])?;
    Ok(())
}

fn rename_senders(tx: &Transaction, from: &ChatId, to: &ChatId, unread: &mut Unread) -> Result<()> {
    let twins: Vec<(i64, i64, i64)> = tx
        .prepare_cached(
            "SELECT a.key, b.key, a.chat FROM messages a
             CROSS JOIN messages b ON b.chat = a.chat AND b.id = a.id AND b.sender = ?2
             WHERE a.sender = ?1",
        )?
        .query_map([&from.0, &to.0], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (a, b, chat) in twins {
        unread.load(tx, chat)?;
        combine(tx, a.min(b), a.max(b), unread)?;
    }
    tx.execute("UPDATE messages SET sender = ?2 WHERE sender = ?1", [&from.0, &to.0])?;
    Ok(())
}

/// Keys and times stay, and with them the place of each message.
fn move_messages(tx: &Transaction, old: i64, new: i64, unread: &mut Unread) -> Result<()> {
    unread.load(tx, old)?;
    unread.load(tx, new)?;
    let twins: Vec<(i64, i64)> = tx
        .prepare_cached(
            "SELECT a.key, b.key FROM messages a
             CROSS JOIN messages b ON b.chat = ?2 AND b.id = a.id AND b.sender = a.sender
             WHERE a.chat = ?1",
        )?
        .query_map([old, new], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (a, b) in twins {
        combine(tx, a.min(b), a.max(b), unread)?;
    }
    unread.join(old, new);
    tx.execute("UPDATE messages SET chat = ?2 WHERE chat = ?1", [old, new])?;
    Ok(())
}

/// Two copies of one message: `keep` gets the best of both, `drop` goes.
pub fn combine(tx: &Transaction, keep: i64, drop: i64, unread: &mut Unread) -> Result<()> {
    unread.combine(keep, drop);
    tx.prepare_cached(
        "UPDATE messages SET
             delivery = max(messages.delivery, d.delivery),
             sender_name = coalesce(messages.sender_name, d.sender_name),
             kind = iif(messages.kind = 0, d.kind, messages.kind),
             quote_id = iif(messages.quote_id IS NULL, d.quote_id, messages.quote_id),
             quote_sender = iif(messages.quote_id IS NULL, d.quote_sender, messages.quote_sender),
             quote_sender_name = iif(messages.quote_id IS NULL, d.quote_sender_name, messages.quote_sender_name),
             quote_from_me = iif(messages.quote_id IS NULL, d.quote_from_me, messages.quote_from_me),
             quote_body = iif(messages.quote_id IS NULL, d.quote_body, messages.quote_body)
         FROM messages d WHERE messages.key = ?1 AND d.key = ?2",
    )?
    .execute([keep, drop])?;
    let (deleted, body, edited_at): (bool, String, Option<i64>) = tx
        .prepare_cached(
            "SELECT k.deleted OR d.deleted, d.body, d.edited_at FROM messages k JOIN messages d ON d.key = ?2
             WHERE k.key = ?1",
        )?
        .query_row([keep, drop], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    if deleted {
        changes::wipe(tx, keep)?;
    } else {
        if let Some(edited_at) = edited_at {
            changes::store_edit(tx, keep, &body, edited_at)?;
        }
        tx.prepare_cached(
            "INSERT INTO reactions (message, sender, sender_name, from_me, emoji, timestamp)
             SELECT ?1, sender, sender_name, from_me, emoji, timestamp FROM reactions WHERE message = ?2
             ON CONFLICT DO UPDATE SET emoji = excluded.emoji, timestamp = excluded.timestamp,
                 sender_name = coalesce(excluded.sender_name, sender_name)
             WHERE excluded.timestamp >= timestamp",
        )?
        .execute([keep, drop])?;
    }
    changes::remove(tx, drop)
}

/// Which messages are unread, for the chats in which copies are combined.
#[derive(Default)]
pub struct Unread {
    keys: HashSet<i64>,
    /// Per chat: its unread messages, and how many more the phone counted than are stored.
    chats: HashMap<i64, (Vec<i64>, i64)>,
}

impl Unread {
    fn load(&mut self, tx: &Transaction, chat: i64) -> Result<()> {
        if self.chats.contains_key(&chat) {
            return Ok(());
        }
        let count: i64 =
            tx.prepare_cached("SELECT unread FROM chats WHERE key = ?1")?.query_row([chat], |row| row.get(0))?;
        let keys: Vec<i64> = tx
            .prepare_cached(
                "SELECT key FROM messages WHERE chat = ?1 AND from_me = 0 ORDER BY timestamp DESC, key DESC LIMIT ?2",
            )?
            .query_map([chat, count], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        self.keys.extend(&keys);
        let more = count - keys.len() as i64;
        self.chats.insert(chat, (keys, more));
        Ok(())
    }

    /// Read under one address is read.
    fn combine(&mut self, keep: i64, drop: i64) {
        let dropped = self.keys.remove(&drop);
        if !dropped {
            self.keys.remove(&keep);
        }
    }

    fn join(&mut self, old: i64, new: i64) {
        if let Some((keys, more)) = self.chats.remove(&old) {
            let joined = self.chats.entry(new).or_default();
            joined.0.extend(keys);
            joined.1 += more;
        }
    }

    fn save(self, tx: &Transaction) -> Result<()> {
        for (chat, (keys, more)) in &self.chats {
            let unread = keys.iter().filter(|key| self.keys.contains(key)).count() as i64 + more;
            tx.execute("UPDATE chats SET unread = ?2 WHERE key = ?1", [*chat, unread])?;
        }
        Ok(())
    }
}
