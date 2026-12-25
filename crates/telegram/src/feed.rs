//! Puts updates in order and finds what is missing, on top of the library's `MessageBoxes`.
//!
//! The library's own receiver is not used for three reasons: it does not tell when updates were lost for
//! good, it cannot say when its state may be saved, and it asks for every known channel at each start and
//! again after each quiet quarter of an hour. Here a channel is asked for only when it has something new.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use grammers_session::types::{ChannelState, UpdatesState};
use grammers_session::updates::{MessageBoxes, PrematureEndReason, UpdatesLike};
use grammers_tl_types::{enums, functions, types};

use crate::map::{Peer, chat_of};

/// A gap is filled within seconds; an entry that comes up later has only been quiet.
const FRESH: Duration = Duration::from_secs(5 * 60);
const CHANNEL_LIMIT: i32 = 100;

/// Updates to handle, with the peers they name.
#[derive(Default)]
pub(crate) struct Batch {
    pub updates: Vec<enums::Update>,
    pub users: Vec<enums::User>,
    pub chats: Vec<enums::Chat>,
    /// `random_id` and final id of a message sent from here.
    pub sent: Option<(i64, i32)>,
    /// These were missed while away.
    pub late: bool,
    /// Chats with more missed messages than the server sends: their newest messages.
    pub skipped: Option<Skipped>,
    /// Channels that have news, but it is not known since when.
    pub unknown: Vec<i64>,
    /// Too much was missed: the chat list has to be fetched again.
    pub too_long: bool,
}

pub(crate) struct Skipped {
    pub dialog: enums::Dialog,
    pub messages: Vec<enums::Message>,
}

pub(crate) struct Feed {
    boxes: MessageBoxes,
    channels: HashMap<i64, i32>,
    /// Channels in `channels` that changed since the last save.
    changed: HashSet<i64>,
    /// When a channel last had an update that may need its missing ones.
    touched: HashMap<i64, Instant>,
}

impl Feed {
    pub fn new(mut state: UpdatesState) -> Feed {
        let channels = state.channels.drain(..).map(|channel| (channel.id, channel.pts)).collect();
        Feed { boxes: MessageBoxes::load(state), channels, changed: HashSet::new(), touched: HashMap::new() }
    }

    /// Nothing is known yet; `set_state` comes first.
    pub fn is_new(&self) -> bool {
        self.boxes.is_empty()
    }

    pub fn set_state(&mut self, state: types::updates::State) {
        self.boxes.set_state(state);
    }

    /// What to save: all of the account, and the channels that changed.
    pub fn unsaved(&self) -> UpdatesState {
        let channels = self.changed.iter().filter_map(|id| Some(ChannelState { id: *id, pts: *self.channels.get(id)? }));
        UpdatesState { channels: channels.collect(), ..self.boxes.session_state() }
    }

    pub fn saved(&mut self) {
        self.changed.clear();
    }

    /// When to call `difference` and `channel_difference` again, even without updates.
    pub fn deadline(&mut self) -> Instant {
        self.boxes.check_deadlines()
    }

    /// The state of a channel as the chat list tells it. When ours is older, the difference is asked for.
    pub fn learn(&mut self, channel: i64, pts: i32, now: Instant) {
        match self.channels.get(&channel) {
            None => {
                self.channels.insert(channel, pts);
                self.changed.insert(channel);
            }
            Some(ours) if *ours < pts => {
                let news = types::UpdateChannelTooLong { channel_id: channel, pts: None };
                let news = types::UpdateShort { update: news.into(), date: 0 };
                self.take(UpdatesLike::Updates(news.into()), |_| true, now);
            }
            Some(_) => {}
        }
    }

    /// `knows`: whether requests can name this user already.
    pub fn take(&mut self, mut updates: UpdatesLike, knows: impl Fn(Peer) -> bool, now: Instant) -> Batch {
        let mut batch = Batch::default();
        if let UpdatesLike::ShortSentMessage { request, update } = &updates {
            batch.sent = Some((request.random_id, update.id));
        }
        // The short forms carry no description of the peers; the difference does.
        let stranger = match &updates {
            UpdatesLike::Updates(enums::Updates::UpdateShortMessage(update)) => !knows(Peer::User(update.user_id)),
            UpdatesLike::Updates(enums::Updates::UpdateShortChatMessage(update)) => {
                !knows(Peer::User(update.from_id)) || !knows(Peer::Group(update.chat_id))
            }
            _ => false,
        };
        if stranger {
            updates = UpdatesLike::MalformedUpdates;
        }
        match &mut updates {
            UpdatesLike::Updates(enums::Updates::Updates(all)) => self.prepare(&mut all.updates, &mut batch, now),
            UpdatesLike::Updates(enums::Updates::Combined(all)) => self.prepare(&mut all.updates, &mut batch, now),
            UpdatesLike::Updates(enums::Updates::UpdateShort(one)) => {
                self.prepare(std::slice::from_mut(&mut one.update), &mut batch, now);
            }
            UpdatesLike::AffectedChannelMessages { channel_id, .. } => self.touch(*channel_id, now),
            _ => {}
        }
        // An error means a gap; the next `difference` fills it.
        if let Ok((updates, users, chats)) = self.boxes.process_updates(updates) {
            batch.updates = updates.into_iter().map(|(update, _)| update).collect();
            (batch.users, batch.chats) = (users, chats);
        }
        self.merge();
        batch
    }

    fn prepare(&mut self, updates: &mut [enums::Update], batch: &mut Batch, now: Instant) {
        for update in updates {
            let Some(channel) = channel_of(update) else { continue };
            self.touch(channel, now);
            if let enums::Update::ChannelTooLong(update) = update {
                if self.channels.contains_key(&channel) {
                    // The library would take the server's newest state for ours and find nothing missing.
                    update.pts = None;
                } else {
                    batch.unknown.push(channel);
                }
            }
        }
    }

    /// Gives the library what was saved about the channel, so that it can see a gap.
    fn touch(&mut self, channel: i64, now: Instant) {
        if let Some(pts) = self.channels.get(&channel) {
            self.boxes.try_set_channel_state(channel, *pts);
        }
        self.touched.insert(channel, now);
    }

    fn merge(&mut self) {
        for channel in self.boxes.session_state().channels {
            if self.channels.insert(channel.id, channel.pts) != Some(channel.pts) {
                self.changed.insert(channel.id);
            }
        }
    }

    pub fn difference(&self) -> Option<functions::updates::GetDifference> {
        self.boxes.get_difference()
    }

    pub fn apply_difference(&mut self, difference: enums::updates::Difference, now: Instant) -> Batch {
        let mut batch = Batch {
            late: true,
            too_long: matches!(difference, enums::updates::Difference::TooLong(_)),
            ..Batch::default()
        };
        let difference = match difference {
            enums::updates::Difference::Difference(mut all) => {
                self.prepare(&mut all.other_updates, &mut batch, now);
                all.into()
            }
            enums::updates::Difference::Slice(mut part) => {
                self.prepare(&mut part.other_updates, &mut batch, now);
                part.into()
            }
            other => other,
        };
        let (updates, users, chats) = self.boxes.apply_difference(difference);
        batch.updates = messages_first(updates.into_iter().map(|(update, _)| update));
        (batch.users, batch.chats) = (users, chats);
        self.merge();
        batch
    }

    /// The channel to ask for next, with its known state. The access hash is still missing.
    pub fn channel_difference(&mut self, now: Instant) -> Option<(i64, functions::updates::GetChannelDifference)> {
        loop {
            let mut request = self.boxes.get_channel_difference()?;
            let enums::InputChannel::Channel(channel) = &request.channel else { return None };
            let id = channel.channel_id;
            if self.touched.get(&id).is_some_and(|at| now.saturating_duration_since(*at) < FRESH) {
                request.limit = CHANNEL_LIMIT;
                return Some((id, request));
            }
            // Drops the library's entry; `channels` still has the state.
            self.boxes.end_channel_difference(PrematureEndReason::Banned);
            self.touched.remove(&id);
        }
    }

    pub fn apply_channel_difference(&mut self, id: i64, difference: enums::updates::ChannelDifference) -> Batch {
        let mut batch = Batch { late: true, ..Batch::default() };
        let mut described = None;
        let difference = match difference {
            enums::updates::ChannelDifference::TooLong(newest) => {
                let pts = match &newest.dialog {
                    enums::Dialog::Dialog(dialog) => dialog.pts,
                    _ => None,
                };
                let pts = pts.or_else(|| self.channels.get(&id).copied()).unwrap_or(1);
                batch.skipped = Some(Skipped { dialog: newest.dialog, messages: newest.messages });
                described = Some((newest.users, newest.chats));
                types::updates::ChannelDifferenceEmpty { r#final: true, pts, timeout: newest.timeout }.into()
            }
            other => other,
        };
        let last = match &difference {
            enums::updates::ChannelDifference::Empty(part) => part.r#final,
            enums::updates::ChannelDifference::Difference(part) => part.r#final,
            enums::updates::ChannelDifference::TooLong(_) => true,
        };
        let (updates, users, chats) = self.boxes.apply_channel_difference(difference);
        batch.updates = messages_first(updates.into_iter().map(|(update, _)| update));
        (batch.users, batch.chats) = described.unwrap_or((users, chats));
        self.merge();
        if last {
            self.touched.remove(&id);
        }
        batch
    }

    /// Time passed while nothing could be asked: what is missing still is.
    pub fn hold(&mut self, now: Instant) {
        self.touched.values_mut().for_each(|at| *at = now);
    }

    /// The server cannot answer for this channel now. Its next update asks again.
    pub fn postpone_channel(&mut self, id: i64) {
        self.boxes.end_channel_difference(PrematureEndReason::TemporaryServerIssues);
        self.touched.remove(&id);
    }

    /// We are no longer in this channel.
    pub fn forget_channel(&mut self, id: i64) {
        self.boxes.end_channel_difference(PrematureEndReason::Banned);
        self.touched.remove(&id);
        self.channels.remove(&id);
        self.changed.remove(&id);
    }
}

/// The library puts new messages last. Read marks count them, and edits and reactions need them.
fn messages_first(updates: impl Iterator<Item = enums::Update>) -> Vec<enums::Update> {
    use enums::Update;
    let new = |update: &Update| matches!(update, Update::NewMessage(_) | Update::NewChannelMessage(_) | Update::MessageId(_));
    let (mut first, rest): (Vec<_>, Vec<_>) = updates.partition(new);
    first.extend(rest);
    first
}

/// The channel whose order of updates this one belongs to.
fn channel_of(update: &enums::Update) -> Option<i64> {
    use enums::Update;
    let of = |message| match chat_of(message)? {
        Peer::Channel(id) => Some(id),
        _ => None,
    };
    match update {
        Update::NewChannelMessage(update) => of(&update.message),
        Update::EditChannelMessage(update) => of(&update.message),
        Update::DeleteChannelMessages(update) => Some(update.channel_id),
        Update::ReadChannelInbox(update) => Some(update.channel_id),
        Update::ChannelTooLong(update) => Some(update.channel_id),
        Update::ChannelWebPage(update) => Some(update.channel_id),
        Update::PinnedChannelMessages(update) => Some(update.channel_id),
        _ => None,
    }
}

#[cfg(test)]
#[path = "feed_tests.rs"]
mod tests;
