//! List model that looks up a row's profile picture only when the row is shown.

use std::cell::{Ref, RefCell};

use slint::{Image, Model, ModelNotify, ModelTracker};

use crate::{ChatRow, MessageRow, avatars::{Avatars, Listener}};

pub trait Pictured: Clone + 'static {
    /// Whose picture the row shows; `None` when it shows none.
    fn jid(&self) -> Option<&str>;
    fn set_picture(&mut self, picture: Image);
}

impl Pictured for ChatRow {
    fn jid(&self) -> Option<&str> {
        Some(&self.id)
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
    fn set_picture(&mut self, picture: Image) {
        self.avatar = picture;
    }
}

pub struct Rows<T> {
    // Never hold a borrow while notifying: a shown row reads its data back at once.
    items: RefCell<Vec<T>>,
    notify: ModelNotify,
    avatars: RefCell<Option<Avatars>>,
}

impl<T: Pictured> Rows<T> {
    pub fn new(items: Vec<T>) -> Self {
        Self { items: RefCell::new(items), notify: ModelNotify::default(), avatars: RefCell::default() }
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
