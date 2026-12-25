//! One running account: server updates in, app events out, and what the user does.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail, ensure};
use app_core::{AccountId, Avatar, ChatId, Delivery, Event, EventSink, Kind, Message, MessageKey, Quote};
use grammers_session::updates::UpdatesLike;
use grammers_tl_types::{RemoteCall, enums, functions, types};
use tokio::sync::{mpsc, watch};
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time::{Instant, sleep, sleep_until, timeout};

use crate::login::Stage;
use crate::map::{self, Peer, People, View};
use crate::qr::Way;
use crate::outbox::{Outbox, first_id, new_random, random_of};
use crate::session::{Known, Storage, StoredReaction};
use crate::wire::{Dial, Fault, Line, Link};
use crate::{ApiKeys, Error, Lookup};

mod follow;

/// How long the user waits for a reaction, edit or deletion to be accepted.
const ANSWER_TIME: Duration = Duration::from_secs(20);
const HISTORY_LIMIT: u32 = 100;
/// Longer waits are left to the next `resend`.
const LONGEST_HOLD: u32 = 60 * 60;
/// The wait after the server failed at sending, and how often it is tried.
const BUSY_WAIT: u32 = 30;
const BUSY_TRIES: u32 = 5;
/// Clocks may differ by this much when a message from here is looked for.
const CLOCK_SLACK: i64 = 10 * 60;
/// Quick picture lookups look like scraping.
const PICTURE_GAP: Duration = Duration::from_millis(300);
const PICTURE_PAUSE: Duration = Duration::from_secs(10 * 60);
const PICTURE_TIME: Duration = Duration::from_secs(20);
/// A preview is a few kilobytes. The server takes only certain sizes.
const PICTURE_SIZE: i32 = 128 * 1024;
/// A connection to another datacenter is closed after this long without a picture.
const FILE_IDLE: Duration = Duration::from_secs(60);

/// What every account shares.
pub(crate) struct Shared {
    pub root: PathBuf,
    pub sink: Arc<dyn EventSink>,
    pub lookup: Lookup,
    /// Replaced in tests, so they never reach the network.
    pub dial: Arc<dyn Dial>,
}

/// Whoever holds this hands over events. What the storage notes about events is written under it as well.
#[derive(Default)]
pub(crate) struct Turn {
    /// The account stopped: nothing may follow.
    closed: bool,
}

pub(crate) struct Account {
    id: AccountId,
    shared: Arc<Shared>,
    pub keys: ApiKeys,
    pub storage: Arc<Storage>,
    pub link: Link,
    pub stage: tokio::sync::Mutex<Stage>,
    pub way: watch::Sender<Way>,
    pub turn: tokio::sync::Mutex<Turn>,
    /// The updates of the line opened at the start, until the login is done.
    pub updates: tokio::sync::Mutex<Option<mpsc::Receiver<UpdatesLike>>>,
    /// Shows login codes.
    pub coder: Mutex<Option<JoinHandle<()>>>,
    runner: Mutex<Option<JoinHandle<()>>>,
    follower: Mutex<Option<JoinHandle<()>>>,
    stop: watch::Sender<bool>,
    online: AtomicBool,
    ended: AtomicBool,
    /// One send at a time, so messages leave in the order they were written.
    sending: tokio::sync::Mutex<()>,
    outbox: Mutex<Outbox>,
    /// Messages that the server wants later, in order.
    held: Mutex<Vec<(Message, u32)>>,
    pictures: Pace,
    /// Datacenters that know our login, and the last time a picture came from another one.
    files: Mutex<(HashSet<i32>, Option<Instant>)>,
}

pub(crate) struct Running {
    pub account: Arc<Account>,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Running {
    pub async fn open(shared: Arc<Shared>, id: AccountId, keys: ApiKeys) -> Result<Running> {
        let folder = shared.root.join("accounts").join(&id.0);
        std::fs::create_dir_all(&folder).context("create account folder")?;
        let path = folder.join("session.db");
        let storage = spawn_blocking(move || Storage::open(&path)).await?.context("open session database")?;
        let storage = Arc::new(storage);
        let Line { wire, updates, runner } = shared.dial.dial(storage.clone(), keys.id);
        let (stop, stopping) = watch::channel(false);
        let signed_in = storage.own().is_some();
        let account = Arc::new(Account {
            id,
            shared,
            keys,
            link: Link::new(storage.clone(), wire, stopping),
            storage,
            stage: tokio::sync::Mutex::new(if signed_in { Stage::Done } else { Stage::Phone }),
            way: watch::Sender::new(if signed_in { Way::Typed } else { Way::CodesEnded }),
            turn: Default::default(),
            updates: tokio::sync::Mutex::new(Some(updates)),
            coder: Mutex::default(),
            runner: Mutex::new(Some(runner)),
            follower: Mutex::default(),
            stop,
            online: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            sending: Default::default(),
            outbox: Mutex::default(),
            held: Mutex::default(),
            pictures: Pace::default(),
            files: Mutex::default(),
        });
        if signed_in {
            account.follow();
        }
        Ok(Running { account })
    }

    /// Returns after the last event of this account was handled and its session file was closed.
    pub async fn close(self) {
        if self.close_and(false).await.is_err() {
            log::error!("account did not stop cleanly");
        }
    }

    async fn close_and(self, forget: bool) -> Result<()> {
        let account = self.account;
        account.stop.send_replace(true);
        // First this one, because it may start the follower.
        let coder = lock(&account.coder).take();
        if let Some(coder) = coder
            && coder.await.is_err()
        {
            log::error!("login task failed");
        }
        let follower = lock(&account.follower).take();
        if let Some(follower) = follower
            && follower.await.is_err()
        {
            log::error!("account task failed");
        }
        account.turn.lock().await.closed = true;
        account.hang_up().await;
        let forgotten = if forget { account.storage.reset() } else { Ok(()) };
        let storage = Arc::downgrade(&account.storage);
        drop(account);
        let released = async {
            while storage.strong_count() > 0 {
                sleep(Duration::from_millis(5)).await;
            }
        };
        if timeout(Duration::from_secs(5), released).await.is_err() {
            log::warn!("session database is still in use after stop");
        }
        forgotten.context("forget the session")
    }

    pub async fn logout(self) -> Result<()> {
        let account = &self.account;
        if !account.is_signed_in() || account.has_ended() {
            self.close().await;
            return Ok(());
        }
        let done = matches!(account.link.ask(&functions::auth::LogOut {}).await, Ok(_) | Err(Fault::LoggedOut));
        // The follower may notice the end by itself; only one of us reports it.
        let told = account.ended.swap(true, SeqCst);
        let (id, sink) = (account.id.clone(), account.shared.sink.clone());
        let closed = self.close_and(done || told).await;
        if told {
            return closed;
        }
        if !done {
            emit(sink, id, vec![Event::Disconnected]).await?;
            bail!("Telegram did not confirm the logout; the account is stopped but still signed in");
        }
        emit(sink, id, vec![Event::LoggedOut]).await?;
        closed
    }
}

async fn emit(sink: Arc<dyn EventSink>, id: AccountId, events: Vec<Event>) -> Result<()> {
    spawn_blocking(move || events.into_iter().try_for_each(|event| sink.handle(&id, event)))
        .await
        .map_err(|_| anyhow!("event sink panicked"))?
}

pub(crate) fn now() -> Result<i64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs().try_into()?)
}

fn now_millis() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis() as i64)
}

/// For methods that the user waits for.
fn explain(fault: Fault) -> anyhow::Error {
    match fault {
        Fault::Offline => Error::Offline.into(),
        Fault::Wait(seconds) => Error::TooMany { seconds: Some(seconds) }.into(),
        other => other.into(),
    }
}

/// A chat with what requests need to name it.
#[derive(Clone, Debug)]
struct Target {
    peer: Peer,
    known: Known,
}

impl Target {
    fn input(&self) -> Result<enums::InputPeer> {
        let hash = || self.known.hash.context("the server did not say how to reach this chat");
        Ok(match self.peer {
            Peer::User(user_id) => types::InputPeerUser { user_id, access_hash: hash()? }.into(),
            Peer::Group(chat_id) => types::InputPeerChat { chat_id }.into(),
            Peer::Channel(channel_id) => types::InputPeerChannel { channel_id, access_hash: hash()? }.into(),
        })
    }

    /// Set for channels and supergroups, which have requests of their own.
    fn channel(&self) -> Result<Option<enums::InputChannel>> {
        let Peer::Channel(channel_id) = self.peer else { return Ok(None) };
        let access_hash = self.known.hash.context("the server did not say how to reach this chat")?;
        Ok(Some(types::InputChannel { channel_id, access_hash }.into()))
    }
}

type Quotes = HashMap<(Peer, i32), Quote>;

/// Messages with the peers they name.
#[derive(Default)]
struct Page {
    messages: Vec<enums::Message>,
    people: People,
}

impl From<enums::messages::Messages> for Page {
    fn from(answer: enums::messages::Messages) -> Self {
        use enums::messages::Messages;
        let (messages, users, chats) = match answer {
            Messages::Messages(page) => (page.messages, page.users, page.chats),
            Messages::Slice(page) => (page.messages, page.users, page.chats),
            Messages::ChannelMessages(page) => (page.messages, page.users, page.chats),
            Messages::NotModified(_) => return Page::default(),
        };
        Page { messages, people: People::new(&users, &chats) }
    }
}

impl Account {
    /// The session is over and only a new start can bring it back.
    pub fn has_ended(&self) -> bool {
        self.ended.load(SeqCst)
    }

    pub fn is_online(&self) -> bool {
        self.online.load(SeqCst)
    }

    pub fn is_signed_in(&self) -> bool {
        self.storage.own().is_some()
    }

    pub fn wants_other(&self, keys: &ApiKeys) -> bool {
        !self.is_signed_in() && self.keys != *keys
    }

    fn own(&self) -> Result<i64> {
        self.storage.own().context("account is not signed in yet")
    }

    fn own_address(&self) -> Result<String> {
        Ok(Peer::User(self.own()?).address(false))
    }

    fn outbox(&self) -> MutexGuard<'_, Outbox> {
        lock(&self.outbox)
    }

    /// Ends the current line and waits for it.
    pub async fn hang_up(&self) {
        self.link.wire().quit();
        let runner = lock(&self.runner).take();
        if let Some(mut runner) = runner
            && timeout(Duration::from_secs(5), &mut runner).await.is_err()
        {
            // It is still trying to connect.
            runner.abort();
        }
    }

    pub async fn emit(&self, events: Vec<Event>) -> Result<()> {
        self.emit_in(&mut *self.turn.lock().await, events).await
    }

    pub async fn emit_in(&self, turn: &mut Turn, events: Vec<Event>) -> Result<()> {
        ensure!(!turn.closed, "account is stopped");
        if events.is_empty() {
            return Ok(());
        }
        emit(self.shared.sink.clone(), self.id.clone(), events).await
    }

    /// Ends the login.
    pub async fn signed_in(self: &Arc<Self>, user: enums::User) -> Result<()> {
        let own = user.id();
        for person in People::new(&[user], &[]).full {
            self.storage.save_person(&person)?;
        }
        self.storage.sign_in(own)?;
        self.follow();
        Ok(())
    }

    /// The peer of an address. An unknown one is an error, except for a person in a deletion or a reaction.
    fn target(&self, address: &str) -> Result<Target> {
        for peer in Peer::from_address(address) {
            if let Some(known) = self.storage.known(peer)? {
                return Ok(Target { peer, known });
            }
        }
        bail!("unknown chat")
    }

    fn is_broadcast(&self, people: &People, peer: Peer) -> bool {
        if !matches!(peer, Peer::Channel(_)) {
            return false;
        }
        match people.full.iter().find(|person| person.peer == peer) {
            Some(person) => person.broadcast,
            None => self.storage.known(peer).ok().flatten().is_some_and(|known| known.broadcast),
        }
    }

    fn address(&self, people: &People, peer: Peer) -> String {
        peer.address(self.is_broadcast(people, peer))
    }

    fn name(&self, people: &People, peer: Peer) -> Option<String> {
        people.name(peer).or_else(|| self.storage.known(peer).ok()??.name)
    }

    fn map(&self, message: &enums::Message, people: &People, quoted: &Quotes) -> Result<Option<Message>> {
        let view = View {
            own: self.own()?,
            is_broadcast: &|peer| self.is_broadcast(people, peer),
            name: &|peer| self.name(people, peer),
            read_to: &|peer| self.storage.known(peer).ok().flatten().map_or(0, |known| known.read_to),
            quoted,
        };
        Ok(map::message(message, &view))
    }

    /// Notes what a response said about peers. Reports new names and pictures of those that were known before.
    async fn learn(&self, turn: &mut Turn, people: &People) -> Result<()> {
        for person in &people.full {
            let mut events = Vec::new();
            if let Some(known) = self.storage.known(person.peer)? {
                let same_hash = person.hash.is_none() || person.hash == known.hash;
                let same_name = person.name == known.name;
                let same_photo = person.photo == known.photo;
                if same_hash && same_name && same_photo && person.broadcast == known.broadcast {
                    continue;
                }
                let address = person.peer.address(person.broadcast);
                if let Some(name) = person.name.clone().filter(|_| known.listed && !same_name) {
                    events.push(Event::ChatName { chat: ChatId(address.clone()), name });
                }
                if !same_photo {
                    events.push(Event::AvatarChanged { jid: address });
                }
            }
            self.emit_in(turn, events).await?;
            self.storage.save_person(person)?;
        }
        Ok(())
    }

    /// The messages that these ones answer, from the same page or, in one request per kind of chat, from the server.
    /// Without them the answers are shown without a quote.
    /// `channels`: also ask for those in channels and supergroups, which takes a request for each of them.
    /// Fails only without a connection.
    async fn quotes(&self, messages: &[enums::Message], people: &People, channels: bool) -> Result<Quotes> {
        let mut quotes = Quotes::new();
        let mut missing: HashMap<Option<i64>, Vec<i32>> = HashMap::new();
        for message in messages {
            let enums::Message::Message(answer) = message else { continue };
            let Some((id, _)) = map::answered(answer) else { continue };
            let chat = Peer::from(&answer.peer_id);
            // Its first id was replaced already, and so was the quote in it.
            if quotes.contains_key(&(chat, id)) || self.outbox().has_final(chat, answer.id) {
                continue;
            }
            let here = messages.iter().find(|message| message.id() == id && map::chat_of(message) == Some(chat));
            if let Some(found) = here {
                let found = self.map(found, people, &Quotes::new())?;
                quotes.extend(found.as_ref().and_then(map::quote_of).map(|quote| ((chat, id), quote)));
                continue;
            }
            let channel = if let Peer::Channel(channel) = chat { Some(channel) } else { None };
            if channel.is_some() && !channels {
                continue;
            }
            missing.entry(channel).or_default().push(id);
        }
        for (channel, mut ids) in missing {
            ids.truncate(HISTORY_LIMIT as usize);
            let id = ids.into_iter().map(|id| types::InputMessageId { id }.into()).collect();
            let answer = match channel {
                Some(channel) => {
                    let peer = Peer::Channel(channel);
                    let known = self.storage.known(peer)?.unwrap_or_default();
                    let Ok(Some(channel)) = (Target { peer, known }).channel() else { continue };
                    self.link.ask(&functions::channels::GetMessages { channel, id }).await
                }
                None => self.link.ask(&functions::messages::GetMessages { id }).await,
            };
            let answer = match answer {
                Ok(answer) => answer,
                Err(fault @ (Fault::Offline | Fault::LoggedOut)) => return Err(fault.into()),
                Err(_) => continue,
            };
            let page = Page::from(answer);
            self.learn(&mut *self.turn.lock().await, &page.people).await?;
            for message in &page.messages {
                let Some(chat) = map::chat_of(message) else { continue };
                let found = self.map(message, &page.people, &Quotes::new())?;
                quotes.extend(found.as_ref().and_then(map::quote_of).map(|quote| ((chat, message.id()), quote)));
            }
        }
        Ok(quotes)
    }

    /// Emits messages as History, oldest first, then their edits and reactions. Returns how many there were.
    async fn show_past(&self, turn: &mut Turn, messages: &[enums::Message], people: &People, quotes: &Quotes) -> Result<usize> {
        let mut shown = Vec::new();
        for message in messages {
            shown.extend(self.map(message, people, quotes)?.map(|mapped| (message, mapped)));
        }
        shown.sort_by_key(|(message, mapped)| (mapped.timestamp, message.id()));
        let mapped: Vec<Message> = shown.iter().map(|(_, mapped)| mapped.clone()).collect();
        let count = mapped.len();
        if count > 0 {
            self.emit_in(turn, vec![Event::History(mapped)]).await?;
        }
        for (message, mapped) in &shown {
            self.after_message(turn, message, mapped, people).await?;
        }
        Ok(count)
    }

    /// What a message carries besides its text.
    async fn after_message(&self, turn: &mut Turn, raw: &enums::Message, shown: &Message, people: &People) -> Result<()> {
        let Some(peer) = map::chat_of(raw) else { return Ok(()) };
        if shown.from_me && shown.delivery < Delivery::Read {
            self.storage.add_outgoing(peer, raw.id())?;
        }
        let enums::Message::Message(message) = raw else { return Ok(()) };
        if let Some(edited) = map::edited_at(message) {
            let edited = Event::Edited { target: shown.key(), body: shown.body.clone(), timestamp: edited * 1000 };
            self.emit_in(turn, vec![edited]).await?;
        }
        if let Some(enums::MessageReactions::Reactions(reactions)) = &message.reactions {
            self.reacted(turn, shown.key(), peer, message.id, reactions, people).await?;
        }
        Ok(())
    }

    /// Reports what is new in the server's list of reactions.
    async fn reacted(
        &self,
        turn: &mut Turn,
        target: MessageKey,
        peer: Peer,
        id: i32,
        reactions: &types::MessageReactions,
        people: &People,
    ) -> Result<()> {
        let own = self.own()?;
        let list = map::reactions(reactions, own);
        let stored = self.storage.reactions(peer, id)?;
        let mut current = HashSet::new();
        for made in list.known {
            let sender = self.address(people, made.sender);
            current.insert(sender.clone());
            let name = self.name(people, made.sender);
            let date = made.date.map(|date| date * 1000);
            self.set_reaction(turn, &target, (peer, id), &stored, (sender, name), Some(made.emoji), date).await?;
        }
        let own = Peer::User(own).address(false);
        for gone in stored.iter().filter(|stored| stored.emoji.is_some() && !current.contains(&stored.sender)) {
            if list.complete || (list.own_known && gone.sender == own) {
                self.set_reaction(turn, &target, (peer, id), &stored, (gone.sender.clone(), None), None, None).await?;
            }
        }
        Ok(())
    }

    /// `date`: in milliseconds, when the server told it. The app keeps the newest, so a change always gets a later time.
    #[allow(clippy::too_many_arguments)]
    async fn set_reaction(
        &self,
        turn: &mut Turn,
        target: &MessageKey,
        (peer, id): (Peer, i32),
        stored: &[StoredReaction],
        (sender, sender_name): (String, Option<String>),
        emoji: Option<String>,
        date: Option<i64>,
    ) -> Result<()> {
        let before = stored.iter().find(|stored| stored.sender == sender);
        if before.map(|before| &before.emoji) == Some(&emoji) {
            return Ok(());
        }
        let timestamp = match before {
            Some(before) => now_millis().max(before.timestamp + 1).max(date.unwrap_or_default()),
            None => date.unwrap_or_else(now_millis),
        };
        let from_me = sender == self.own_address()?;
        let made = StoredReaction { sender: sender.clone(), emoji: emoji.clone(), timestamp };
        let sender_name = sender_name.filter(|_| !from_me);
        self.emit_in(turn, vec![Event::Reaction { target: target.clone(), sender, sender_name, from_me, emoji, timestamp }])
            .await?;
        self.storage.save_reaction(peer, id, &made)?;
        Ok(())
    }

    /// The other side read our messages up to this one.
    async fn read_by_others(&self, turn: &mut Turn, people: &People, peer: Peer, last: i32) -> Result<()> {
        let ids: Vec<String> = self.storage.outgoing(peer, last)?.iter().map(i32::to_string).collect();
        if !ids.is_empty() {
            let chat = ChatId(self.address(people, peer));
            self.emit_in(turn, vec![Event::Delivery { chat, ids, delivery: Delivery::Read }]).await?;
        }
        self.storage.set_read_to(peer, last)?;
        Ok(())
    }

    async fn lookup(&self, id: String) -> Result<Vec<MessageKey>> {
        let (lookup, account) = (self.shared.lookup.clone(), self.id.clone());
        spawn_blocking(move || lookup(&account, &id)).await.map_err(|_| anyhow!("message lookup panicked"))
    }

    /// The stored message with this id in this chat.
    async fn stored_in(&self, chat: &str, id: i32) -> Result<Option<MessageKey>> {
        Ok(self.lookup(id.to_string()).await?.into_iter().find(|key| key.chat.0 == chat))
    }

    /// The message under its final id, when that is known by now.
    fn settled(&self, message: &Message) -> Message {
        let outbox = self.outbox();
        let mut message = message.clone();
        let quoted = message.quote.as_mut().map(|quote| &mut quote.id);
        for id in [Some(&mut message.id), quoted].into_iter().flatten() {
            if let Some(last) = outbox.final_id(id) {
                *id = last.to_string();
            }
        }
        message
    }

    /// The message ready for a request about it, and its number.
    fn sent(&self, message: &Message) -> Result<(Message, i32)> {
        let message = self.settled(message);
        let id = message.id.parse().map_err(|_| anyhow!("the message was not sent yet"))?;
        Ok((message, id))
    }

    pub async fn send_text(self: &Arc<Self>, chat: &ChatId, text: &str, reply_to: Option<&Message>) -> Result<String> {
        ensure!(!text.trim().is_empty(), "empty message");
        let target = self.target(&chat.0)?;
        let quote = match reply_to {
            Some(message) => {
                ensure!(message.chat == *chat, "the quoted message is from another chat");
                map::quote_of(&self.sent(message)?.0)
            }
            None => None,
        };
        let random = new_random();
        // What is posted in a channel is from the channel.
        let sender = if target.known.broadcast { chat.0.clone() } else { self.own_address()? };
        let message = Message {
            id: first_id(random),
            chat: chat.clone(),
            sender,
            from_me: true,
            timestamp: now()?,
            body: text.to_owned(),
            delivery: Delivery::Pending,
            quote,
            ..Default::default()
        };
        self.emit(vec![Event::Message(message.clone())]).await?;
        self.deliver(&message).await?;
        Ok(message.id)
    }

    /// Sends a stored message. Without a connection it stays Pending for the next `resend`.
    pub async fn deliver(self: &Arc<Self>, message: &Message) -> Result<()> {
        let _turn = self.sending.lock().await;
        if self.waits_behind(message, BUSY_TRIES) { Ok(()) } else { self.send(message, BUSY_TRIES).await }
    }

    /// Whether earlier messages still wait. Then this one waits after them.
    fn waits_behind(&self, message: &Message, tries: u32) -> bool {
        let mut held = lock(&self.held);
        if !held.is_empty() && !held.iter().any(|(waiting, _)| waiting.id == message.id) {
            held.push((message.clone(), tries));
        }
        !held.is_empty()
    }

    /// `sending` is held by the caller.
    async fn send(self: &Arc<Self>, message: &Message, tries: u32) -> Result<()> {
        // A pending list read just before the confirmation may still name a finished one.
        let Some(random) = random_of(&message.id).filter(|random| !self.outbox().is_finished(*random)) else {
            return Ok(());
        };
        if !self.is_online() {
            return Ok(());
        }
        let message = self.settled(message);
        let request = self.request(&message, random);
        let Ok((target, request)) = request else { return self.failed(&message).await };
        self.outbox().begin(random, message.key());
        let fault = match self.link.ask(&request).await {
            Ok(answer) => match sent_id(&answer, random) {
                Some(id) => return self.confirm(random, id).await,
                None => return self.accepted(&message, random).await,
            },
            Err(fault) => fault,
        };
        if fault.is("RANDOM_ID_DUPLICATE") {
            // It was sent before, but the answer got lost.
            return match self.find_sent(&target, &message).await? {
                Some(id) => self.confirm(random, id).await,
                None => self.accepted(&message, random).await,
            };
        }
        // The updates may have confirmed it all the same.
        self.outbox().give_up(random);
        let wait = match fault {
            Fault::Offline | Fault::LoggedOut | Fault::Broken => return Ok(()),
            Fault::Wait(seconds) => Some((seconds, tries)),
            Fault::Refused { code, .. } if !(400..500).contains(&code) => Some((BUSY_WAIT, tries - 1)),
            Fault::Refused { .. } => None,
        };
        match wait {
            Some((seconds, tries)) => {
                if seconds <= LONGEST_HOLD && tries > 0 {
                    self.hold(message, seconds, tries);
                }
                Ok(())
            }
            None => {
                log::warn!("a message was refused by the server");
                self.failed(&message).await
            }
        }
    }

    fn request(&self, message: &Message, random_id: i64) -> Result<(Target, functions::messages::SendMessage)> {
        let target = self.target(&message.chat.0)?;
        let quoted = message.quote.as_ref().and_then(|quote| quote.id.parse().ok());
        let reply_to = quoted.map(|reply_to_msg_id| {
            let reply = types::InputReplyToMessage {
                reply_to_msg_id,
                top_msg_id: None,
                reply_to_peer_id: None,
                quote_text: None,
                quote_entities: None,
                quote_offset: None,
                monoforum_peer_id: None,
                todo_item_id: None,
                poll_option: None,
                quote_rich: None,
            };
            reply.into()
        });
        let request = functions::messages::SendMessage {
            no_webpage: false,
            silent: false,
            background: false,
            clear_draft: false,
            noforwards: false,
            update_stickersets_order: false,
            invert_media: false,
            allow_paid_floodskip: false,
            peer: target.input()?,
            reply_to,
            message: message.body.clone(),
            random_id,
            reply_markup: None,
            entities: None,
            schedule_date: None,
            schedule_repeat_period: None,
            send_as: None,
            quick_reply_shortcut: None,
            effect: None,
            allow_paid_stars: None,
            suggested_post: None,
            rich_message: None,
        };
        Ok((target, request))
    }

    /// Tries again after the wait, and everything that was written meanwhile after it.
    fn hold(self: &Arc<Self>, message: Message, seconds: u32, tries: u32) {
        lock(&self.held).push((message, tries));
        let account = self.clone();
        // Boxed, because this leads back to `send`.
        let retry: std::pin::Pin<Box<dyn Future<Output = ()> + Send>> = Box::pin(async move {
            if account.link.unless_stopped(sleep(Duration::from_secs(seconds.into()))).await.is_none() {
                return;
            }
            let _turn = account.sending.lock().await;
            let waiting = std::mem::take(&mut *lock(&account.held));
            for (message, tries) in waiting {
                if account.waits_behind(&message, tries) {
                    continue;
                }
                if account.send(&message, tries).await.is_err() {
                    log::error!("the state of a message was not stored");
                }
            }
        });
        tokio::spawn(retry);
    }

    async fn failed(&self, message: &Message) -> Result<()> {
        let (chat, ids) = (message.chat.clone(), vec![message.id.clone()]);
        self.emit(vec![Event::Delivery { chat, ids, delivery: Delivery::Failed }]).await
    }

    /// The server has it but did not tell the final id.
    async fn accepted(&self, message: &Message, random: i64) -> Result<()> {
        let mut turn = self.turn.lock().await;
        if self.outbox().is_finished(random) {
            return Ok(());
        }
        self.outbox().give_up(random);
        let (chat, ids) = (message.chat.clone(), vec![message.id.clone()]);
        self.emit_in(&mut turn, vec![Event::Delivery { chat, ids, delivery: Delivery::Sent }]).await
    }

    /// Reports the final id of a message from here. The answer and the updates both tell it; the first one counts.
    async fn confirm(&self, random: i64, id: i32) -> Result<()> {
        let mut turn = self.turn.lock().await;
        if self.outbox().is_finished(random) {
            return Ok(());
        }
        let waiting = self.outbox().waiting(random);
        let target = match waiting {
            Some(target) => target,
            // Written in an earlier run.
            None => match self.lookup(first_id(random)).await?.into_iter().next() {
                Some(target) => target,
                None => return Ok(()),
            },
        };
        let Ok(peer) = self.target(&target.chat.0) else { return Ok(()) };
        let read = id <= peer.known.read_to;
        let (chat, ids) = (target.chat.clone(), vec![id.to_string()]);
        let delivery = if read { Delivery::Read } else { Delivery::Sent };
        let events = vec![Event::Renumbered { target, id: id.to_string() }, Event::Delivery { chat, ids, delivery }];
        self.emit_in(&mut turn, events).await?;
        self.outbox().finish(random, peer.peer, id);
        if !read {
            self.storage.add_outgoing(peer.peer, id)?;
        }
        Ok(())
    }

    /// Looks for a message that was sent before, among the newest of its chat.
    async fn find_sent(&self, target: &Target, message: &Message) -> Result<Option<i32>> {
        let Ok(answer) = self.link.ask(&history(target.input()?, 0, HISTORY_LIMIT as i32)).await else { return Ok(None) };
        let own = target.peer == Peer::User(self.own()?);
        let page = Page::from(answer);
        let outbox = self.outbox();
        let found = page.messages.iter().filter_map(|found| match found {
            enums::Message::Message(found) => Some(found),
            _ => None,
        });
        let found = found
            .filter(|found| found.out || own)
            .filter(|found| found.message.trim() == message.body.trim())
            .filter(|found| i64::from(found.date) >= message.timestamp - CLOCK_SLACK)
            .filter(|found| !outbox.has_final(target.peer, found.id));
        // The oldest: when the same text was sent twice, the first one is asked for first.
        Ok(found.map(|found| found.id).min())
    }

    /// A request that the user waits for.
    async fn change<R: RemoteCall>(&self, request: &R) -> Result<R::Return> {
        ensure!(self.is_online(), Error::Offline);
        match timeout(ANSWER_TIME, self.link.ask(request)).await {
            Ok(answer) => answer.map_err(explain),
            Err(_) => bail!("the server did not confirm it; it may still have worked"),
        }
    }

    pub async fn react(&self, message: &Message, emoji: Option<&str>) -> Result<()> {
        let emoji = emoji.filter(|emoji| !emoji.is_empty()).map(str::to_owned);
        ensure!(!message.deleted, "the message was deleted");
        let (message, id) = self.sent(message)?;
        let target = self.target(&message.chat.0)?;
        let reaction = emoji.iter().map(|emoji| types::ReactionEmoji { emoticon: emoji.clone() }.into()).collect();
        let request = functions::messages::SendReaction {
            big: false,
            add_to_recent: true,
            peer: target.input()?,
            msg_id: id,
            reaction: Some(reaction),
        };
        unless_same(self.change(&request).await)?;
        let mut turn = self.turn.lock().await;
        let stored = self.storage.reactions(target.peer, id)?;
        let sender = (self.own_address()?, None);
        self.set_reaction(&mut turn, &message.key(), (target.peer, id), &stored, sender, emoji, None).await
    }

    pub async fn edit(&self, message: &Message, text: &str) -> Result<()> {
        ensure!(!text.trim().is_empty(), "empty message");
        ensure!(message.kind == Kind::Text, "only text can be edited");
        let (message, id) = self.changeable(message)?;
        let request = functions::messages::EditMessage {
            no_webpage: false,
            invert_media: false,
            peer: self.target(&message.chat.0)?.input()?,
            id,
            message: Some(text.to_owned()),
            media: None,
            reply_markup: None,
            entities: None,
            schedule_date: None,
            schedule_repeat_period: None,
            quick_reply_shortcut_id: None,
            rich_message: None,
        };
        let edited = unless_same(self.change(&request).await)?.as_ref().and_then(|answer| edit_date(answer, id));
        let timestamp = edited.map_or_else(now_millis, |seconds| seconds * 1000);
        self.emit(vec![Event::Edited { target: message.key(), body: text.to_owned(), timestamp }]).await
    }

    pub async fn delete(&self, message: &Message) -> Result<()> {
        let (message, id) = self.changeable(message)?;
        let target = self.target(&message.chat.0)?;
        match target.channel()? {
            Some(channel) => {
                self.change(&functions::channels::DeleteMessages { channel, id: vec![id] }).await?;
            }
            None => {
                self.change(&functions::messages::DeleteMessages { revoke: true, id: vec![id] }).await?;
            }
        }
        self.emit(vec![Event::Deleted { target: message.key() }]).await
    }

    fn changeable(&self, message: &Message) -> Result<(Message, i32)> {
        ensure!(message.from_me, "only own messages can be changed");
        ensure!(!message.deleted, "the message was deleted");
        self.sent(message)
    }

    pub async fn mark_read(&self, chat: &ChatId, messages: Vec<Message>) -> Result<()> {
        let unread = messages.iter().filter(|message| !message.from_me && message.chat == *chat);
        let Some(max_id) = unread.filter_map(|message| message.id.parse().ok()).max() else { return Ok(()) };
        let target = self.target(&chat.0)?;
        match target.channel()? {
            Some(channel) => {
                self.change(&functions::channels::ReadHistory { channel, max_id }).await?;
            }
            None => {
                self.change(&functions::messages::ReadHistory { peer: target.input()?, max_id }).await?;
            }
        }
        Ok(())
    }

    pub async fn load_history(&self, chat: &ChatId, before: Option<&str>, limit: u32) -> Result<usize> {
        let target = self.target(&chat.0)?;
        // Nothing older is stored than a message that was not sent yet.
        let mut offset = before.and_then(|id| self.outbox().final_id(id)).unwrap_or(0);
        loop {
            let request = history(target.input()?, offset, limit.clamp(1, HISTORY_LIMIT) as i32);
            let page = Page::from(self.change(&request).await?);
            let Some(oldest) = page.messages.iter().map(enums::Message::id).min() else { return Ok(0) };
            self.learn(&mut *self.turn.lock().await, &page.people).await?;
            let quotes = self.quotes(&page.messages, &page.people, true).await.map_err(|error| match error.downcast() {
                Ok(fault) => explain(fault),
                Err(error) => error,
            })?;
            let shown = self.show_past(&mut *self.turn.lock().await, &page.messages, &page.people, &quotes).await?;
            // A page can hold nothing to show, which is not the start of the chat.
            if shown > 0 || (offset != 0 && oldest >= offset) {
                return Ok(shown);
            }
            offset = oldest;
        }
    }

    pub async fn avatar(self: &Arc<Self>, jid: &str, known: Option<&str>) -> Result<Avatar> {
        let target = self.target(jid)?;
        // Known from the updates, so this needs no request and no pause.
        let Some((photo_id, dc)) = target.known.photo else { return Ok(Avatar::None) };
        let tag = photo_id.to_string();
        if known == Some(tag.as_str()) {
            return Ok(Avatar::Unchanged);
        }
        self.pictures
            .run(async {
                ensure!(self.is_online(), Error::Offline);
                let place = types::InputPeerPhotoFileLocation { big: false, peer: target.input()?, photo_id };
                let answer = timeout(PICTURE_TIME, self.file(dc, place.into())).await;
                let jpeg = match answer.map_err(|_| anyhow!("the picture took too long"))? {
                    Ok(jpeg) => jpeg,
                    // Changed or hidden since we heard of it; an update will tell.
                    Err(fault) if ["PHOTO_ID_INVALID", "LOCATION_INVALID", "FILE_ID_INVALID"].iter().any(|name| fault.is(name)) => {
                        return Ok(Avatar::None);
                    }
                    Err(fault) => return Err(explain(fault)),
                };
                ensure!(jpeg.starts_with(&[0xff, 0xd8]) && jpeg.len() < PICTURE_SIZE as usize, "the picture is not a small JPEG");
                Ok(Avatar::New { tag, jpeg })
            })
            .await
    }

    /// Downloads a small file from the datacenter that has it.
    async fn file(self: &Arc<Self>, dc: i32, location: enums::InputFileLocation) -> Result<Vec<u8>, Fault> {
        let request =
            functions::upload::GetFile { precise: false, cdn_supported: false, location, offset: 0, limit: PICTURE_SIZE };
        let mut dc = dc;
        let mut tries = 0;
        let answer = loop {
            tries += 1;
            let home = self.link.home()?;
            if dc != home && !lock(&self.files).0.contains(&dc) {
                self.introduce(dc).await?;
            }
            match self.link.ask_in(dc, &request).await {
                Err(Fault::Refused { code: 303, value: Some(other), .. }) if tries < 3 => dc = other as i32,
                // Only that datacenter forgot us; the home one decides about the session.
                Err(Fault::LoggedOut) if dc != home && tries < 3 => {
                    lock(&self.files).0.remove(&dc);
                }
                Err(Fault::LoggedOut) if dc != home => return Err(Fault::Broken),
                answer => break answer,
            }
        };
        if dc != self.link.home()? {
            self.hang_up_later(dc);
        }
        match answer? {
            enums::upload::File::File(file) => Ok(file.bytes),
            enums::upload::File::CdnRedirect(_) => Err(Fault::Broken),
        }
    }

    /// Takes our login to another datacenter.
    async fn introduce(&self, dc: i32) -> Result<(), Fault> {
        let exported = self.link.ask(&functions::auth::ExportAuthorization { dc_id: dc }).await?;
        let enums::auth::ExportedAuthorization::Authorization(pass) = exported;
        self.link.ask_in(dc, &functions::auth::ImportAuthorization { id: pass.id, bytes: pass.bytes }).await?;
        lock(&self.files).0.insert(dc);
        Ok(())
    }

    /// An idle connection costs memory and a ping every minute.
    fn hang_up_later(self: &Arc<Self>, dc: i32) {
        let now = Instant::now();
        lock(&self.files).1 = Some(now);
        let wire = self.link.wire();
        let account = self.clone();
        tokio::spawn(async move {
            if account.link.unless_stopped(sleep(FILE_IDLE)).await.is_some() && lock(&account.files).1 == Some(now) {
                wire.hang_up(dc);
            }
        });
    }
}

fn history(peer: enums::InputPeer, offset_id: i32, limit: i32) -> functions::messages::GetHistory {
    functions::messages::GetHistory { peer, offset_id, offset_date: 0, add_offset: 0, limit, max_id: 0, min_id: 0, hash: 0 }
}

pub(crate) fn updates_of(answer: &enums::Updates) -> &[enums::Update] {
    match answer {
        enums::Updates::Updates(all) => &all.updates,
        enums::Updates::Combined(all) => &all.updates,
        enums::Updates::UpdateShort(one) => std::slice::from_ref(&one.update),
        _ => &[],
    }
}

/// The final id of the message sent with this number.
fn sent_id(answer: &enums::Updates, random: i64) -> Option<i32> {
    if let enums::Updates::UpdateShortSentMessage(sent) = answer {
        return Some(sent.id);
    }
    updates_of(answer).iter().find_map(|update| match update {
        enums::Update::MessageId(update) if update.random_id == random => Some(update.id),
        _ => None,
    })
}

fn edit_date(answer: &enums::Updates, id: i32) -> Option<i64> {
    updates_of(answer).iter().find_map(|update| {
        let message = match update {
            enums::Update::EditMessage(update) => &update.message,
            enums::Update::EditChannelMessage(update) => &update.message,
            _ => return None,
        };
        let enums::Message::Message(message) = message else { return None };
        message.edit_date.filter(|_| message.id == id).map(i64::from)
    })
}

/// The server refuses a change that changes nothing. For the user it worked.
fn unless_same<T>(answer: Result<T>) -> Result<Option<T>> {
    match answer {
        Err(error) if error.downcast_ref::<Fault>().is_some_and(|fault| fault.is("MESSAGE_NOT_MODIFIED")) => Ok(None),
        answer => answer.map(Some),
    }
}

/// One picture request at a time, with a pause after each.
#[derive(Default)]
struct Pace(tokio::sync::Mutex<Option<Instant>>);

impl Pace {
    async fn run<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        let mut next = self.0.lock().await;
        if let Some(next) = *next {
            ensure!(next <= Instant::now() + PICTURE_GAP, "picture requests are paused");
            sleep_until(next).await;
        }
        let result = work.await;
        let refused = result.as_ref().is_err_and(|error| matches!(error.downcast_ref(), Some(Error::TooMany { .. })));
        *next = Some(Instant::now() + if refused { PICTURE_PAUSE } else { PICTURE_GAP });
        result
    }
}

#[cfg(test)]
#[path = "account_tests.rs"]
mod tests;
