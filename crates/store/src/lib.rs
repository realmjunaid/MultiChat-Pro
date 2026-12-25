//! Chats and messages of one account, in SQLite.

mod changes;
mod early;
mod moved;
mod renumbered;
mod search;

use anyhow::{Context, Result};
use app_core::{Chat, ChatId, Delivery, Event, Kind, Message, MessageKey, Quote, Reaction};
use rusqlite::functions::FunctionFlags;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params, params_from_iter};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Step n brings a database from version n to n + 1. Never change one that has shipped; add another.
const MIGRATIONS: [&str; 2] = [include_str!("schema.sql"), include_str!("migration_2.sql")];
/// Receipts, reactions and edits can name messages that never arrive, so only the newest of each are kept.
const MAX_EARLY: i64 = 10_000;
/// Columns `read_message` expects, from `messages m JOIN chats c`.
const MESSAGE_COLUMNS: &str =
    "m.id, c.jid, m.sender, m.sender_name, m.from_me, m.timestamp, m.body, m.delivery, m.edited_at IS NOT NULL,
     m.deleted, m.quote_id, m.quote_sender, m.quote_sender_name, m.quote_from_me, m.quote_body, m.key, m.kind";

/// One per account. Reads have their own connection, so they do not wait for a running import.
pub struct Store {
    writer: Mutex<Connection>,
    reader: Mutex<Connection>,
}

impl Store {
    /// Opens or creates the database, including its parent folders.
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder).context("create account folder")?;
        }
        let mut writer = connect(path)?;
        migrate(&mut writer)?;
        let reader = connect(path)?;
        reader.pragma_update(None, "query_only", true)?;
        reader.create_scalar_function(
            "fold_contains",
            2,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |args| Ok(search::fold(args.get_raw(0).as_str()?).contains(args.get_raw(1).as_str()?)),
        )?;
        Ok(Store { writer: Mutex::new(writer), reader: Mutex::new(reader) })
    }

    /// Stores the event in one transaction; events without chat data are ignored.
    /// Returns true only when a live message from someone else was new, so the caller can notify;
    /// not when it had been deleted before it arrived.
    pub fn apply(&self, event: &Event) -> Result<bool> {
        if matches!(
            event,
            Event::Qr(_)
                | Event::Connected { .. }
                | Event::Disconnected
                | Event::LoggedOut
                | Event::Login(_)
                | Event::AvatarChanged { .. }
        ) {
            return Ok(false);
        }
        let mut writer = lock(&self.writer);
        let tx = writer.transaction()?;
        let mut notify = false;
        match event {
            Event::Message(message) => {
                let chat = chat_key(&tx, &message.chat)?;
                notify = insert_message(&tx, chat, message)? && !message.from_me;
                if notify {
                    tx.prepare_cached("UPDATE chats SET unread = unread + 1 WHERE key = ?1")?.execute([chat])?;
                }
            }
            Event::History(messages) => {
                for message in messages {
                    insert_message(&tx, chat_key(&tx, &message.chat)?, message)?;
                }
            }
            Event::ChatName { chat, name } => {
                let name = name.trim();
                if !name.is_empty() {
                    let chat = chat_key(&tx, chat)?;
                    tx.execute("UPDATE chats SET name = ?2 WHERE key = ?1", params![chat, name])?;
                }
            }
            Event::ChatUnread { chat, unread } => {
                let chat = chat_key(&tx, chat)?;
                tx.execute("UPDATE chats SET unread = ?2 WHERE key = ?1", params![chat, unread])?;
            }
            Event::Delivery { chat, ids, delivery } => {
                let chat = chat_key(&tx, chat)?;
                for id in ids {
                    apply_receipt(&tx, chat, id, *delivery)?;
                }
            }
            Event::Reaction { target, sender, sender_name, from_me, emoji, timestamp } => {
                let reaction = changes::NewReaction {
                    sender,
                    sender_name: sender_name.as_deref(),
                    from_me: *from_me,
                    emoji: emoji.as_deref().filter(|emoji| !emoji.is_empty()),
                    timestamp: *timestamp,
                };
                changes::react(&tx, chat_key(&tx, &target.chat)?, target, &reaction)?;
            }
            Event::Edited { target, body, timestamp } => {
                changes::edit(&tx, chat_key(&tx, &target.chat)?, target, body, *timestamp)?;
            }
            Event::Deleted { target } => changes::delete(&tx, chat_key(&tx, &target.chat)?, target)?,
            Event::ChatMuted { chat, until } => {
                let chat = chat_key(&tx, chat)?;
                tx.execute("UPDATE chats SET muted_until = ?2 WHERE key = ?1", params![chat, until])?;
            }
            Event::ChatMoved { from, to } => moved::merge(&tx, from, to)?,
            Event::Renumbered { target, id } => renumbered::renumber(&tx, target, id)?,
            Event::Qr(_)
            | Event::Connected { .. }
            | Event::Disconnected
            | Event::LoggedOut
            | Event::Login(_)
            | Event::AvatarChanged { .. } => {}
        }
        tx.commit()?;
        Ok(notify)
    }

    /// Chats that have messages, newest first.
    pub fn chats(&self) -> Result<Vec<Chat>> {
        let chats = keyed_chats(&lock(&self.reader), None)?;
        Ok(chats.into_iter().map(|(_, chat)| chat).collect())
    }

    /// One chat as `chats` lists it; `None` while it has no messages.
    pub fn chat(&self, id: &ChatId) -> Result<Option<Chat>> {
        Ok(keyed_chats(&lock(&self.reader), Some(id))?.pop().map(|(_, chat)| chat))
    }

    /// The name stored for a person or group, also without any messages.
    pub fn name(&self, id: &ChatId) -> Result<Option<String>> {
        let reader = lock(&self.reader);
        let mut statement = reader.prepare_cached("SELECT name FROM chats WHERE jid = ?1")?;
        Ok(statement.query_row([&id.0], |row| row.get(0)).optional()?.flatten())
    }

    pub fn message(&self, key: &MessageKey) -> Result<Option<Message>> {
        let mut found = select_messages(
            &lock(&self.reader),
            "WHERE c.jid = ?1 AND m.id = ?2 AND m.sender = ?3",
            params![key.chat.0, key.id, key.sender],
        )?;
        Ok(found.pop())
    }

    /// Every stored message with this id, in any chat.
    pub fn keys_with_id(&self, id: &str) -> Result<Vec<MessageKey>> {
        // One step in the unique index per chat. An index on ids alone would slow down every import.
        let sql = "SELECT c.jid, m.sender, m.id FROM chats c CROSS JOIN messages m ON m.chat = c.key AND m.id = ?1
                   ORDER BY m.key";
        let reader = lock(&self.reader);
        let mut statement = reader.prepare_cached(sql)?;
        let keys = statement
            .query_map([id], |row| Ok(MessageKey { chat: ChatId(row.get(0)?), sender: row.get(1)?, id: row.get(2)? }))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(keys)
    }

    /// Chats whose shown name, number or any message contains `text`, newest first.
    /// Blank text gives all chats.
    pub fn search_chats(&self, text: &str) -> Result<Vec<Chat>> {
        let text = search::fold(text.trim());
        if text.is_empty() {
            return self.chats();
        }
        let reader = lock(&self.reader);
        let (sql, query) = match search::index_query(&text) {
            Some(query) => (
                "SELECT m.chat FROM message_search s CROSS JOIN messages m ON m.key = s.rowid
                 WHERE s.message_search MATCH ?1",
                query,
            ),
            // In storage order: going chat by chat would read the file in random order.
            None => ("SELECT chat FROM messages NOT INDEXED WHERE fold_contains(body, ?1)", text.clone()),
        };
        let matches: HashSet<i64> =
            reader.prepare_cached(sql)?.query_map([query], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        let mut chats = keyed_chats(&reader, None)?;
        chats.retain(|(key, chat)| {
            matches.contains(key) || user_part(&chat.id.0).contains(&text) || search::fold(&chat.name).contains(&text)
        });
        Ok(chats.into_iter().map(|(_, chat)| chat).collect())
    }

    /// The newest `limit` messages, or those before the `(timestamp, id)` cursor; oldest first.
    /// Pass the first message of a page as the cursor for the page before it.
    pub fn messages(&self, chat: &ChatId, before: Option<(i64, String)>, limit: u32) -> Result<Vec<Message>> {
        let reader = lock(&self.reader);
        let (timestamp, key) = match before {
            Some((timestamp, id)) => (timestamp, first_key(&reader, chat, timestamp, &id)?),
            None => (i64::MAX, i64::MAX),
        };
        let mut messages = select_messages(
            &reader,
            "WHERE c.jid = ?1 AND (m.timestamp, m.key) < (?2, ?3) ORDER BY m.timestamp DESC, m.key DESC LIMIT ?4",
            params![chat.0, timestamp, key, limit],
        )?;
        // In a group, senders can share timestamp and id. A cursor means the first of them,
        // so a page that would start at a later one is extended back to the first.
        if let Some(oldest) = messages.last() {
            let first = first_key(&reader, chat, oldest.timestamp, &oldest.id)?;
            let rest = select_messages(
                &reader,
                "WHERE c.jid = ?1 AND m.timestamp = ?2 AND m.key >= ?3 AND m.key < (
                     SELECT key FROM messages
                     WHERE chat = (SELECT key FROM chats WHERE jid = ?1) AND id = ?4 AND sender = ?5)
                 ORDER BY m.key DESC",
                params![chat.0, oldest.timestamp, first, oldest.id, oldest.sender],
            )?;
            messages.extend(rest);
        }
        messages.reverse();
        Ok(messages)
    }

    /// The newest messages from others, as many as the chat's unread count; oldest first.
    pub fn unread_messages(&self, chat: &ChatId) -> Result<Vec<Message>> {
        let mut messages = select_messages(
            &lock(&self.reader),
            "WHERE c.jid = ?1 AND m.from_me = 0 ORDER BY m.timestamp DESC, m.key DESC
             LIMIT (SELECT unread FROM chats WHERE jid = ?1)",
            [&chat.0],
        )?;
        messages.reverse();
        Ok(messages)
    }

    pub fn mark_read(&self, chat: &ChatId) -> Result<()> {
        // Looking first keeps opening a read chat from waiting for an import.
        let unread: Option<bool> = lock(&self.reader)
            .prepare_cached("SELECT unread > 0 FROM chats WHERE jid = ?1")?
            .query_row([&chat.0], |row| row.get(0))
            .optional()?;
        if unread == Some(true) {
            lock(&self.writer).execute("UPDATE chats SET unread = 0 WHERE jid = ?1", [&chat.0])?;
        }
        Ok(())
    }

    /// Own messages still waiting to be sent, oldest first.
    pub fn pending(&self) -> Result<Vec<Message>> {
        select_messages(
            &lock(&self.reader),
            "WHERE m.from_me = 1 AND m.delivery = 1 AND m.deleted = 0 ORDER BY m.timestamp, m.key",
            [],
        )
    }

    /// Every `@lid` address of a person that is stored as a chat or as the sender of a message or reaction.
    pub fn lid_addresses(&self) -> Result<Vec<ChatId>> {
        // Jumps from one sender to the next in the index, instead of reading every message.
        let sql = "WITH RECURSIVE
                authors (jid) AS (
                    SELECT min(sender) FROM messages
                    UNION ALL
                    SELECT (SELECT min(sender) FROM messages WHERE sender > jid) FROM authors WHERE jid IS NOT NULL),
                reactors (jid) AS (
                    SELECT min(sender) FROM reactions
                    UNION ALL
                    SELECT (SELECT min(sender) FROM reactions WHERE sender > jid) FROM reactors WHERE jid IS NOT NULL)
             SELECT jid FROM (SELECT jid FROM chats UNION SELECT jid FROM authors UNION SELECT jid FROM reactors)
             WHERE jid GLOB '*@lid' ORDER BY jid";
        let reader = lock(&self.reader);
        let mut statement = reader.prepare_cached(sql)?;
        let addresses = statement.query_map([], |row| row.get(0).map(ChatId))?.collect::<rusqlite::Result<_>>()?;
        Ok(addresses)
    }

    /// Sum over the chats that `chats` lists.
    pub fn total_unread(&self) -> Result<u32> {
        let sql = "SELECT coalesce(sum(unread), 0) FROM chats c
                   WHERE unread > 0 AND EXISTS (SELECT 1 FROM messages WHERE chat = c.key)";
        Ok(lock(&self.reader).prepare_cached(sql)?.query_row([], |row| row.get(0))?)
    }
}

/// A panic elsewhere rolls its transaction back, so the connection stays usable.
fn lock(connection: &Mutex<Connection>) -> MutexGuard<'_, Connection> {
    connection.lock().unwrap_or_else(PoisonError::into_inner)
}

fn connect(path: &Path) -> Result<Connection> {
    let db = Connection::open(path).context("open chat database")?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    db.pragma_update(None, "synchronous", "FULL")?;
    db.pragma_update(None, "cache_size", -1024)?; // KiB
    db.set_prepared_statement_cache_capacity(32);
    db.pragma_update(None, "journal_size_limit", 4 * 1024 * 1024)?;
    Ok(db)
}

/// All steps happen in one transaction: when one fails, the file stays as it was.
fn migrate(db: &mut Connection) -> Result<()> {
    if schema_version(db)? == MIGRATIONS.len() {
        return Ok(());
    }
    // Takes the write lock first, then looks again: another process may have been faster.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version = schema_version(&tx)?;
    let steps = MIGRATIONS.get(version..).context("chat database was made by a newer version of the app")?;
    for step in steps {
        tx.execute_batch(step).context("update chat database")?;
    }
    tx.pragma_update(None, "user_version", MIGRATIONS.len() as i64)?;
    tx.commit()?;
    Ok(())
}

fn schema_version(db: &Connection) -> Result<usize> {
    let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    usize::try_from(version).context("chat database has an unknown version")
}

fn find_chat(tx: &Transaction, chat: &ChatId) -> Result<Option<i64>> {
    Ok(tx
        .prepare_cached("SELECT key FROM chats WHERE jid = ?1")?
        .query_row([&chat.0], |row| row.get(0))
        .optional()?)
}

/// Finds the chat, adding it when unknown.
fn chat_key(tx: &Transaction, chat: &ChatId) -> Result<i64> {
    if let Some(key) = find_chat(tx, chat)? {
        return Ok(key);
    }
    tx.execute("INSERT INTO chats (jid) VALUES (?1)", [&chat.0])?;
    Ok(tx.last_insert_rowid())
}

/// Returns false when the message was already stored or deleted. A repeated one can only
/// advance its delivery, or bring an edit or deletion that was missed.
fn insert_message(tx: &Transaction, chat: i64, message: &Message) -> Result<bool> {
    let quote = message.quote.as_ref();
    let added = tx
        .prepare_cached(
            "INSERT INTO messages (chat, sender, id, sender_name, from_me, timestamp, body, delivery,
                 quote_id, quote_sender, quote_sender_name, quote_from_me, quote_body, kind)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14) ON CONFLICT DO NOTHING",
        )?
        .execute(params![
            chat,
            message.sender,
            message.id,
            message.sender_name,
            message.from_me,
            message.timestamp,
            message.body,
            delivery_code(message.delivery),
            quote.map(|q| &q.id),
            quote.map(|q| &q.sender),
            quote.and_then(|q| q.sender_name.as_ref()),
            quote.map(|q| q.from_me),
            quote.map(|q| &q.body),
            kind_code(message.kind),
        ])?;
    let target = message.key();
    if added == 0 {
        if message.from_me {
            advance_stored(tx, chat, &message.id, message.delivery)?;
        }
        if message.deleted {
            changes::delete(tx, chat, &target)?;
        } else if message.edited {
            changes::edit(tx, chat, &target, &message.body, message.timestamp)?;
        }
        return Ok(false);
    }
    let key = tx.last_insert_rowid();
    if message.deleted {
        changes::wipe(tx, key)?;
    } else if message.edited {
        changes::store_edit(tx, key, &message.body, message.timestamp)?;
    } else {
        changes::index(tx, key, &message.body)?;
    }
    let deleted = changes::apply_early(tx, chat, key, &target)? || message.deleted;
    if message.from_me {
        let early = tx
            .prepare_cached("DELETE FROM early_receipts WHERE chat = ?1 AND id = ?2 RETURNING delivery")?
            .query_row(params![chat, message.id], |row| read_delivery(row, 0))
            .optional()?;
        if let Some(delivery) = early {
            advance_stored(tx, chat, &message.id, delivery)?;
        }
    }
    Ok(!deleted)
}

fn apply_receipt(tx: &Transaction, chat: i64, id: &str, delivery: Delivery) -> Result<()> {
    if advance_stored(tx, chat, id, delivery)? {
        return Ok(());
    }
    let early = tx
        .prepare_cached("SELECT delivery FROM early_receipts WHERE chat = ?1 AND id = ?2")?
        .query_row(params![chat, id], |row| read_delivery(row, 0))
        .optional()?;
    let delivery = early.map_or(delivery, |early| advance(early, delivery));
    tx.prepare_cached(
        "INSERT INTO early_receipts (chat, id, delivery) VALUES (?1, ?2, ?3)
         ON CONFLICT DO UPDATE SET delivery = excluded.delivery",
    )?
    .execute(params![chat, id, delivery_code(delivery)])?;
    prune_early(tx, "early_receipts")
}

fn prune_early(tx: &Transaction, table: &str) -> Result<()> {
    tx.prepare_cached(&format!("DELETE FROM {table} WHERE key <= (SELECT max(key) FROM {table}) - ?1"))?
        .execute([MAX_EARLY])?;
    Ok(())
}

/// Returns false when no own message has this id.
fn advance_stored(tx: &Transaction, chat: i64, id: &str, delivery: Delivery) -> Result<bool> {
    let stored = tx
        .prepare_cached("SELECT key, delivery FROM messages WHERE chat = ?1 AND id = ?2 AND from_me = 1")?
        .query_row(params![chat, id], |row| Ok((row.get::<_, i64>(0)?, read_delivery(row, 1)?)))
        .optional()?;
    let Some((key, current)) = stored else { return Ok(false) };
    let next = advance(current, delivery);
    if next != current {
        tx.prepare_cached("UPDATE messages SET delivery = ?2 WHERE key = ?1")?
            .execute(params![key, delivery_code(next)])?;
    }
    Ok(true)
}

/// Never goes backwards, except that a waiting message can fail.
fn advance(current: Delivery, new: Delivery) -> Delivery {
    match (current, new) {
        (Delivery::Pending, Delivery::Failed) => Delivery::Failed,
        _ => current.max(new),
    }
}

/// Stored on disk: never renumber.
fn delivery_code(delivery: Delivery) -> i64 {
    match delivery {
        Delivery::Failed => 0,
        Delivery::Pending => 1,
        Delivery::Sent => 2,
        Delivery::Delivered => 3,
        Delivery::Read => 4,
    }
}

fn read_delivery(row: &Row, column: usize) -> rusqlite::Result<Delivery> {
    Ok(match row.get(column)? {
        0 => Delivery::Failed,
        1 => Delivery::Pending,
        2 => Delivery::Sent,
        3 => Delivery::Delivered,
        4 => Delivery::Read,
        code => return Err(rusqlite::Error::IntegralValueOutOfRange(column, code)),
    })
}

/// Stored on disk, also by `migration_2.sql`: never renumber.
fn kind_code(kind: Kind) -> i64 {
    match kind {
        Kind::Text => 0,
        Kind::Photo => 1,
        Kind::Video => 2,
        Kind::Voice => 3,
        Kind::Audio => 4,
        Kind::Document => 5,
        Kind::Sticker => 6,
        Kind::Other => 7,
    }
}

fn read_kind(row: &Row, column: usize) -> rusqlite::Result<Kind> {
    Ok(match row.get(column)? {
        0 => Kind::Text,
        1 => Kind::Photo,
        2 => Kind::Video,
        3 => Kind::Voice,
        4 => Kind::Audio,
        5 => Kind::Document,
        6 => Kind::Sticker,
        7 => Kind::Other,
        code => return Err(rusqlite::Error::IntegralValueOutOfRange(column, code)),
    })
}

/// Key of the first stored message with this timestamp and id; 0, before all, when there is none.
fn first_key(db: &Connection, chat: &ChatId, timestamp: i64, id: &str) -> Result<i64> {
    let sql = "SELECT coalesce(min(key), 0) FROM messages
               WHERE chat = (SELECT key FROM chats WHERE jid = ?1) AND id = ?2 AND timestamp = ?3";
    Ok(db.prepare_cached(sql)?.query_row(params![chat.0, id, timestamp], |row| row.get(0))?)
}

fn select_messages(db: &Connection, rest: &str, params: impl rusqlite::Params) -> Result<Vec<Message>> {
    let sql = format!("SELECT {MESSAGE_COLUMNS} FROM messages m JOIN chats c ON c.key = m.chat {rest}");
    let mut statement = db.prepare_cached(&sql)?;
    let rows: Vec<(i64, Message)> = statement
        .query_map(params, |row| Ok((row.get("key")?, read_message(row)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let (keys, mut messages): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
    add_reactions(db, &keys, &mut messages)?;
    Ok(messages)
}

/// Fills the reactions of all messages with one query, oldest first.
fn add_reactions(db: &Connection, keys: &[i64], messages: &mut [Message]) -> Result<()> {
    if keys.is_empty() {
        return Ok(());
    }
    let places: HashMap<i64, usize> = keys.iter().enumerate().map(|(place, key)| (*key, place)).collect();
    let mut statement = db.prepare_cached(
        "SELECT message, sender, sender_name, from_me, emoji FROM reactions
         WHERE message IN (SELECT value FROM json_each(?1)) AND emoji IS NOT NULL
         ORDER BY timestamp, sender",
    )?;
    // Numbers in a Vec print as a JSON array.
    let mut rows = statement.query([format!("{keys:?}")])?;
    while let Some(row) = rows.next()? {
        messages[places[&row.get(0)?]].reactions.push(Reaction {
            sender: row.get(1)?,
            sender_name: row.get(2)?,
            from_me: row.get(3)?,
            emoji: row.get(4)?,
        });
    }
    Ok(())
}

fn read_message(row: &Row) -> rusqlite::Result<Message> {
    Ok(Message {
        id: row.get(0)?,
        chat: ChatId(row.get(1)?),
        sender: row.get(2)?,
        sender_name: row.get(3)?,
        from_me: row.get(4)?,
        timestamp: row.get(5)?,
        body: row.get(6)?,
        delivery: read_delivery(row, 7)?,
        edited: row.get(8)?,
        deleted: row.get(9)?,
        quote: match row.get(10)? {
            Some(id) => Some(Quote {
                id,
                sender: row.get(11)?,
                sender_name: row.get(12)?,
                from_me: row.get(13)?,
                body: row.get(14)?,
            }),
            None => None,
        },
        reactions: Vec::new(),
        kind: read_kind(row, 16)?,
    })
}

/// The preview is looked up rather than stored, so it cannot disagree with the messages.
fn keyed_chats(db: &Connection, only: Option<&ChatId>) -> Result<Vec<(i64, Chat)>> {
    let filter = if only.is_some() { "WHERE c.jid = ?1" } else { "" };
    let mut statement = db.prepare_cached(&format!(
        "SELECT c.key, c.jid, c.name, c.unread, m.body, m.timestamp, c.muted_until, m.from_me, m.delivery,
             m.sender_name, m.deleted
         FROM chats c JOIN messages m ON m.key = (
             SELECT key FROM messages WHERE chat = c.key
             ORDER BY timestamp DESC, key DESC LIMIT 1)
         {filter} ORDER BY m.timestamp DESC, m.key DESC",
    ))?;
    let chats = statement
        .query_map(params_from_iter(only.map(|id| &id.0)), |row| {
            let jid: String = row.get(1)?;
            let name: Option<String> = row.get(2)?;
            let chat = Chat {
                name: name.unwrap_or_else(|| user_part(&jid).to_owned()),
                is_group: jid.ends_with("@g.us") || jid.ends_with("@group.tg"),
                last_body: row.get(4)?,
                last_timestamp: row.get(5)?,
                unread: row.get(3)?,
                id: ChatId(jid),
                muted_until: row.get(6)?,
                last_from_me: row.get(7)?,
                last_delivery: read_delivery(row, 8)?,
                last_sender_name: row.get(9)?,
                last_deleted: row.get(10)?,
            };
            Ok((row.get(0)?, chat))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(chats)
}

fn user_part(jid: &str) -> &str {
    jid.split('@').next().unwrap_or(jid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_do_not_wait_for_a_running_import() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("chats.db")).unwrap();
        let mut writer = lock(&store.writer);
        let tx = writer.transaction().unwrap();
        chat_key(&tx, &ChatId("1@s.whatsapp.net".into())).unwrap();
        // This thread holds the write lock; a read that needed it would never return.
        assert!(store.chats().unwrap().is_empty());
        assert!(store.search_chats("text").unwrap().is_empty());
        assert_eq!(store.total_unread().unwrap(), 0);
        store.mark_read(&ChatId("1@s.whatsapp.net".into())).unwrap();
    }

    #[test]
    fn changes_for_unknown_messages_are_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("chats.db")).unwrap();
        let mut writer = lock(&store.writer);
        let tx = writer.transaction().unwrap();
        let chat = chat_key(&tx, &ChatId("1@s.whatsapp.net".into())).unwrap();
        for n in 0..MAX_EARLY + 50 {
            let target = MessageKey { id: n.to_string(), ..Default::default() };
            changes::edit(&tx, chat, &target, "text", 1).unwrap();
        }
        let sql = "SELECT count(*), min(CAST(id AS INTEGER)) FROM early_changes";
        let kept: (i64, i64) = tx.query_row(sql, [], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
        assert_eq!(kept, (MAX_EARLY, 50));
    }
}
