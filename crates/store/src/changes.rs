//! Reactions, edits and deletions. Each may arrive before its message, twice, or out of order.

use crate::{Result, prune_early, search};
use app_core::MessageKey;
use rusqlite::{OptionalExtension, Transaction, params};

pub struct NewReaction<'a> {
    pub sender: &'a str,
    pub sender_name: Option<&'a str>,
    pub from_me: bool,
    /// `None` takes the reaction back.
    pub emoji: Option<&'a str>,
    pub timestamp: i64,
}

pub fn react(tx: &Transaction, chat: i64, target: &MessageKey, reaction: &NewReaction) -> Result<()> {
    if let Some(key) = find(tx, chat, target)? {
        return store_reaction(tx, key, reaction);
    }
    tx.prepare_cached(
        "INSERT INTO early_reactions (chat, id, target, sender, sender_name, from_me, emoji, timestamp)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT DO UPDATE SET emoji = excluded.emoji, timestamp = excluded.timestamp,
             sender_name = coalesce(excluded.sender_name, sender_name)
         WHERE excluded.timestamp >= timestamp",
    )?
    .execute(params![
        chat,
        target.id,
        target.sender,
        reaction.sender,
        reaction.sender_name,
        reaction.from_me,
        reaction.emoji,
        reaction.timestamp,
    ])?;
    prune_early(tx, "early_reactions")
}

pub fn edit(tx: &Transaction, chat: i64, target: &MessageKey, body: &str, timestamp: i64) -> Result<()> {
    if let Some(key) = find(tx, chat, target)? {
        return store_edit(tx, key, body, timestamp);
    }
    tx.prepare_cached(
        "INSERT INTO early_changes (chat, id, target, body, timestamp) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT DO UPDATE SET body = excluded.body, timestamp = excluded.timestamp
         WHERE body IS NOT NULL AND excluded.timestamp >= timestamp",
    )?
    .execute(params![chat, target.id, target.sender, body, timestamp])?;
    prune_early(tx, "early_changes")
}

pub fn delete(tx: &Transaction, chat: i64, target: &MessageKey) -> Result<()> {
    if let Some(key) = find(tx, chat, target)? {
        return wipe(tx, key);
    }
    tx.prepare_cached(
        "INSERT INTO early_changes (chat, id, target, body, timestamp) VALUES (?1, ?2, ?3, NULL, 0)
         ON CONFLICT DO UPDATE SET body = NULL",
    )?
    .execute(params![chat, target.id, target.sender])?;
    prune_early(tx, "early_changes")
}

/// Applies what arrived before this newly stored message. Returns true when that deleted it.
pub fn apply_early(tx: &Transaction, chat: i64, key: i64, target: &MessageKey) -> Result<bool> {
    let name = params![chat, target.id, target.sender];
    // Almost always there is nothing. Looking first matters: the statements below open a savepoint,
    // which makes FTS5 write out its buffer, and that made imports three times slower.
    let waiting: bool = tx
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM early_changes WHERE chat = ?1 AND id = ?2 AND target = ?3)
                 OR EXISTS (SELECT 1 FROM early_reactions WHERE chat = ?1 AND id = ?2 AND target = ?3)",
        )?
        .query_row(name, |row| row.get(0))?;
    if !waiting {
        return Ok(false);
    }
    let change: Option<(Option<String>, i64)> = tx
        .prepare_cached(
            "DELETE FROM early_changes WHERE chat = ?1 AND id = ?2 AND target = ?3 RETURNING body, timestamp",
        )?
        .query_row(name, |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let deleted = matches!(change, Some((None, _)));
    if deleted {
        wipe(tx, key)?;
    } else if let Some((Some(body), timestamp)) = change {
        store_edit(tx, key, &body, timestamp)?;
    }
    tx.prepare_cached(
        "INSERT INTO reactions (message, sender, sender_name, from_me, emoji, timestamp)
         SELECT m.key, e.sender, e.sender_name, e.from_me, e.emoji, e.timestamp
         FROM early_reactions e JOIN messages m ON m.key = ?4 AND m.deleted = 0
         WHERE e.chat = ?1 AND e.id = ?2 AND e.target = ?3",
    )?
    .execute(params![chat, target.id, target.sender, key])?;
    tx.prepare_cached("DELETE FROM early_reactions WHERE chat = ?1 AND id = ?2 AND target = ?3")?.execute(name)?;
    Ok(deleted)
}

/// Does nothing for a deleted message or when a newer edit is stored.
pub fn store_edit(tx: &Transaction, key: i64, body: &str, timestamp: i64) -> Result<()> {
    let changed = tx
        .prepare_cached(
            "UPDATE messages SET body = ?2, edited_at = ?3
             WHERE key = ?1 AND deleted = 0 AND coalesce(edited_at, ?3) <= ?3",
        )?
        .execute(params![key, body, timestamp])?;
    if changed > 0 {
        unindex(tx, key)?;
        index(tx, key, body)?;
    }
    Ok(())
}

/// Removes everything the message said, for good.
pub fn wipe(tx: &Transaction, key: i64) -> Result<()> {
    tx.prepare_cached(
        "UPDATE messages SET deleted = 1, body = '', kind = 0, edited_at = NULL, quote_id = NULL, quote_sender = NULL,
             quote_sender_name = NULL, quote_from_me = NULL, quote_body = NULL
         WHERE key = ?1",
    )?
    .execute([key])?;
    unindex(tx, key)?;
    tx.prepare_cached("DELETE FROM reactions WHERE message = ?1")?.execute([key])?;
    Ok(())
}

/// Removes the message itself, for a copy that is stored elsewhere.
pub fn remove(tx: &Transaction, key: i64) -> Result<()> {
    unindex(tx, key)?;
    tx.prepare_cached("DELETE FROM reactions WHERE message = ?1")?.execute([key])?;
    tx.prepare_cached("DELETE FROM messages WHERE key = ?1")?.execute([key])?;
    Ok(())
}

pub fn index(tx: &Transaction, key: i64, body: &str) -> Result<()> {
    tx.prepare_cached("INSERT INTO message_search (rowid, body) VALUES (?1, ?2)")?
        .execute(params![key, search::fold(body)])?;
    Ok(())
}

fn unindex(tx: &Transaction, key: i64) -> Result<()> {
    tx.prepare_cached("DELETE FROM message_search WHERE rowid = ?1")?.execute([key])?;
    Ok(())
}

pub fn find(tx: &Transaction, chat: i64, target: &MessageKey) -> Result<Option<i64>> {
    Ok(tx
        .prepare_cached("SELECT key FROM messages WHERE chat = ?1 AND id = ?2 AND sender = ?3")?
        .query_row(params![chat, target.id, target.sender], |row| row.get(0))
        .optional()?)
}

fn store_reaction(tx: &Transaction, key: i64, reaction: &NewReaction) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO reactions (message, sender, sender_name, from_me, emoji, timestamp)
         SELECT key, ?2, ?3, ?4, ?5, ?6 FROM messages WHERE key = ?1 AND deleted = 0
         ON CONFLICT DO UPDATE SET emoji = excluded.emoji, timestamp = excluded.timestamp,
             sender_name = coalesce(excluded.sender_name, sender_name)
         WHERE excluded.timestamp >= timestamp",
    )?
    .execute(params![
        key,
        reaction.sender,
        reaction.sender_name,
        reaction.from_me,
        reaction.emoji,
        reaction.timestamp,
    ])?;
    Ok(())
}
