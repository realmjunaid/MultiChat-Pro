//! The profile picture of an own account, shown in the rail. Lives on the UI thread.

use std::{cell::RefCell, path::PathBuf, rc::Rc};

use anyhow::Result;
use app_core::Avatar;
use slint::{Image, Model, Weak};

use crate::{
    AppWindow,
    avatars::{Avatars, Listener},
};

/// The picture is kept under this name, so that it shows before the account is connected.
const KEY: &str = "me";

pub struct Face {
    pictures: Avatars,
    /// The account's own address. Empty until it is connected for the first time in this run.
    address: Rc<RefCell<String>>,
    _row: Rc<Row>,
}

/// The account's row in the rail.
struct Row {
    ui: Weak<AppWindow>,
    account: String,
    pictures: Avatars,
}

impl Listener for Row {
    // May run while the app's state is borrowed, so it uses the window only.
    fn picture_changed(&self, _: &str) {
        let picture = self.pictures.get(KEY);
        let Some(ui) = self.ui.upgrade() else { return };
        let rows = ui.get_accounts();
        for i in 0..rows.row_count() {
            if let Some(mut row) = rows.row_data(i).filter(|r| r.id == self.account && r.picture != picture) {
                row.picture = picture.clone();
                rows.set_row_data(i, row);
            }
        }
    }
}

impl Face {
    /// `fetch` gets the own address, or an empty one before it is known, and the tag of the stored
    /// picture. It must return at once and lead to one call of `answer`.
    pub fn new(ui: Weak<AppWindow>, account: &str, folder: PathBuf, fetch: impl Fn(&str, Option<&str>) + 'static) -> Self {
        let address = Rc::<RefCell<String>>::default();
        let own = address.clone();
        let pictures = Avatars::new(folder, move |_, known| fetch(&own.borrow(), known));
        let row = Rc::new(Row { ui, account: account.to_owned(), pictures: pictures.clone() });
        pictures.listen(&row);
        Self { pictures, address, _row: row }
    }

    /// The picture, or an empty image while there is none.
    pub fn picture(&self) -> Image {
        self.pictures.get(KEY)
    }

    pub fn answer(&self, result: Result<Avatar>) {
        self.pictures.answer(KEY, result);
    }

    /// The account is connected. Asks for the picture once in a run, not at every reconnect.
    pub fn connected(&self, address: &str) {
        if *self.address.borrow() != address {
            self.address.replace(address.to_owned());
            self.pictures.stale(KEY);
        }
    }

    /// Somebody's picture changed, perhaps the own one.
    pub fn changed(&self, jid: &str) {
        if *self.address.borrow() == jid {
            self.pictures.stale(KEY);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_once_in_a_run_and_again_when_the_own_picture_changed() {
        let folder = tempfile::tempdir().unwrap();
        let asks = Rc::<RefCell<Vec<String>>>::default();
        let log = asks.clone();
        let face = Face::new(Weak::default(), "a1", folder.path().to_owned(), move |jid, _| {
            log.borrow_mut().push(jid.to_owned());
        });
        let ask = || {
            face.pictures.ask_next();
            asks.take()
        };
        face.picture();
        assert_eq!(ask(), [""], "not connected yet");
        face.answer(Err(anyhow::anyhow!("not connected")));
        face.connected("me@x");
        assert_eq!(ask(), ["me@x"]);
        face.answer(Ok(Avatar::New { tag: "t".into(), jpeg: crate::avatars::sample(1) }));
        assert!(face.picture().size().width > 0);
        face.connected("me@x");
        face.changed("other@x");
        face.picture();
        assert!(ask().is_empty());
        face.changed("me@x");
        assert_eq!(ask(), ["me@x"]);
    }
}
