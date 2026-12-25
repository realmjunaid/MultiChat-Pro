//! What the server tells by itself: the chat list after a login, then every change, in order.
//!
//! One task per account. Its rule: the update state is saved only after the app stored everything up to it.
//! When something fails, the task starts over from the saved state, so nothing is lost.

use std::collections::VecDeque;
use std::time::Instant;

use grammers_session::types::UpdatesState;

use super::*;
use crate::feed::{Batch, Feed};
use crate::map::Scope;

const FIRST_DELAY: Duration = Duration::from_secs(1);
const LAST_DELAY: Duration = Duration::from_secs(60);
/// After this many failures in a row that a new connection does not cure, the saved update state is given up.
const FAILURES: u32 = 3;
const DIALOGS: i32 = 100;
/// A deletion does not name its chat, and finding it takes milliseconds.
/// Only this many are done before the next update gets its turn.
const DELETIONS: usize = 8;
/// The main list and the archive.
const FOLDERS: [i32; 2] = [0, 1];

/// Why following ended.
enum End {
    Stopped,
    LoggedOut,
    /// The connection.
    Lost,
    /// The app did not store an event, or the session file failed.
    NotStored,
    /// An answer made no sense.
    Broken,
}

impl From<Fault> for End {
    fn from(fault: Fault) -> Self {
        match fault {
            Fault::LoggedOut => Self::LoggedOut,
            Fault::Broken => Self::Broken,
            Fault::Offline | Fault::Wait(_) | Fault::Refused { .. } => Self::Lost,
        }
    }
}

impl From<anyhow::Error> for End {
    fn from(error: anyhow::Error) -> Self {
        error.downcast::<Fault>().map_or(Self::NotStored, Self::from)
    }
}

impl From<crate::session::StorageError> for End {
    fn from(_: crate::session::StorageError) -> Self {
        Self::NotStored
    }
}

/// A deleted message; the channel when the server names it.
type Deletion = (Option<i64>, i32);

struct Follower {
    account: Arc<Account>,
    feed: Feed,
    saved: UpdatesState,
    deletions: VecDeque<Deletion>,
    list: Option<List>,
}

/// Where fetching the chat list goes on.
struct List {
    folder: usize,
    offset: Option<(i32, i32, enums::InputPeer)>,
    not_before: Instant,
}

impl List {
    fn new() -> List {
        List { folder: 0, offset: None, not_before: Instant::now() }
    }
}

impl Account {
    /// Starts the task. The account is signed in.
    pub(super) fn follow(self: &Arc<Self>) {
        let account = self.clone();
        *lock(&self.follower) = Some(tokio::spawn(async move { account.keep_following().await }));
    }

    async fn keep_following(self: Arc<Self>) {
        let mut delay = FIRST_DELAY;
        let mut failures = 0;
        loop {
            let first = self.updates.lock().await.take();
            let updates = first.unwrap_or_else(|| self.dial_again());
            // A task of its own, so a panic in the library ends only this attempt.
            let end = tokio::spawn(run(self.clone(), updates)).await.unwrap_or(End::Broken);
            let was_online = self.online.swap(false, SeqCst);
            if self.link.is_stopping() {
                return;
            }
            match end {
                End::Stopped => return,
                End::LoggedOut => {
                    self.hang_up().await;
                    if self.storage.reset().is_err() {
                        log::error!("the session was not removed");
                    }
                    if !self.ended.swap(true, SeqCst) && self.emit(vec![Event::LoggedOut]).await.is_err() {
                        log::error!("LoggedOut was not handled");
                    }
                    return;
                }
                End::Broken => failures += 1,
                End::NotStored => log::error!("an event was not stored; starting over from the last stored one"),
                End::Lost => failures = 0,
            }
            if was_online {
                delay = FIRST_DELAY;
                if self.emit(vec![Event::Disconnected]).await.is_err() {
                    log::error!("Disconnected was not handled");
                }
            }
            if failures == FAILURES {
                log::error!("catching up failed; fetching the chat list again");
                failures = 0;
                if self.storage.forget_state().is_err() {
                    log::error!("the update state was not reset");
                }
            }
            self.hang_up().await;
            if self.link.unless_stopped(sleep(delay)).await.is_none() {
                return;
            }
            delay = (delay * 2).min(LAST_DELAY);
        }
    }

    pub fn dial_again(&self) -> mpsc::Receiver<UpdatesLike> {
        let Line { wire, updates, runner } = self.shared.dial.dial(self.storage.clone(), self.keys.id);
        self.link.replace(wire);
        *lock(&self.runner) = Some(runner);
        updates
    }

    async fn went_online(&self) -> Result<()> {
        if self.online.swap(true, SeqCst) {
            return Ok(());
        }
        self.emit(vec![Event::Connected { own_jid: self.own_address()? }]).await
    }

    /// Puts a chat on the list of the app, unless it is there. False when too little is known about it.
    async fn show_chat(&self, turn: &mut Turn, people: &People, peer: Peer) -> Result<bool> {
        let known = match self.storage.known(peer)? {
            Some(known) => known,
            // For a channel or a group the short form does not tell which it is.
            None if !matches!(peer, Peer::User(_)) => return Ok(false),
            None => {
                let name = people.name(peer);
                let person = map::Person { peer, hash: None, broadcast: false, name, photo: None };
                self.storage.save_person(&person)?;
                Known { name: person.name, ..Known::default() }
            }
        };
        if known.listed {
            return Ok(true);
        }
        let chat = ChatId(peer.address(known.broadcast));
        let scope = self.storage.scope_mute(peer.scope(known.broadcast))?;
        let mut events = Vec::new();
        events.extend(known.name.map(|name| Event::ChatName { chat: chat.clone(), name }));
        if let Some(until) = map::muted_until(known.muted, scope) {
            events.push(Event::ChatMuted { chat, until: Some(until) });
        }
        self.emit_in(turn, events).await?;
        self.storage.list_chat(peer)?;
        Ok(true)
    }

    /// The address of a chat that the app shows.
    fn shown(&self, peer: Peer) -> Result<Option<ChatId>> {
        let known = self.storage.known(peer)?.filter(|known| known.listed);
        Ok(known.map(|known| ChatId(peer.address(known.broadcast))))
    }

    async fn set_unread(&self, turn: &mut Turn, peer: Peer, unread: i32) -> Result<()> {
        match self.shown(peer)? {
            Some(chat) => self.emit_in(turn, vec![Event::ChatUnread { chat, unread: unread.max(0) as u32 }]).await,
            None => Ok(()),
        }
    }

    async fn set_muted(&self, turn: &mut Turn, peer: Peer, settings: &enums::PeerNotifySettings) -> Result<()> {
        let Some(known) = self.storage.known(peer)? else { return Ok(()) };
        let muted = map::mute(settings);
        if muted == known.muted {
            return Ok(());
        }
        if known.listed {
            let scope = self.storage.scope_mute(peer.scope(known.broadcast))?;
            let chat = ChatId(peer.address(known.broadcast));
            self.emit_in(turn, vec![Event::ChatMuted { chat, until: map::muted_until(muted, scope) }]).await?;
        }
        self.storage.set_muted(peer, muted)?;
        Ok(())
    }

    /// The setting for all chats of one kind that have none of their own.
    async fn set_scope(&self, turn: &mut Turn, scope: Scope, settings: &enums::PeerNotifySettings) -> Result<()> {
        let until = map::mute(settings).unwrap_or(0);
        if self.storage.scope_mute(scope)?.unwrap_or(0) != until {
            let mut events = Vec::new();
            for peer in self.storage.following(scope)? {
                let chat = self.shown(peer)?;
                events.extend(chat.map(|chat| Event::ChatMuted { chat, until: map::muted_until(None, Some(until)) }));
            }
            self.emit_in(turn, events).await?;
        }
        self.storage.set_scope_mute(scope, until)?;
        Ok(())
    }

    /// One entry of the chat list, with the newest messages of that chat.
    async fn dialog(
        &self,
        turn: &mut Turn,
        dialog: &types::Dialog,
        messages: &[enums::Message],
        people: &People,
        quotes: &Quotes,
    ) -> Result<()> {
        let peer = Peer::from(&dialog.peer);
        if people.closed.contains(&peer) || self.storage.known(peer)?.is_none() {
            return Ok(());
        }
        self.set_muted(turn, peer, &dialog.notify_settings).await?;
        self.show_chat(turn, people, peer).await?;
        self.read_by_others(turn, people, peer, dialog.read_outbox_max_id).await?;
        self.show_past(turn, messages, people, quotes).await?;
        // A chat can be marked as unread without a new message.
        self.set_unread(turn, peer, dialog.unread_count.max(dialog.unread_mark.into())).await
    }

    async fn new_message(
        &self,
        raw: &enums::Message,
        people: &People,
        quotes: &Quotes,
        read_already: bool,
    ) -> Result<bool> {
        let Some(peer) = map::chat_of(raw) else { return Ok(true) };
        let mut turn = self.turn.lock().await;
        // Sent from here: the app has it. Checked in our turn, because the confirmation may just have come.
        if self.outbox().has_final(peer, raw.id()) {
            return Ok(true);
        }
        if !self.show_chat(&mut turn, people, peer).await? {
            return Ok(false);
        }
        let Some(message) = self.map(raw, people, quotes)? else { return Ok(true) };
        let event =
            if read_already { Event::History(vec![message.clone()]) } else { Event::Message(message.clone()) };
        self.emit_in(&mut turn, vec![event]).await?;
        self.after_message(&mut turn, raw, &message, people).await?;
        Ok(true)
    }

    async fn update(&self, update: &enums::Update, people: &People) -> Result<()> {
        use enums::Update;
        let mut turn = self.turn.lock().await;
        let turn = &mut *turn;
        match update {
            Update::EditMessage(types::UpdateEditMessage { message, .. })
            | Update::EditChannelMessage(types::UpdateEditChannelMessage { message, .. }) => {
                if let Some(shown) = self.map(message, people, &Quotes::new())? {
                    self.after_message(turn, message, &shown, people).await?;
                }
            }
            Update::MessageReactions(update) => {
                let peer = Peer::from(&update.peer);
                let enums::MessageReactions::Reactions(reactions) = &update.reactions;
                if let Some(target) = self.stored_in(&self.address(people, peer), update.msg_id).await? {
                    self.reacted(turn, target, peer, update.msg_id, reactions, people).await?;
                }
            }
            Update::ReadHistoryOutbox(update) => {
                self.read_by_others(turn, people, (&update.peer).into(), update.max_id).await?;
            }
            Update::ReadChannelOutbox(update) => {
                self.read_by_others(turn, people, Peer::Channel(update.channel_id), update.max_id).await?;
            }
            Update::ReadHistoryInbox(update) => {
                self.set_unread(turn, (&update.peer).into(), update.still_unread_count).await?;
            }
            Update::ReadChannelInbox(update) => {
                self.set_unread(turn, Peer::Channel(update.channel_id), update.still_unread_count).await?;
            }
            Update::DialogUnreadMark(update) => {
                if let enums::DialogPeer::Peer(peer) = &update.peer {
                    self.set_unread(turn, (&peer.peer).into(), update.unread.into()).await?;
                }
            }
            Update::UserName(update) => {
                let peer = Peer::User(update.user_id);
                let known = self.storage.known(peer)?.filter(|_| self.storage.own() != Some(update.user_id));
                let name = map::full_name(Some(&update.first_name), Some(&update.last_name));
                if let (Some(known), Some(name)) = (known, name)
                    && known.name.as_ref() != Some(&name)
                {
                    if known.listed {
                        let chat = ChatId(peer.address(false));
                        self.emit_in(turn, vec![Event::ChatName { chat, name: name.clone() }]).await?;
                    }
                    self.storage.set_name(peer, &name)?;
                }
            }
            Update::NotifySettings(update) => {
                let settings = &update.notify_settings;
                match &update.peer {
                    enums::NotifyPeer::Peer(peer) => self.set_muted(turn, (&peer.peer).into(), settings).await?,
                    enums::NotifyPeer::NotifyUsers => self.set_scope(turn, Scope::Users, settings).await?,
                    enums::NotifyPeer::NotifyChats => self.set_scope(turn, Scope::Groups, settings).await?,
                    enums::NotifyPeer::NotifyBroadcasts => self.set_scope(turn, Scope::Channels, settings).await?,
                    enums::NotifyPeer::NotifyForumTopic(_) | enums::NotifyPeer::NotifyCommunity(_) => {}
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The stored messages that a deletion means.
    async fn deleted(&self, (channel, id): Deletion) -> Result<Vec<MessageKey>> {
        let mut found = self.lookup(id.to_string()).await?;
        match channel {
            Some(channel) => {
                let known = self.storage.known(Peer::Channel(channel))?.unwrap_or_default();
                let chat = Peer::Channel(channel).address(known.broadcast);
                found.retain(|key| key.chat.0 == chat);
            }
            // Without a chat only direct chats and basic groups are meant.
            // The same number may well name another message in a channel or a supergroup.
            None => {
                let mut kept = Vec::new();
                for key in found {
                    let mut plain = false;
                    for peer in Peer::from_address(&key.chat.0) {
                        match peer {
                            Peer::User(_) => plain = true,
                            Peer::Group(_) => plain |= self.storage.known(peer)?.is_some(),
                            Peer::Channel(_) if self.storage.known(peer)?.is_some() => {
                                plain = false;
                                break;
                            }
                            Peer::Channel(_) => {}
                        }
                    }
                    if plain {
                        kept.push(key);
                    }
                }
                found = kept;
            }
        }
        Ok(found)
    }
}

async fn run(account: Arc<Account>, updates: mpsc::Receiver<UpdatesLike>) -> End {
    match follow(account, updates).await {
        Ok(()) => End::Stopped,
        Err(end) => end,
    }
}

async fn follow(account: Arc<Account>, mut updates: mpsc::Receiver<UpdatesLike>) -> Result<(), End> {
    // Whatever came during the login is part of the state asked for now.
    while updates.try_recv().is_ok() {}
    let saved = account.storage.state()?;
    let mut follower = Follower {
        feed: Feed::new(saved.clone()),
        saved,
        deletions: VecDeque::new(),
        list: if account.storage.is_listed()? { None } else { Some(List::new()) },
        account,
    };
    loop {
        if follower.account.link.is_stopping() {
            return Ok(());
        }
        // First what is missing, then what waits, then what is new.
        if follower.catch_up().await? {
            continue;
        }
        follower.delete_some().await?;
        follower.save()?;
        let next = match updates.try_recv() {
            Ok(next) => Some(next),
            Err(mpsc::error::TryRecvError::Disconnected) => return Err(End::Lost),
            Err(mpsc::error::TryRecvError::Empty) => {
                if !follower.deletions.is_empty() || follower.list_some().await? {
                    continue;
                }
                let mut wake = follower.feed.deadline();
                if let Some(list) = &follower.list {
                    wake = wake.min(list.not_before);
                }
                let account = follower.account.clone();
                let next = account.link.unless_stopped(async {
                    tokio::select! {
                        next = updates.recv() => Some(next),
                        () = sleep_until(wake.into()) => None,
                    }
                });
                match next.await {
                    None => return Ok(()),
                    Some(Some(None)) => return Err(End::Lost),
                    Some(Some(next)) => next,
                    Some(None) => None,
                }
            }
        };
        match next {
            Some(UpdatesLike::ConnectionClosed) => return Err(End::Lost),
            Some(next) => follower.take(next).await?,
            None => {}
        }
    }
}

impl Follower {
    /// Asks for one part of what is missing. False when nothing is.
    async fn catch_up(&mut self) -> Result<bool, End> {
        let account = self.account.clone();
        if self.feed.is_new() {
            let answer = account.link.ask(&functions::updates::GetState {}).await;
            let Some(enums::updates::State::State(state)) = self.answer(answer).await? else { return Ok(true) };
            self.feed.set_state(state);
            account.went_online().await?;
            return Ok(true);
        }
        if let Some(request) = self.feed.difference() {
            let answer = account.link.ask(&request).await;
            if let Err(Fault::Refused { code: 400, .. }) = &answer {
                // The server does not accept our state any more.
                return Err(End::Broken);
            }
            let Some(difference) = self.answer(answer).await? else { return Ok(true) };
            account.went_online().await?;
            let batch = self.feed.apply_difference(difference, Instant::now());
            self.handle(batch).await?;
            return Ok(true);
        }
        let Some((id, mut request)) = self.feed.channel_difference(Instant::now()) else { return Ok(false) };
        let known = account.storage.known(Peer::Channel(id))?;
        let channel = known.and_then(|known| (Target { peer: Peer::Channel(id), known }).channel().ok().flatten());
        let Some(channel) = channel else {
            self.forget(id)?;
            return Ok(true);
        };
        request.channel = channel;
        match account.link.ask(&request).await {
            Ok(difference) => {
                let batch = self.feed.apply_channel_difference(id, difference);
                self.handle(batch).await?;
            }
            Err(Fault::Refused { code: 400 | 403 | 406, .. }) => self.forget(id)?,
            Err(Fault::Refused { .. }) => self.feed.postpone_channel(id),
            Err(fault) => {
                self.answer::<()>(Err(fault)).await?;
            }
        }
        Ok(true)
    }

    fn forget(&mut self, channel: i64) -> Result<(), End> {
        self.feed.forget_channel(channel);
        self.saved.channels.clear();
        Ok(self.account.storage.forget_channel(channel)?)
    }

    /// None after a wait that the server asked for.
    async fn answer<T>(&mut self, answer: Result<T, Fault>) -> Result<Option<T>, End> {
        match answer {
            Ok(answer) => Ok(Some(answer)),
            Err(Fault::Wait(seconds)) => {
                self.account.link.unless_stopped(sleep(Duration::from_secs(seconds.into()))).await;
                self.feed.hold(Instant::now());
                Ok(None)
            }
            Err(fault) => Err(fault.into()),
        }
    }

    /// Only when nothing up to this state is left to do.
    fn save(&mut self) -> Result<(), End> {
        if !self.deletions.is_empty() || self.feed.is_new() {
            return Ok(());
        }
        let state = self.feed.unsaved();
        if state.channels.is_empty() && state == (UpdatesState { channels: vec![], ..self.saved.clone() }) {
            return Ok(());
        }
        self.account.storage.save_state(&state)?;
        self.saved = state;
        self.feed.saved();
        Ok(())
    }

    async fn take(&mut self, updates: UpdatesLike) -> Result<(), End> {
        let storage = self.account.storage.clone();
        let knows = |peer| storage.known(peer).ok().flatten().is_some();
        let batch = self.feed.take(updates, knows, Instant::now());
        self.handle(batch).await
    }

    async fn handle(&mut self, batch: Batch) -> Result<(), End> {
        use enums::Update;
        let account = self.account.clone();
        let people = People::new(&batch.users, &batch.chats);
        account.learn(&mut *account.turn.lock().await, &people).await?;

        // Final ids first, so that the messages themselves are recognized.
        let ids = batch.updates.iter().filter_map(|update| match update {
            Update::MessageId(update) => Some((update.random_id, update.id)),
            _ => None,
        });
        for (random, id) in batch.sent.into_iter().chain(ids) {
            account.confirm(random, id).await?;
        }

        let new: Vec<enums::Message> = batch
            .updates
            .iter()
            .filter_map(|update| match update {
                Update::NewMessage(update) => Some(update.message.clone()),
                Update::NewChannelMessage(update) => Some(update.message.clone()),
                _ => None,
            })
            .collect();
        let quotes = account.quotes(&new, &people, true).await?;
        // Missed messages that were read on another device meanwhile must not notify.
        let mut read: HashMap<Peer, i32> = HashMap::new();
        for update in batch.updates.iter().filter(|_| batch.late) {
            let (peer, last) = match update {
                Update::ReadHistoryInbox(update) => (Peer::from(&update.peer), update.max_id),
                Update::ReadChannelInbox(update) => (Peer::Channel(update.channel_id), update.max_id),
                _ => continue,
            };
            let to = read.entry(peer).or_default();
            *to = last.max(*to);
        }

        let mut new = new.iter();
        for update in &batch.updates {
            match update {
                Update::NewMessage(_) | Update::NewChannelMessage(_) => {
                    let Some(message) = new.next() else { continue };
                    let last = map::chat_of(message).and_then(|chat| read.get(&chat));
                    let read_already = last.is_some_and(|last| message.id() <= *last);
                    if !account.new_message(message, &people, &quotes, read_already).await? && self.list.is_none() {
                        // From a chat that we know nothing about; the list has it.
                        self.list = Some(List::new());
                    }
                }
                Update::DeleteMessages(update) => {
                    self.deletions.extend(update.messages.iter().map(|id| (None, *id)));
                }
                Update::DeleteChannelMessages(update) => {
                    self.deletions.extend(update.messages.iter().map(|id| (Some(update.channel_id), *id)));
                }
                update => account.update(update, &people).await?,
            }
        }
        if let Some(skipped) = batch.skipped
            && let enums::Dialog::Dialog(dialog) = &skipped.dialog
        {
            let quotes = account.quotes(&skipped.messages, &people, true).await?;
            let mut turn = account.turn.lock().await;
            account.dialog(&mut turn, dialog, &skipped.messages, &people, &quotes).await?;
        }
        if !batch.unknown.is_empty() {
            self.meet(batch.unknown).await?;
        }
        if batch.too_long {
            account.storage.set_listed(false)?;
            self.list = Some(List::new());
        }
        Ok(())
    }

    /// Channels with news since an unknown time: shows their newest message and goes on from there.
    async fn meet(&mut self, channels: Vec<i64>) -> Result<(), End> {
        let mut peers = Vec::new();
        for id in channels {
            let peer = Peer::Channel(id);
            if let Some(known) = self.account.storage.known(peer)?
                && let Ok(peer) = (Target { peer, known }).input()
            {
                peers.push(types::InputDialogPeer { peer }.into());
            }
        }
        if peers.is_empty() {
            return Ok(());
        }
        match self.account.link.ask(&functions::messages::GetPeerDialogs { peers }).await {
            Ok(enums::messages::PeerDialogs::Dialogs(page)) => {
                self.show(page.dialogs, page.messages, &page.users, &page.chats).await
            }
            // The next message tells the state.
            Err(Fault::Refused { .. } | Fault::Wait(_)) => Ok(()),
            Err(fault) => Err(fault.into()),
        }
    }

    async fn show(
        &mut self,
        dialogs: Vec<enums::Dialog>,
        messages: Vec<enums::Message>,
        users: &[enums::User],
        chats: &[enums::Chat],
    ) -> Result<(), End> {
        let account = self.account.clone();
        let people = People::new(users, chats);
        account.learn(&mut *account.turn.lock().await, &people).await?;
        // The app keeps a message as it first came, so the quotes are needed now. Those in channels are left out:
        // a login would send dozens of requests for one line each.
        let quotes = account.quotes(&messages, &people, false).await?;
        for dialog in &dialogs {
            let enums::Dialog::Dialog(dialog) = dialog else { continue };
            let peer = Peer::from(&dialog.peer);
            let newest: Vec<_> =
                messages.iter().filter(|message| map::chat_of(message) == Some(peer)).cloned().collect();
            account.dialog(&mut *account.turn.lock().await, dialog, &newest, &people, &quotes).await?;
            if let (Peer::Channel(id), Some(pts)) = (peer, dialog.pts) {
                self.feed.learn(id, pts, Instant::now());
            }
        }
        Ok(())
    }

    /// Fetches the next page of the chat list. False when there is none, or not yet.
    async fn list_some(&mut self) -> Result<bool, End> {
        let account = self.account.clone();
        let Some(list) = &self.list else { return Ok(false) };
        if list.not_before > Instant::now() {
            return Ok(false);
        }
        if list.folder == 0 && list.offset.is_none() {
            for (scope, peer) in [
                (Scope::Users, enums::InputNotifyPeer::InputNotifyUsers),
                (Scope::Groups, enums::InputNotifyPeer::InputNotifyChats),
                (Scope::Channels, enums::InputNotifyPeer::InputNotifyBroadcasts),
            ] {
                match account.link.ask(&functions::account::GetNotifySettings { peer }).await {
                    Ok(settings) => account.set_scope(&mut *account.turn.lock().await, scope, &settings).await?,
                    // Then no chat is muted by default.
                    Err(Fault::Refused { .. } | Fault::Wait(_)) => {}
                    Err(fault) => return Err(fault.into()),
                }
            }
        }
        let (offset_date, offset_id, offset_peer) = list.offset.clone().unwrap_or((0, 0, enums::InputPeer::Empty));
        let request = functions::messages::GetDialogs {
            // They come before all others, on the first page.
            exclude_pinned: list.offset.is_some(),
            folder_id: Some(FOLDERS[list.folder]),
            offset_date,
            offset_id,
            offset_peer,
            limit: DIALOGS,
            hash: 0,
        };
        let before = list.offset.clone();
        let (dialogs, messages, users, chats, last) = match account.link.ask(&request).await {
            Ok(enums::messages::Dialogs::Dialogs(all)) => (all.dialogs, all.messages, all.users, all.chats, true),
            Ok(enums::messages::Dialogs::Slice(part)) => (part.dialogs, part.messages, part.users, part.chats, false),
            Ok(enums::messages::Dialogs::NotModified(_)) => (vec![], vec![], vec![], vec![], true),
            Err(Fault::Wait(seconds)) => {
                self.postpone_list(seconds);
                return Ok(true);
            }
            Err(Fault::Refused { .. }) => {
                self.postpone_list(LAST_DELAY.as_secs() as u32);
                return Ok(true);
            }
            Err(fault) => return Err(fault.into()),
        };
        let people = People::new(&users, &chats);
        let next = if last { None } else { dialogs.iter().rev().find_map(|dialog| after(dialog, &messages, &people)) };
        self.show(dialogs, messages, &users, &chats).await?;
        let Some(list) = &mut self.list else { return Ok(true) };
        if next.is_some() && next != before {
            list.offset = next;
            return Ok(true);
        }
        list.folder += 1;
        list.offset = None;
        if list.folder == FOLDERS.len() {
            self.list = None;
            account.storage.set_listed(true)?;
        }
        Ok(true)
    }

    fn postpone_list(&mut self, seconds: u32) {
        if let Some(list) = &mut self.list {
            list.not_before = Instant::now() + Duration::from_secs(seconds.into());
        }
    }

    async fn delete_some(&mut self) -> Result<(), End> {
        for _ in 0..DELETIONS {
            let Some(deletion) = self.deletions.pop_front() else { break };
            let found = self.account.deleted(deletion).await?;
            self.account.emit(found.into_iter().map(|target| Event::Deleted { target }).collect()).await?;
        }
        Ok(())
    }
}

/// Where the page after this entry starts.
fn after(dialog: &enums::Dialog, messages: &[enums::Message], people: &People) -> Option<(i32, i32, enums::InputPeer)> {
    let enums::Dialog::Dialog(dialog) = dialog else { return None };
    let peer = Peer::from(&dialog.peer);
    let newest = messages.iter().find(|m| m.id() == dialog.top_message && map::chat_of(m) == Some(peer))?;
    let date = match newest {
        enums::Message::Message(message) => message.date,
        enums::Message::Service(message) => message.date,
        enums::Message::Empty(_) => return None,
    };
    let person = people.full.iter().find(|person| person.peer == peer)?;
    let known = Known { hash: person.hash, ..Known::default() };
    Some((date, dialog.top_message, Target { peer, known }.input().ok()?))
}
