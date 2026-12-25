//! Messages written here, from their first id to the server's.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher, RandomState};

use app_core::MessageKey;

use crate::map::Peer;

/// The first id of a message: `r` and the number that lets the server drop a second copy.
pub(crate) fn first_id(random: i64) -> String {
    format!("r{random}")
}

pub(crate) fn random_of(id: &str) -> Option<i64> {
    id.strip_prefix('r')?.parse().ok()
}

pub(crate) fn new_random() -> i64 {
    // The keys of a new `RandomState` come from the operating system once, then count up.
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u8(0);
    ((hasher.finish() >> 1) as i64).max(1)
}

/// Kept for one run. Final ids of messages from here, so that nothing uses a first id after its end.
#[derive(Default)]
pub(crate) struct Outbox {
    waiting: HashMap<i64, MessageKey>,
    finished: HashMap<i64, i32>,
    finals: HashSet<(Peer, i32)>,
}

impl Outbox {
    pub fn begin(&mut self, random: i64, key: MessageKey) {
        self.waiting.insert(random, key);
    }

    pub fn waiting(&self, random: i64) -> Option<MessageKey> {
        self.waiting.get(&random).cloned()
    }

    pub fn give_up(&mut self, random: i64) {
        self.waiting.remove(&random);
    }

    pub fn finish(&mut self, random: i64, peer: Peer, id: i32) {
        self.waiting.remove(&random);
        self.finished.insert(random, id);
        self.finals.insert((peer, id));
    }

    pub fn is_finished(&self, random: i64) -> bool {
        self.finished.contains_key(&random)
    }

    /// Whether the app has this message under its final id, from here.
    pub fn has_final(&self, peer: Peer, id: i32) -> bool {
        self.finals.contains(&(peer, id))
    }

    /// The server's id, from either form.
    pub fn final_id(&self, id: &str) -> Option<i32> {
        match random_of(id) {
            Some(random) => self.finished.get(&random).copied(),
            None => id.parse().ok(),
        }
    }
}
