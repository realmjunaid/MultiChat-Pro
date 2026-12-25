//! A message sent from here gets its final id from the server.

use crate::early::Early;
use crate::moved::{Unread, combine};
use crate::{Result, changes, find_chat};
use app_core::MessageKey;
use rusqlite::{Transaction, params};

/// Also when the message arrived under its final id already, or is not stored at all.
pub fn renumber(tx: &Transaction, target: &MessageKey, id: &str) -> Result<()> {
    let Some(chat) = find_chat(tx, &target.chat)? else { return Ok(()) };
    if target.id == id {
        return Ok(());
    }
    // Taken out for both ids and applied again at the end, now to the one message.
    let mut early = Early::take(
        tx,
        "chat = ?1 AND id IN (?2, ?3)",
        params![chat, target.id, id],
        "chat = ?1 AND id IN (?2, ?3) AND target = ?4",
        "chat = ?1 AND id IN (?2, ?3) AND target = ?4",
        params![chat, target.id, id, target.sender],
    )?;
    early.rename_ids(id);
    if let Some(key) = changes::find(tx, chat, target)? {
        let twin = changes::find(tx, chat, &MessageKey { id: id.to_owned(), ..target.clone() })?;
        if let Some(twin) = twin {
            // Own messages are never unread, so there is nothing to count.
            combine(tx, key, twin, &mut Unread::default())?;
        }
        tx.prepare_cached("UPDATE messages SET id = ?2 WHERE key = ?1")?.execute(params![key, id])?;
    }
    tx.prepare_cached("UPDATE messages SET quote_id = ?3 WHERE quote_sender = ?1 AND quote_id = ?2")?
        .execute([&target.sender, &target.id, id])?;
    early.apply(tx)
}
