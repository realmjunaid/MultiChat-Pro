//! Receipts, edits, deletions and reactions that wait for their message, while names change.

use crate::changes::{self, NewReaction};
use crate::{Result, apply_receipt, read_delivery};
use app_core::{ChatId, Delivery, MessageKey};
use rusqlite::{Params, Transaction};

/// The chat is given by its key, so the one in `MessageKey` stays empty.
pub struct Early {
    receipts: Vec<(i64, String, Delivery)>,
    changes: Vec<(i64, MessageKey, Option<String>, i64)>,
    reactions: Vec<EarlyReaction>,
}

struct EarlyReaction {
    chat: i64,
    target: MessageKey,
    sender: String,
    sender_name: Option<String>,
    from_me: bool,
    emoji: Option<String>,
    timestamp: i64,
}

impl Early {
    /// Removes those that match the SQL conditions. `names` serves both edits and reactions.
    pub fn take(
        tx: &Transaction,
        receipts: &str,
        receipt_names: impl Params,
        changes: &str,
        reactions: &str,
        names: impl Params + Copy,
    ) -> Result<Early> {
        let key = |sender: String, id: String| MessageKey { chat: ChatId::default(), sender, id };
        let receipts = tx
            .prepare_cached(&format!("DELETE FROM early_receipts WHERE {receipts} RETURNING chat, id, delivery"))?
            .query_map(receipt_names, |row| Ok((row.get(0)?, row.get(1)?, read_delivery(row, 2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let changes = tx
            .prepare_cached(&format!(
                "DELETE FROM early_changes WHERE {changes} RETURNING chat, target, id, body, timestamp"
            ))?
            .query_map(names, |row| Ok((row.get(0)?, key(row.get(1)?, row.get(2)?), row.get(3)?, row.get(4)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let reactions = tx
            .prepare_cached(&format!(
                "DELETE FROM early_reactions WHERE {reactions}
                 RETURNING chat, target, id, sender, sender_name, from_me, emoji, timestamp"
            ))?
            .query_map(names, |row| {
                Ok(EarlyReaction {
                    chat: row.get(0)?,
                    target: key(row.get(1)?, row.get(2)?),
                    sender: row.get(3)?,
                    sender_name: row.get(4)?,
                    from_me: row.get(5)?,
                    emoji: row.get(6)?,
                    timestamp: row.get(7)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Early { receipts, changes, reactions })
    }

    pub fn rename_chat(&mut self, old: i64, new: i64) {
        let receipts = self.receipts.iter_mut().map(|(chat, ..)| chat);
        let changes = self.changes.iter_mut().map(|(chat, ..)| chat);
        let reactions = self.reactions.iter_mut().map(|reaction| &mut reaction.chat);
        for chat in receipts.chain(changes).chain(reactions).filter(|chat| **chat == old) {
            *chat = new;
        }
    }

    pub fn rename_senders(&mut self, old: &str, new: &str) {
        let changes = self.changes.iter_mut().map(|(_, target, ..)| &mut target.sender);
        let reactions = self.reactions.iter_mut().flat_map(|r| [&mut r.target.sender, &mut r.sender]);
        for sender in changes.chain(reactions).filter(|sender| *sender == old) {
            new.clone_into(sender);
        }
    }

    /// Makes all of them name the message `id`.
    pub fn rename_ids(&mut self, id: &str) {
        let receipts = self.receipts.iter_mut().map(|(_, old, _)| old);
        let changes = self.changes.iter_mut().map(|(_, target, ..)| &mut target.id);
        let reactions = self.reactions.iter_mut().map(|reaction| &mut reaction.target.id);
        for old in receipts.chain(changes).chain(reactions) {
            id.clone_into(old);
        }
    }

    /// As if they came now: to the message when it is stored, else they wait again.
    pub fn apply(self, tx: &Transaction) -> Result<()> {
        for (chat, id, delivery) in self.receipts {
            apply_receipt(tx, chat, &id, delivery)?;
        }
        for (chat, target, body, timestamp) in self.changes {
            match body {
                Some(body) => changes::edit(tx, chat, &target, &body, timestamp)?,
                None => changes::delete(tx, chat, &target)?,
            }
        }
        for reaction in self.reactions {
            let new = NewReaction {
                sender: &reaction.sender,
                sender_name: reaction.sender_name.as_deref(),
                from_me: reaction.from_me,
                emoji: reaction.emoji.as_deref(),
                timestamp: reaction.timestamp,
            };
            changes::react(tx, reaction.chat, &reaction.target, &new)?;
        }
        Ok(())
    }
}
