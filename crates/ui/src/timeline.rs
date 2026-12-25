//! The open conversation: keeps the row model in step with messages that arrive on either end.

use std::rc::Rc;

use app_core::{Delivery, Message};
use chrono::{DateTime, TimeZone};
use slint::ModelRc;

use crate::{MessageRow, avatars::Avatars, rows::Rows, view};

pub struct Timeline {
    rows: Rc<Rows<MessageRow>>,
    is_group: bool,
    oldest: Option<Message>,
    newest: Option<Message>,
}

impl Timeline {
    /// `messages` oldest first, as the store returns them.
    pub fn new<Tz: TimeZone>(messages: &[Message], is_group: bool, now: &DateTime<Tz>) -> Self {
        Self {
            rows: Rc::new(Rows::new(rows(messages, is_group, now))),
            is_group,
            oldest: messages.first().cloned(),
            newest: messages.last().cloned(),
        }
    }

    /// Shows profile pictures beside the senders of a group.
    pub fn with_avatars(self, avatars: &Avatars) -> Self {
        self.rows.set_avatars(avatars.clone());
        avatars.listen(&self.rows);
        self
    }

    /// Give this to `AppWindow::set_messages`.
    pub fn model(&self) -> ModelRc<MessageRow> {
        self.rows.clone().into()
    }

    /// Cursor for the store's next older page.
    pub fn oldest(&self) -> Option<(i64, String)> {
        self.oldest.as_ref().map(|m| (m.timestamp, m.id.clone()))
    }

    /// Puts an older page on top. Pass the returned count to `AppWindow::invoke_older_added`.
    pub fn prepend<Tz: TimeZone>(&mut self, older: &[Message], now: &DateTime<Tz>) -> i32 {
        let Some(last) = older.last() else { return 0 };
        // The former first row may lose its date chip, tail or name.
        let first = self.rows.items().first().cloned();
        if let (Some(first), Some(mut row)) = (&self.oldest, first) {
            let place = view::message_row(Some(last), first, self.is_group, now);
            (row.first, row.date, row.sender) = (place.first, place.date, place.sender);
            self.rows.set(0, row);
        }
        self.rows.prepend(rows(older, self.is_group, now));
        self.oldest = older.first().cloned();
        if self.newest.is_none() {
            self.newest = Some(last.clone());
        }
        older.len() as i32
    }

    /// Adds a live message. Returns false, and only refreshes the tick, when it is already shown.
    pub fn push<Tz: TimeZone>(&mut self, message: &Message, now: &DateTime<Tz>) -> bool {
        if self.find(&message.id, &message.sender).is_some() {
            if message.from_me {
                self.set_delivery(std::slice::from_ref(&message.id), message.delivery);
            }
            return false;
        }
        let row = view::message_row(self.newest.as_ref(), message, self.is_group, now);
        self.rows.mark_fresh(&row);
        self.rows.push(row);
        self.newest = Some(message.clone());
        self.oldest.get_or_insert_with(|| message.clone());
        true
    }

    /// Redraws a shown message as the store has it now: edited, deleted or with other reactions.
    /// Returns false when it is not shown.
    pub fn update<Tz: TimeZone>(&self, message: &Message, now: &DateTime<Tz>) -> bool {
        let Some(i) = self.find(&message.id, &message.sender) else { return false };
        let old = self.rows.items()[i].clone();
        let mut row = view::message_row(None, message, self.is_group, now);
        (row.first, row.date, row.sender) = (old.first, old.date, old.sender);
        row.expanded = old.expanded;
        if !message.deleted && old.tick as i32 > row.tick as i32 {
            row.tick = old.tick;
        }
        self.rows.set(i, row);
        true
    }

    /// A sent message got its final id. Quotes of it follow. When the final id is shown already,
    /// the two become one. Returns whether anything changed; then also call
    /// `AppWindow::invoke_message_renumbered`.
    pub fn renumber(&mut self, old: &str, sender: &str, new: &str) -> bool {
        if old == new {
            return false;
        }
        let mut changed = false;
        if let Some(mut at) = self.find(old, sender) {
            let mut row = self.rows.items()[at].clone();
            if let Some(twin) = self.find(new, sender) {
                let tick = self.rows.items()[twin].tick;
                if !row.deleted && tick as i32 > row.tick as i32 {
                    row.tick = tick;
                }
                self.rows.remove(twin);
                at -= usize::from(twin < at);
            }
            row.id = new.into();
            self.rows.set(at, row);
            changed = true;
        }
        let quotes: Vec<_> = (self.rows.items().iter().enumerate())
            .filter(|(_, r)| r.quote.id == old && r.quote.sender_jid == sender)
            .map(|(i, _)| i)
            .collect();
        for i in quotes {
            let mut row = self.rows.items()[i].clone();
            row.quote.id = new.into();
            self.rows.set(i, row);
            changed = true;
        }
        for end in [&mut self.oldest, &mut self.newest].into_iter().flatten() {
            if end.id == old && end.sender == sender {
                end.id = new.into();
            }
        }
        changed
    }

    /// Updates ticks; never moves one backwards.
    pub fn set_delivery(&self, ids: &[String], delivery: Delivery) {
        let tick = view::delivery_tick(delivery);
        for id in ids {
            let found = self.rows.items().iter().rposition(|r| r.from_me && !r.deleted && r.id == *id);
            let Some(i) = found else { continue };
            let mut row = self.rows.items()[i].clone();
            if tick as i32 > row.tick as i32 {
                row.tick = tick;
                self.rows.set(i, row);
            }
        }
    }

    /// Row of a message, for `AppWindow::invoke_show_message`.
    pub fn find(&self, id: &str, sender: &str) -> Option<usize> {
        // Searches from the newest, where updates nearly always are.
        self.rows.items().iter().rposition(|r| r.id == id && r.sender_jid == sender)
    }

    /// Like `find`, for quotes, whose sender may be written in another form.
    pub fn find_quoted(&self, id: &str, sender: &str) -> Option<usize> {
        self.find(id, sender).or_else(|| self.rows.items().iter().rposition(|r| r.id == id))
    }

    /// The shown row, for `AppWindow::invoke_start_reply` and `invoke_start_edit`.
    pub fn row(&self, id: &str, sender: &str) -> Option<MessageRow> {
        self.find(id, sender).map(|i| self.rows.items()[i].clone())
    }
}

fn rows<Tz: TimeZone>(
    messages: &[Message],
    is_group: bool,
    now: &DateTime<Tz>,
) -> Vec<MessageRow> {
    let mut previous = None;
    messages
        .iter()
        .map(|m| view::message_row(previous.replace(m), m, is_group, now))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Tick;
    use app_core::ChatId;
    use chrono::Utc;

    fn message(id: &str, timestamp: i64, from_me: bool, delivery: Delivery) -> Message {
        Message {
            id: id.into(),
            chat: ChatId("c".into()),
            sender: "s@x".into(),
            sender_name: None,
            from_me,
            timestamp,
            body: id.into(),
            delivery,
            ..Default::default()
        }
    }

    fn ids(t: &Timeline) -> Vec<String> {
        t.rows.items().iter().map(|r| r.id.to_string()).collect()
    }

    #[test]
    fn prepend_keeps_order_and_moves_the_date_chip() {
        let now = DateTime::<Utc>::from_timestamp(1_000_000, 0).unwrap();
        let m = |id: &str, t| message(id, t, false, Delivery::Read);
        let mut t = Timeline::new(&[m("c", 999_002), m("d", 999_003)], false, &now);
        assert_eq!(t.oldest(), Some((999_002, "c".into())));
        assert_ne!(t.rows.items()[0].date, "");

        assert_eq!(t.prepend(&[m("a", 999_000), m("b", 999_001)], &now), 2);
        assert_eq!(ids(&t), ["a", "b", "c", "d"]);
        let dates: Vec<_> = t.rows.items().iter().map(|r| !r.date.is_empty()).collect();
        assert_eq!(dates, [true, false, false, false]);
        assert_eq!(t.oldest(), Some((999_000, "a".into())));
        assert_eq!(t.prepend(&[], &now), 0);
    }

    #[test]
    fn same_message_twice_is_shown_once() {
        let now = Utc::now();
        let mut t = Timeline::new(&[], false, &now);
        assert!(t.push(&message("a", 1, true, Delivery::Pending), &now));
        assert!(!t.push(&message("a", 1, true, Delivery::Sent), &now));
        assert_eq!(ids(&t), ["a"]);
        assert_eq!(t.rows.items()[0].tick, Tick::Sent);
    }

    #[test]
    fn ticks_never_go_back() {
        let now = Utc::now();
        let t = Timeline::new(&[message("a", 1, true, Delivery::Failed), message("b", 1, false, Delivery::Read)], false, &now);
        let tick = |i: usize| t.rows.items()[i].tick;
        t.set_delivery(&["a".into(), "b".into(), "missing".into()], Delivery::Read);
        t.set_delivery(&["a".into()], Delivery::Delivered);
        assert_eq!((tick(0), tick(1)), (Tick::Read, Tick::None));
    }

    #[test]
    fn update_changes_content_and_keeps_the_place() {
        let now = Utc::now();
        let m = message("a", now.timestamp(), true, Delivery::Sent);
        let t = Timeline::new(&[m.clone(), message("b", now.timestamp(), true, Delivery::Sent)], false, &now);
        t.set_delivery(&["a".into()], Delivery::Read);
        let edited = Message { body: "new".into(), edited: true, ..m.clone() };
        assert!(t.update(&edited, &now));
        let row = t.row("a", "s@x").unwrap();
        assert_eq!((row.body.as_str(), row.edited, row.tick, row.first), ("new", true, Tick::Read, true));
        assert!(!row.date.is_empty());
        assert!(t.update(&Message { deleted: true, body: String::new(), ..m.clone() }, &now));
        assert_eq!(t.row("a", "s@x").unwrap().tick, Tick::None);
        t.set_delivery(&["a".into()], Delivery::Read);
        assert_eq!(t.row("a", "s@x").unwrap().tick, Tick::None, "deleted messages have no tick");
        assert!(!t.update(&Message { sender: "other@x".into(), ..m }, &now), "an id alone is not unique");
        assert_eq!(t.find_quoted("a", "other@lid"), Some(0));
    }

    #[test]
    fn renumber_moves_the_message_and_its_quotes() {
        let now = Utc::now();
        let at = now.timestamp();
        let sent = message("r1", at, true, Delivery::Pending);
        let quote = app_core::Quote { id: "r1".into(), sender: "s@x".into(), body: "hi".into(), ..Default::default() };
        let other = app_core::Quote { sender: "else@x".into(), ..quote.clone() };
        let reply = Message { quote: Some(quote), ..message("b", at, true, Delivery::Sent) };
        let stranger = Message { quote: Some(other), ..message("c", at, true, Delivery::Sent) };
        let mut t = Timeline::new(&[sent, reply, stranger], false, &now);
        assert!(t.renumber("r1", "s@x", "77"));
        assert_eq!(ids(&t), ["77", "b", "c"]);
        assert_eq!(t.rows.items()[1].quote.id, "77");
        assert_eq!(t.rows.items()[2].quote.id, "r1", "an id alone is not unique");
        assert_eq!(t.oldest().unwrap().1, "77");
        assert!(!t.renumber("r1", "s@x", "77"), "a repeat is harmless");
        t.set_delivery(&["77".into()], Delivery::Read);
        assert_eq!(t.rows.items()[0].tick, Tick::Read);
    }

    #[test]
    fn renumber_merges_with_an_update_that_came_first() {
        let now = Utc::now();
        let at = now.timestamp();
        let mut t = Timeline::new(&[message("r1", at, true, Delivery::Pending)], false, &now);
        t.push(&message("77", at, true, Delivery::Sent), &now);
        assert!(t.renumber("r1", "s@x", "77"));
        assert_eq!(ids(&t), ["77"]);
        assert_eq!(t.rows.items()[0].tick, Tick::Sent);
        // And the other order.
        assert!(!t.push(&message("77", at, true, Delivery::Read), &now));
        assert_eq!(ids(&t), ["77"]);
        assert_eq!(t.rows.items()[0].tick, Tick::Read);
    }
}
