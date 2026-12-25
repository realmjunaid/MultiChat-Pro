//! List model that looks up a row's profile picture only when the row is shown.

use std::{
    cell::{Ref, RefCell},
    time::{Duration, Instant},
};

use slint::{Image, Model, ModelNotify, ModelTracker};

use crate::{ChatRow, MessageRow, avatars::{Avatars, Listener}};

/// How long a row counts as new. A busy PC may need a while to draw it for the first time.
const FRESH: Duration = Duration::from_millis(500);

pub trait Pictured: Clone + PartialEq + 'static {
    /// Whose picture the row shows; `None` when it shows none.
    fn jid(&self) -> Option<&str>;
    fn set_picture(&mut self, picture: Image);
    fn key(&self) -> (&str, &str);
    fn set_fresh(&mut self);
}

impl Pictured for ChatRow {
    fn jid(&self) -> Option<&str> {
        Some(&self.id)
    }
    fn key(&self) -> (&str, &str) {
        (&self.id, "")
    }
    fn set_fresh(&mut self) {
        self.fresh = true;
    }
    fn set_picture(&mut self, picture: Image) {
        self.avatar = picture;
    }
}

impl Pictured for MessageRow {
    fn jid(&self) -> Option<&str> {
        // Only the first message of a run in a group has a name, and so a picture beside it.
        (!self.sender.is_empty()).then_some(self.sender_jid.as_str())
    }
    fn key(&self) -> (&str, &str) {
        (&self.id, &self.sender_jid)
    }
    fn set_fresh(&mut self) {
        self.fresh = true;
    }
    fn set_picture(&mut self, picture: Image) {
        self.avatar = picture;
    }
}

pub struct Rows<T> {
    // Never hold a borrow while notifying: a shown row reads its data back at once.
    items: RefCell<Vec<T>>,
    notify: ModelNotify,
    avatars: RefCell<Option<Avatars>>,
    /// Keys of rows that just came in, and until when they count as new.
    fresh: RefCell<Vec<(String, String, Instant)>>,
}

impl<T: Pictured> Rows<T> {
    pub fn new(items: Vec<T>) -> Self {
        Self { items: RefCell::new(items), notify: ModelNotify::default(), avatars: RefCell::default(), fresh: RefCell::default() }
    }

    pub fn set_avatars(&self, avatars: Avatars) {
        self.avatars.replace(Some(avatars));
        self.notify.reset();
    }

    /// The rows without pictures. Reading them asks for none.
    pub fn items(&self) -> Ref<'_, Vec<T>> {
        self.items.borrow()
    }

    pub fn set(&self, index: usize, item: T) {
        self.items.borrow_mut()[index] = item;
        self.notify.row_changed(index);
    }

    pub fn remove(&self, index: usize) {
        self.items.borrow_mut().remove(index);
        self.notify.row_removed(index, 1);
    }

    /// Call it before the row is put in.
    pub fn mark_fresh(&self, item: &T) {
        let mut fresh = self.fresh.borrow_mut();
        fresh.retain(|(_, _, until)| *until > Instant::now());
        let (id, sender) = item.key();
        fresh.push((id.to_owned(), sender.to_owned(), Instant::now() + FRESH));
    }

    /// Makes the list equal to `items` and redraws only the rows that differ.
    pub fn replace(&self, items: Vec<T>) {
        let (old, new) = (self.row_count(), items.len());
        for (row, item) in items.iter().take(old).enumerate() {
            if self.items.borrow()[row] != *item {
                self.set(row, item.clone());
            }
        }
        if new < old {
            self.items.borrow_mut().truncate(new);
            self.notify.row_removed(new, old - new);
        } else if new > old {
            self.items.borrow_mut().extend(items.into_iter().skip(old));
            self.notify.row_added(old, new - old);
        }
    }

    pub fn push(&self, item: T) {
        self.items.borrow_mut().push(item);
        self.notify.row_added(self.items.borrow().len() - 1, 1);
    }

    pub fn prepend(&self, items: Vec<T>) {
        let count = items.len();
        self.items.borrow_mut().splice(0..0, items);
        // One by one: Slint 1.19 moves a list that shows fewer rows above than are added at once.
        for _ in 0..count {
            self.notify.row_added(0, 1);
        }
    }
}

impl<T: Pictured> Model for Rows<T> {
    type Data = T;

    fn row_count(&self) -> usize {
        self.items.borrow().len()
    }

    fn row_data(&self, row: usize) -> Option<T> {
        let mut item = self.items.borrow().get(row)?.clone();
        let avatars = self.avatars.borrow().clone();
        if let (Some(avatars), Some(jid)) = (avatars, item.jid()) {
            let picture = avatars.get(jid);
            item.set_picture(picture);
        }
        let fresh = self.fresh.borrow();
        if !fresh.is_empty() {
            let key = item.key();
            if fresh.iter().any(|(id, sender, until)| (id.as_str(), sender.as_str()) == key && *until > Instant::now()) {
                item.set_fresh();
            }
        }
        Some(item)
    }

    fn set_row_data(&self, row: usize, mut item: T) {
        if row < self.row_count() {
            // Pictures belong to the cache, not to the rows.
            item.set_picture(Image::default());
            self.set(row, item);
        }
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl<T: Pictured> Listener for Rows<T> {
    fn picture_changed(&self, jid: &str) {
        let rows: Vec<_> =
            self.items().iter().enumerate().filter(|(_, r)| r.jid() == Some(jid)).map(|(i, _)| i).collect();
        for row in rows {
            self.notify.row_changed(row);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, unread: i32) -> ChatRow {
        ChatRow { id: id.into(), unread, ..Default::default() }
    }

    #[test]
    fn replace_makes_the_list_equal_whatever_its_length() {
        let rows = Rows::new(vec![row("a", 0), row("b", 0)]);
        for ids in [&["b", "a", "c"][..], &["c"], &[], &["a", "b"]] {
            rows.replace(ids.iter().map(|id| row(id, 1)).collect());
            let now: Vec<_> = rows.items().iter().map(|r| r.id.to_string()).collect();
            assert_eq!(now, ids);
        }
    }

    #[test]
    fn a_row_is_fresh_for_a_moment_only() {
        let rows = Rows::new(vec![row("a", 0)]);
        assert!(!rows.row_data(0).unwrap().fresh, "nothing moves when a list opens");
        rows.mark_fresh(&row("b", 0));
        rows.push(row("b", 0));
        assert!(rows.row_data(1).unwrap().fresh && !rows.row_data(0).unwrap().fresh);
        std::thread::sleep(FRESH);
        assert!(!rows.row_data(1).unwrap().fresh);
    }
}
