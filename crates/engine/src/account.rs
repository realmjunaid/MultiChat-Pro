//! One running account: library events in, app events out, and the outgoing queue.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail, ensure};
use app_core::{AccountId, Avatar, ChatId, Delivery, Event, EventSink, Kind, Message, Quote};
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time::{Instant, sleep_until, timeout};
use whatsapp_rust::bot::Bot;
use whatsapp_rust::http::{HttpClient, HttpRequest};
use whatsapp_rust::proto_helpers::{MessageBuilderExt, build_quote_context};
use whatsapp_rust::store::SqliteStore;
use whatsapp_rust::transport::TransportFactory;
use whatsapp_rust::types::events::{
    Event as WaEvent, EventHandler, EventInterest, EventKind, InboundMessage, LazyHistorySync,
};
use whatsapp_rust::types::message::{AddressingMode, EditAttribute};
use whatsapp_rust::wacore::stanza::groups::GroupNotificationAction;
use whatsapp_rust::wacore::iq::contacts::ProfilePictureLookup;
use whatsapp_rust::wacore::store::DevicePropsOverride;
use whatsapp_rust::wacore::types::lid_pn::LearningSource;
use whatsapp_rust::waproto::whatsapp as wa;
use whatsapp_rust::{
    Client, DeregistrationOutcome, EditRequest, ErrorChainExt, HookResult, InboundDurabilityHook, Jid, MessageId,
    MessageRef, ProfilePictureRequest, ProfilePictureTarget, ProfilePictureType, SendError, SendOptions, SendRequest,
    SendResult,
};

use crate::map;

/// Present when the stored session was unlinked and must be replaced before the next start.
const UNLINKED_MARK: &str = "unlinked";
/// Each round shows QR codes for a few minutes; after that the user has to ask again.
const MAX_QR_ROUNDS: u32 = 5;
const HISTORY_CHUNK: usize = 200;
const REMEMBERED_ACKS: usize = 512;
/// How long to wait for the server to accept a reaction, edit or deletion.
const ANSWER_TIME: Duration = Duration::from_secs(20);
/// Receiving apps ignore later edits and deletions, so sending them would only change this side.
const EDIT_WINDOW: i64 = 20 * 60;
const DELETE_WINDOW: i64 = 60 * 60 * 60;
/// Quick picture lookups look like scraping.
const PICTURE_GAP: Duration = Duration::from_millis(300);
const PICTURE_PAUSE: Duration = Duration::from_secs(10 * 60);
const PICTURE_TIME: Duration = Duration::from_secs(20);
/// A preview is a few kilobytes.
const PICTURE_SIZE: usize = 1024 * 1024;

/// What every account shares.
pub(crate) struct Shared {
    pub root: PathBuf,
    pub sink: Arc<dyn EventSink>,
    pub http: Arc<dyn HttpClient>,
    /// Replaced in tests, so they never reach the network.
    pub transport: Option<Arc<dyn TransportFactory>>,
}

pub(crate) struct Account {
    id: AccountId,
    folder: PathBuf,
    shared: Arc<Shared>,
    client: RwLock<Arc<Client>>,
    outbox: Mutex<Outbox>,
    /// One send at a time, so messages leave in the order they were written.
    sending: tokio::sync::Mutex<()>,
    answers: Mutex<Answers>,
    pictures: Pace,
    /// Groups whose name was already asked for or received.
    named_groups: Mutex<HashSet<Jid>>,
    /// The phone address by hidden id (LID), for every ChatMoved of this run. Locked while events are
    /// handed over, so that no event with the old address can follow the move.
    moved: tokio::sync::Mutex<HashMap<String, String>>,
    /// One group name request at a time, so a long absence does not end in a burst.
    asking_name: tokio::sync::Mutex<()>,
    /// Counts connections, so a message is written at most once on each.
    connection: AtomicU64,
    connected: AtomicBool,
    stopping: AtomicBool,
    logging_out: AtomicBool,
    logged_out: AtomicBool,
    ended: AtomicBool,
    qr_expired: AtomicBool,
}

pub(crate) struct Running {
    pub account: Arc<Account>,
    supervisor: JoinHandle<()>,
}

enum Job {
    Event(Arc<WaEvent>),
    End,
}

impl Running {
    pub async fn open(shared: Arc<Shared>, id: AccountId) -> Result<Running> {
        let folder = shared.root.join("accounts").join(&id.0);
        std::fs::create_dir_all(&folder).context("create account folder")?;
        let path = folder.join("session.db");
        let store = SqliteStore::open(path.to_str().context("data folder is not valid Unicode")?)
            .await
            .context("open session database")?;
        let mark = folder.join(UNLINKED_MARK);
        if mark.try_exists()? {
            let database = store.database();
            if database.device_exists(store.device_id()).await? {
                database.reset_device(store.device_id()).await.context("reset unlinked session")?;
            }
            std::fs::remove_file(&mark)?;
        }

        let (events, event_jobs) = unbounded_channel();
        let (history, history_jobs) = unbounded_channel();
        // The client's handlers need the account and the account needs the client,
        // so the handlers get a slot that is filled right after.
        let slot = AccountSlot::default();
        let build = {
            let (shared, slot) = (shared.clone(), slot.clone());
            let (events, history) = (events.clone(), history.clone());
            move || build(shared.clone(), store.clone(), slot.clone(), events.clone(), history.clone())
        };
        let bot = build().await?;
        let account = Arc::new(Account {
            id,
            folder,
            shared,
            client: RwLock::new(bot.client()),
            outbox: Mutex::default(),
            sending: Default::default(),
            answers: Mutex::default(),
            pictures: Pace::default(),
            named_groups: Mutex::default(),
            moved: Default::default(),
            asking_name: Default::default(),
            connection: AtomicU64::new(0),
            connected: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            logging_out: AtomicBool::new(false),
            logged_out: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            qr_expired: AtomicBool::new(false),
        });
        slot.set(&account);

        let workers = [
            tokio::spawn(account.clone().work(event_jobs)),
            tokio::spawn(account.clone().work(history_jobs)),
        ];
        let supervisor = tokio::spawn(account.clone().supervise(bot, build, [events, history], workers));
        Ok(Running { account, supervisor })
    }

    /// Returns after the last event of this account was handled and its session file was closed.
    pub async fn close(self) {
        self.account.stopping.store(true, SeqCst);
        let client = self.account.client();
        let released = client.store_release();
        if client.shutdown().await.device.is_err() {
            log::error!("session state was not saved on stop");
        }
        if self.supervisor.await.is_err() {
            log::error!("account task failed");
        }
        drop(client);
        drop(self.account);
        if tokio::time::timeout(Duration::from_secs(5), released.wait()).await.is_err() {
            log::warn!("session database is still in use after stop");
        }
    }

    pub async fn logout(self) -> Result<()> {
        let account = self.account.clone();
        let client = account.client();
        if client.pn().is_none() || account.logged_out.load(SeqCst) {
            drop(client);
            drop(account);
            self.close().await;
            return Ok(());
        }
        account.logging_out.store(true, SeqCst);
        account.stopping.store(true, SeqCst);
        let outcome = client.logout().await.deregistration;
        drop(client);
        let unlinked = matches!(outcome, DeregistrationOutcome::Confirmed);
        let marked = if unlinked { account.mark_unlinked() } else { Ok(()) };
        let (id, sink) = (account.id.clone(), account.shared.sink.clone());
        drop(account);
        self.close().await;
        let event = if unlinked { Event::LoggedOut } else { Event::Disconnected };
        emit(sink, id, vec![event]).await?;
        marked?;
        if !unlinked {
            bail!("the phone did not confirm the logout; the account is stopped but still linked");
        }
        Ok(())
    }
}

#[derive(Clone, Default)]
struct AccountSlot(Arc<std::sync::OnceLock<Weak<Account>>>);

impl AccountSlot {
    fn set(&self, account: &Arc<Account>) {
        let _ = self.0.set(Arc::downgrade(account));
    }

    fn get(&self) -> Option<Arc<Account>> {
        self.0.get()?.upgrade()
    }
}

async fn build(
    shared: Arc<Shared>,
    store: SqliteStore,
    slot: AccountSlot,
    events: UnboundedSender<Job>,
    history: UnboundedSender<Job>,
) -> Result<Bot> {
    // Shown in the phone's list of linked devices.
    let device = DevicePropsOverride::new()
        .with_os("Windows")
        .with_platform_type(wa::device_props::PlatformType::DESKTOP);
    let builder = Bot::builder()
        .with_backend(store)
        .with_http_client_arc(shared.http.clone())
        .with_device_props(device)
        .with_inbound_durability_hook(Incoming(slot.clone()))
        .with_event_handler(Observer { slot, events, history });
    let builder = match &shared.transport {
        Some(transport) => builder.with_transport_factory_arc(transport.clone()),
        None => builder,
    };
    builder.build().await.context("start session")
}

/// Saves incoming messages; the library acknowledges them only when this succeeds.
struct Incoming(AccountSlot);

#[async_trait::async_trait]
impl InboundDurabilityHook for Incoming {
    async fn on_messages(&self, client: Arc<Client>, batch: &[InboundMessage]) -> HookResult<()> {
        let account = self.0.get().ok_or("account is stopped")?;
        account.receive(&client, batch).await?;
        Ok(())
    }
}

/// Runs inside the library's read loop, so it only sets flags and queues.
struct Observer {
    slot: AccountSlot,
    events: UnboundedSender<Job>,
    history: UnboundedSender<Job>,
}

impl EventHandler for Observer {
    fn handle_event(&self, event: Arc<WaEvent>) {
        let Some(account) = self.slot.get() else { return };
        match &*event {
            WaEvent::Connected(_) => {
                account.connection.fetch_add(1, SeqCst);
                account.connected.store(true, SeqCst);
            }
            WaEvent::Disconnected(_) => {
                account.connected.store(false, SeqCst);
                account.answers().give_up();
            }
            // Here and not in the queue, so that a slow disk does not look like a silent server.
            WaEvent::ServerAck(ack) if ack.class.as_deref().is_none_or(|class| class == "message") => {
                account.answers().received(&ack.id, ack.error.is_none());
            }
            WaEvent::LoggedOut(_) => {
                account.connected.store(false, SeqCst);
                // `Running::logout` reports its own result.
                if account.logging_out.load(SeqCst) {
                    return;
                }
                account.logged_out.store(true, SeqCst);
            }
            WaEvent::PairingQrCodesExhausted(_) => {
                account.qr_expired.store(true, SeqCst);
                return;
            }
            // The rest end the connection and have no event of their own in the app.
            WaEvent::StreamReplaced(_)
            | WaEvent::TemporaryBan(_)
            | WaEvent::ConnectFailure(_)
            | WaEvent::ClientOutdated(_) => {
                account.connected.store(false, SeqCst);
                log::warn!("server ended the session: {:?}", event.kind());
                return;
            }
            // Already saved by `Incoming`.
            WaEvent::Messages(batch) if batch.hook_committed => return,
            _ => {}
        }
        let queue = if matches!(&*event, WaEvent::HistorySync(_)) { &self.history } else { &self.events };
        let _ = queue.send(Job::Event(event));
    }

    fn interest(&self) -> EventInterest {
        EventInterest::of(&[
            EventKind::PairingQrCode,
            EventKind::PairingQrCodesExhausted,
            EventKind::Connected,
            EventKind::Disconnected,
            EventKind::LoggedOut,
            EventKind::StreamReplaced,
            EventKind::TemporaryBan,
            EventKind::ConnectFailure,
            EventKind::ClientOutdated,
            EventKind::Messages,
            EventKind::HistorySync,
            EventKind::Receipt,
            EventKind::ServerAck,
            EventKind::GroupUpdate,
            EventKind::ContactUpdate,
            EventKind::MarkChatAsReadUpdate,
            EventKind::MuteUpdate,
            EventKind::PictureUpdate,
        ])
    }
}

impl Account {
    pub fn client(&self) -> Arc<Client> {
        self.client.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The session is over and only a new start can bring it back.
    pub fn has_ended(&self) -> bool {
        self.ended.load(SeqCst) || self.logged_out.load(SeqCst)
    }

    pub fn is_online(&self) -> bool {
        self.connected.load(SeqCst) && self.client().is_session_ready()
    }

    fn named_groups(&self) -> MutexGuard<'_, HashSet<Jid>> {
        self.named_groups.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn outbox(&self) -> MutexGuard<'_, Outbox> {
        self.outbox.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn answers(&self) -> MutexGuard<'_, Answers> {
        self.answers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn emit(&self, events: Vec<Event>) -> Result<()> {
        self.emit_known(vec![], events).await
    }

    /// Hands over events. The same person never appears under two addresses: a hidden id is replaced
    /// by the phone address when that is known, and ChatMoved goes ahead of the first event with it.
    /// `pairs` are addresses that the source of the events itself named together.
    async fn emit_known(&self, pairs: Vec<Pair>, mut events: Vec<Event>) -> Result<()> {
        let client = self.client();
        let mut moved = self.moved.lock().await;
        let mut moves: Vec<Pair> = pairs.into_iter().filter(|pair| moved.get(&pair.hidden) != Some(&pair.phone)).collect();
        let mut seen: HashMap<String, Option<Pair>> =
            moves.iter().map(|pair| (pair.hidden.clone(), Some(pair.clone()))).collect();
        for address in events.iter_mut().flat_map(map::addresses) {
            if !seen.contains_key(address.as_str()) {
                let pair = match moved.get(address.as_str()) {
                    Some(phone) => Some(Pair { hidden: address.clone(), phone: phone.clone() }),
                    // A failed lookup must not cost the event: the phone sends history only once.
                    None => known_pair(&client, address).await.unwrap_or_default(),
                };
                moves.extend(pair.clone().filter(|pair| moved.get(&pair.hidden) != Some(&pair.phone)));
                seen.insert(address.clone(), pair);
            }
            if let Some(Some(pair)) = seen.get(address.as_str())
                && *address == pair.hidden
            {
                address.clone_from(&pair.phone);
            }
        }
        let mut told = HashSet::new();
        moves.retain(|pair| told.insert(pair.clone()));
        events.splice(0..0, moves.iter().map(Pair::event));
        emit(self.shared.sink.clone(), self.id.clone(), events).await?;
        moved.extend(moves.into_iter().map(|pair| (pair.hidden, pair.phone)));
        Ok(())
    }

    pub async fn settle_addresses(&self, chats: Vec<ChatId>) -> Result<()> {
        let client = self.client();
        for chat in chats {
            if let Some(pair) = known_pair(&client, &chat.0).await?
                && pair.hidden == chat.0
            {
                self.emit_known(vec![pair], vec![]).await?;
            }
        }
        Ok(())
    }

    /// The address that events use for this chat by now.
    async fn current(&self, address: &str) -> Result<String> {
        if let Some(phone) = self.moved.lock().await.get(address) {
            return Ok(phone.clone());
        }
        let pair = known_pair(&self.client(), address).await?;
        Ok(pair.map_or_else(|| address.to_owned(), |pair| pair.phone))
    }

    fn mark_unlinked(&self) -> Result<()> {
        std::fs::write(self.folder.join(UNLINKED_MARK), "").context("mark session as unlinked")
    }

    /// Keeps the session running; the library itself reconnects after network failures.
    async fn supervise<F: Future<Output = Result<Bot>>>(
        self: Arc<Self>,
        mut bot: Bot,
        build: impl Fn() -> F,
        queues: [UnboundedSender<Job>; 2],
        workers: [JoinHandle<()>; 2],
    ) {
        for round in 1.. {
            bot.run().await;
            self.connected.store(false, SeqCst);
            self.answers().give_up();
            let expired = self.qr_expired.swap(false, SeqCst);
            if !expired || round == MAX_QR_ROUNDS || self.stopping.load(SeqCst) {
                break;
            }
            match build().await {
                Ok(next) => bot = next,
                Err(_) => {
                    log::error!("could not restart the session for new QR codes");
                    break;
                }
            }
            *self.client.write().unwrap_or_else(PoisonError::into_inner) = bot.client();
            // `close` sets the flag before it takes the client, so one of the two sees the other.
            if self.stopping.load(SeqCst) {
                let _ = bot.client().shutdown().await;
            }
        }
        drop(build);
        self.ended.store(true, SeqCst);
        for queue in &queues {
            let _ = queue.send(Job::End);
        }
        for worker in workers {
            if worker.await.is_err() {
                log::error!("event worker failed");
            }
        }
        if !self.stopping.load(SeqCst) && !self.logged_out.load(SeqCst) {
            let _ = self.emit(vec![Event::Disconnected]).await;
        }
    }

    /// Handles queued events in order. History has its own queue, so it does not delay the others.
    async fn work(self: Arc<Self>, mut jobs: UnboundedReceiver<Job>) {
        while let Some(Job::Event(event)) = jobs.recv().await {
            if self.on_event(&event).await.is_err() {
                log::error!("event not stored: {:?}", event.kind());
            }
        }
    }

    async fn on_event(self: &Arc<Self>, event: &Arc<WaEvent>) -> Result<()> {
        let client = self.client();
        let mut pairs = Vec::new();
        let mapped = match &**event {
            WaEvent::PairingQrCode(qr) => Event::Qr(qr.code.clone()),
            WaEvent::Connected(_) => {
                Event::Connected { own_jid: own_jid(&client).context("connected without an own number")?.to_string() }
            }
            WaEvent::Disconnected(_) => Event::Disconnected,
            WaEvent::LoggedOut(_) => {
                let marked = self.mark_unlinked();
                self.emit(vec![Event::LoggedOut]).await?;
                return marked;
            }
            WaEvent::Messages(batch) => return self.receive(&client, &batch.messages).await,
            WaEvent::HistorySync(_) => {
                let (account, event) = (self.clone(), event.clone());
                return spawn_blocking(move || match &*event {
                    WaEvent::HistorySync(history) => account.import(&client, history),
                    _ => Ok(()),
                })
                .await?;
            }
            WaEvent::Receipt(receipt) => {
                let source = &receipt.source;
                let own = source.is_from_me || is_own(&client, &source.sender);
                let Some(change) = map::receipt(&receipt.r#type, own, map::is_group(&source.chat)) else {
                    return Ok(());
                };
                // In a direct chat the receipt's author is the chat itself.
                let alt = (!own).then_some(source.sender_alt.as_ref()).flatten();
                pairs.extend(Pair::new(&source.chat, alt));
                let Some(chat) = chat_id(&client, &source.chat, alt).await else { return Ok(()) };
                match change {
                    map::Receipt::ReadByUs => Event::ChatUnread { chat, unread: 0 },
                    map::Receipt::Delivery(delivery) => {
                        let ids = receipt.message_ids.iter().map(|id| id.to_string()).collect();
                        Event::Delivery { chat, ids, delivery }
                    }
                }
            }
            WaEvent::ServerAck(ack) => {
                if ack.class.as_deref().is_some_and(|class| class != "message") {
                    return Ok(());
                }
                let Some((chat, delivery)) = self.outbox().acknowledged(&ack.id, ack.error.as_deref()) else {
                    return Ok(());
                };
                Event::Delivery { chat, ids: vec![ack.id.clone()], delivery }
            }
            WaEvent::GroupUpdate(update) => {
                let GroupNotificationAction::Subject { subject, .. } = &*update.action else { return Ok(()) };
                let Some(name) = map::some_text(Some(subject)) else { return Ok(()) };
                self.named_groups().insert(update.group_jid.to_non_ad());
                Event::ChatName { chat: ChatId(update.group_jid.to_non_ad().to_string()), name }
            }
            WaEvent::ContactUpdate(update) => {
                let action = &update.action;
                let names = [action.full_name.as_deref(), action.first_name.as_deref()];
                let Some(name) = names.into_iter().find_map(map::some_text) else { return Ok(()) };
                let [lid, alt] = [&action.lid_jid, &action.pn_jid].map(|jid| jid.as_deref()?.parse::<Jid>().ok());
                if let Some(pair) = Pair::new(lid.as_ref().unwrap_or(&update.jid), alt.as_ref()) {
                    learn(&client, &pair).await;
                    pairs.push(pair);
                }
                let Some(chat) = chat_id(&client, &update.jid, alt.as_ref()).await else { return Ok(()) };
                Event::ChatName { chat, name }
            }
            // A full sync repeats old states that history already covers.
            WaEvent::MarkChatAsReadUpdate(update) if !update.from_full_sync => {
                let Some(read) = update.action.read else { return Ok(()) };
                let Some(chat) = chat_id(&client, &update.jid, None).await else { return Ok(()) };
                Event::ChatUnread { chat, unread: u32::from(!read) }
            }
            // Here a full sync counts too: it is the current state.
            WaEvent::MuteUpdate(update) => {
                let Some(chat) = chat_id(&client, &update.jid, None).await else { return Ok(()) };
                Event::ChatMuted { chat, until: map::muted_until(&update.action) }
            }
            WaEvent::PictureUpdate(update) => {
                let Some(jid) = chat_jid(&client, &update.jid, None).await else { return Ok(()) };
                Event::AvatarChanged { jid: jid.to_string() }
            }
            _ => return Ok(()),
        };
        self.emit_known(pairs, vec![mapped]).await
    }

    async fn receive(self: &Arc<Self>, client: &Arc<Client>, batch: &[InboundMessage]) -> Result<()> {
        let own = own_jid(client).context("received without an own number")?;
        let mut events = Vec::with_capacity(batch.len());
        let mut groups = HashSet::new();
        let mut pairs = Vec::new();
        for inbound in batch {
            let source = &inbound.info.source;
            // A broadcast list message belongs to the direct chat with its sender.
            let listed = source.chat.server == whatsapp_rust::Server::Broadcast
                && source.chat.user != "status"
                && !source.is_from_me;
            let (chat, chat_alt) = if listed {
                (&source.sender, &source.sender_alt)
            } else if source.is_from_me {
                (&source.chat, &source.recipient_alt)
            } else {
                (&source.chat, &source.sender_alt)
            };
            if !map::is_chat(chat) {
                continue;
            }
            pairs.extend(Pair::new(chat, chat_alt.as_ref()));
            let chat = canonical(client, chat, chat_alt.as_ref()).await;
            let sender = if source.is_from_me {
                own.clone()
            } else {
                pairs.extend(Pair::new(&source.sender, source.sender_alt.as_ref()));
                canonical(client, &source.sender, source.sender_alt.as_ref()).await
            };
            let group = map::is_group(&chat);
            let named = match map::named(&inbound.message, group) {
                Some(jid) => Some(canonical(client, &jid, None).await),
                None => None,
            };
            let frame = map::Frame { chat: &chat, sender: &sender, own: &own, named };
            let (info, name) = (&inbound.info, map::some_text(Some(&inbound.info.push_name)));
            let admin = info.edit == EditAttribute::AdminRevoke;
            if let Some(change) = map::change(&inbound.message, &frame, name, info.timestamp.as_secs(), admin) {
                events.push(change);
            } else if let Some(message) = map::live(inbound, &frame) {
                events.push(Event::Message(message));
                if group {
                    groups.insert(chat);
                }
            }
        }
        if events.is_empty() {
            return Ok(());
        }
        self.emit_known(pairs, events).await?;
        for group in groups {
            // Not awaited: a request to the server must not hold up receiving.
            tokio::spawn(self.clone().name_group(client.clone(), group));
        }
        Ok(())
    }

    /// Asks once per run for the name of a group that history did not name.
    async fn name_group(self: Arc<Self>, client: Arc<Client>, group: Jid) {
        let _turn = self.asking_name.lock().await;
        if self.named_groups().contains(&group) || self.stopping.load(SeqCst) || !client.is_session_ready() {
            return;
        }
        let Ok(details) = client.groups().fetch_metadata(&group).await else { return };
        let chat = ChatId(group.to_string());
        self.named_groups().insert(group);
        if let Some(name) = map::some_text(details.subject.as_deref())
            && !self.stopping.load(SeqCst)
            && self.emit(vec![Event::ChatName { chat, name }]).await.is_err()
        {
            log::error!("group name not stored");
        }
    }

    /// Reads one conversation at a time, so a large history never sits in memory as a whole.
    /// Runs on a blocking thread.
    fn import(&self, client: &Arc<Client>, history: &LazyHistorySync) -> Result<()> {
        use wa::history_sync::HistorySyncType;
        let runtime = Handle::current();
        let own = own_jid(client).context("history without an own number")?;
        // Later chunks repeat the counts, which may be out of date by then.
        let first = history.sync_type() == HistorySyncType::INITIAL_BOOTSTRAP as i32;
        let mut senders = HashMap::new();
        let mut contacts = None;
        let mut failed = 0;
        let mut stream = history.stream();
        while let Some(conversation) = stream.next_conversation()? {
            let Ok(raw) = conversation.id.parse::<Jid>() else { continue };
            let pn = conversation.pn_jid.as_deref().and_then(|jid| jid.parse().ok());
            let mut pair = Pair::new(&raw, pn.as_ref());
            let Some(mut chat) = runtime.block_on(chat_jid(client, &raw, pn.as_ref())) else { continue };
            if chat.server.is_lid_family() {
                let contacts = contacts.get_or_insert_with(|| contact_numbers(history));
                let number = other_number(&conversation).or_else(|| contacts.get(&chat.user.to_string()).cloned());
                pair = Pair::new(&chat, number.as_ref());
                if let (Some(pair), Some(number)) = (&pair, number) {
                    // Learned, so that later messages of this chat get the same address.
                    runtime.block_on(learn(client, pair));
                    chat = Jid::pn(number.user);
                }
            }
            let mapped = map::history(&conversation, &chat, &own, |sender| {
                senders
                    .entry(sender.clone())
                    .or_insert_with(|| runtime.block_on(canonical(client, sender, None)))
                    .clone()
            });
            drop(conversation);
            let id = ChatId(chat.to_string());
            let mut events = Vec::new();
            if let Some(name) = mapped.name {
                if map::is_group(&chat) {
                    self.named_groups().insert(chat);
                }
                events.push(Event::ChatName { chat: id.clone(), name });
            }
            let mut messages = mapped.messages.into_iter().peekable();
            while messages.peek().is_some() {
                events.push(Event::History(messages.by_ref().take(HISTORY_CHUNK).collect()));
            }
            events.extend(mapped.changes);
            if first {
                if let Some(until) = mapped.muted {
                    events.push(Event::ChatMuted { chat: id.clone(), until });
                }
                events.push(Event::ChatUnread { chat: id, unread: mapped.unread });
            }
            for event in events {
                // Go on after an error: the phone sends history only once.
                let stored = runtime.block_on(self.emit_known(pair.clone().into_iter().collect(), vec![event]));
                failed += usize::from(stored.is_err());
            }
        }
        for contact in stream.remainder()?.inline_contacts {
            let names = [contact.full_name.as_deref(), contact.first_name.as_deref()];
            let Some(name) = names.into_iter().find_map(map::some_text) else { continue };
            let parse = |jid: &Option<String>| jid.as_deref().and_then(|jid| jid.parse::<Jid>().ok());
            let (number, lid) = (parse(&contact.pn_jid), parse(&contact.lid_jid));
            let pair = lid.as_ref().and_then(|lid| Pair::new(lid, number.as_ref()));
            if let Some(pair) = &pair {
                runtime.block_on(learn(client, pair));
            }
            let Some(jid) = number.or(lid) else { continue };
            let Some(chat) = runtime.block_on(chat_id(client, &jid, None)) else { continue };
            let named = self.emit_known(pair.into_iter().collect(), vec![Event::ChatName { chat, name }]);
            failed += usize::from(runtime.block_on(named).is_err());
        }
        if failed > 0 {
            bail!("{failed} parts of the history were not stored");
        }
        Ok(())
    }

    pub async fn send_text(&self, chat: &ChatId, text: &str, reply_to: Option<&Message>) -> Result<String> {
        if text.trim().is_empty() {
            bail!("empty message");
        }
        parse_chat(chat)?;
        if let Some(message) = reply_to {
            // The app may hold one of them from before the chat moved.
            let same = self.current(&message.chat.0).await? == self.current(&chat.0).await?;
            ensure!(same, "the quoted message is from another chat");
        }
        let client = self.client();
        let own = own_jid(&client).context("account is not linked yet")?;
        let message = Message {
            id: client.generate_message_id().to_string(),
            chat: chat.clone(),
            sender: own.to_string(),
            sender_name: None,
            from_me: true,
            timestamp: now()?,
            body: text.to_owned(),
            delivery: Delivery::Pending,
            quote: reply_to.and_then(map::quote_of),
            ..Default::default()
        };
        self.emit(vec![Event::Message(message.clone())]).await?;
        self.deliver(&message).await?;
        Ok(message.id)
    }

    /// Sends a stored message. Without a connection it stays Pending for the next `resend`.
    /// Sent is reported when the server confirms, not when the bytes leave.
    pub async fn deliver(&self, message: &Message) -> Result<()> {
        let _turn = self.sending.lock().await;
        if !self.is_online() {
            return Ok(());
        }
        let connection = self.connection.load(SeqCst);
        if !self.outbox().begin(&message.id, &message.chat, connection) {
            return Ok(());
        }
        let client = self.client();
        let result = match (parse_chat(&message.chat), MessageId::new(message.id.as_str())) {
            (Ok(chat), Ok(id)) => {
                let content = text_content(&client, &chat, &message.body, message.quote.as_ref()).await;
                let request = SendRequest::new(&chat, content)
                    .with_options(SendOptions::default().with_message_id(id));
                client.send(request).await.map(drop)
            }
            _ => Err(SendError::InvalidRequest("bad chat or message id".into())),
        };
        let Err(error) = result else { return Ok(()) };
        self.outbox().forget(&message.id);
        let interrupted = error.is_transport_unavailable()
            || error.is_timeout()
            || matches!(error, SendError::NotLoggedIn)
            || !self.is_online()
            || self.connection.load(SeqCst) != connection;
        if interrupted {
            return Ok(());
        }
        log::warn!("a message was refused before sending");
        let (chat, ids) = (message.chat.clone(), vec![message.id.clone()]);
        self.emit(vec![Event::Delivery { chat, ids, delivery: Delivery::Failed }]).await
    }

    pub async fn mark_read(&self, chat: &ChatId, messages: Vec<Message>) -> Result<()> {
        let mut by_sender: HashMap<String, Vec<String>> = HashMap::new();
        for message in messages.into_iter().filter(|message| !message.from_me && message.chat == *chat) {
            by_sender.entry(message.sender).or_default().push(message.id);
        }
        if by_sender.is_empty() {
            return Ok(());
        }
        if !self.is_online() {
            bail!("offline: read receipts were not sent");
        }
        let client = self.client();
        let jid = parse_chat(chat)?;
        let group = map::is_group(&jid);
        let by_lid = uses_lid(&client, &jid).await?;
        let target = if group { jid } else { address(&client, jid, by_lid).await };
        for (sender, ids) in by_sender {
            let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
            let sender = if group { Some(address(&client, parse_person(&sender)?, by_lid).await) } else { None };
            client.mark_as_read(&target, sender.as_ref(), &ids).await?;
        }
        Ok(())
    }

    pub async fn react(&self, message: &Message, emoji: Option<&str>) -> Result<()> {
        let emoji = emoji.filter(|emoji| !emoji.is_empty());
        ensure!(!message.deleted, "the message was deleted");
        ensure_sent(message)?;
        let (chat, id) = (parse_chat(&message.chat)?, message_id(message)?);
        let client = self.client();
        let made = self.confirmed(async {
            // The library adds our own address in a group; the author of another message is ours to name.
            let author = if map::is_group(&chat) && !message.from_me {
                let author = parse_person(&message.sender)?;
                Some(address(&client, author, uses_lid(&client, &chat).await?).await)
            } else {
                None
            };
            let target = MessageRef::new(&chat, id, author.as_ref(), message.from_me)?;
            Ok(client.send_reaction(&target, emoji.unwrap_or_default()).await?)
        })
        .await?;
        let own = own_jid(&client).context("account is not linked")?;
        self.emit(vec![Event::Reaction {
            target: message.key(),
            sender: own.to_string(),
            sender_name: None,
            from_me: true,
            emoji: emoji.map(str::to_owned),
            timestamp: made,
        }])
        .await
    }

    pub async fn edit(&self, message: &Message, text: &str) -> Result<()> {
        ensure!(!text.trim().is_empty(), "empty message");
        ensure!(message.kind == Kind::Text, "only text can be edited");
        ensure_changeable(message, EDIT_WINDOW)?;
        let (chat, id) = (parse_chat(&message.chat)?, message_id(message)?);
        let client = self.client();
        let timestamp = self
            .confirmed(async {
                let content = text_content(&client, &chat, text, message.quote.as_ref()).await;
                let request = EditRequest::new(MessageRef::new(&chat, id, None, true)?, content);
                Ok(client.edit_message(request).await?)
            })
            .await?;
        self.emit(vec![Event::Edited { target: message.key(), body: text.to_owned(), timestamp }]).await
    }

    pub async fn delete(&self, message: &Message) -> Result<()> {
        ensure_changeable(message, DELETE_WINDOW)?;
        let (chat, id) = (parse_chat(&message.chat)?, message_id(message)?);
        let client = self.client();
        self.confirmed(async { Ok(client.revoke_message(&MessageRef::new(&chat, id, None, true)?).await?) }).await?;
        self.emit(vec![Event::Deleted { target: message.key() }]).await
    }

    /// Sends and waits until the server accepted it. Gives the time of the change, in milliseconds.
    async fn confirmed(&self, send: impl Future<Output = Result<SendResult>>) -> Result<i64> {
        let (made, answer) = {
            let _turn = self.sending.lock().await;
            ensure!(self.is_online(), "offline: nothing was sent");
            // The id is known only after sending, and the answer may be faster.
            self.answers().listen();
            let sent = send.await;
            let mut answers = self.answers();
            match sent {
                Ok(sent) => (map::changed_at(&sent.message), answers.expect(sent.message_id.as_str())),
                Err(_) => {
                    answers.early = None;
                    // The library's error text may hold a number.
                    bail!("it could not be sent");
                }
            }
        };
        match timeout(ANSWER_TIME, answer).await {
            Ok(Ok(true)) => made.map_or_else(|| Ok(now()? * 1000), Ok),
            Ok(Ok(false)) => bail!("the server refused it"),
            _ => bail!("the server did not confirm it; it may still have worked"),
        }
    }

    pub async fn avatar(&self, jid: &str, known: Option<&str>) -> Result<Avatar> {
        let jid = parse_chat(&ChatId(jid.to_owned()))?;
        self.pictures
            .run(async {
                ensure!(self.is_online(), "offline: no picture was asked for");
                let target =
                    if map::is_group(&jid) { ProfilePictureTarget::Group(&jid) } else { ProfilePictureTarget::Contact(&jid) };
                let request = ProfilePictureRequest::new(target, ProfilePictureType::Preview)
                    .existing_id(known)
                    .timeout(Some(PICTURE_TIME));
                match self.client().pictures().lookup(request).await {
                    Ok(found) => picture(&*self.shared.http, found, known).await,
                    Err(error) if error.server_rejection().is_some_and(|rejection| rejection.code == 429) => {
                        Err(TooMany.into())
                    }
                    Err(_) => bail!("the picture could not be asked for"),
                }
            })
            .await
    }
}

/// The server asked to slow down.
#[derive(Debug)]
struct TooMany;

impl std::fmt::Display for TooMany {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("too many picture requests")
    }
}

impl std::error::Error for TooMany {}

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
        let refused = result.as_ref().is_err_and(|error| error.is::<TooMany>());
        *next = Some(Instant::now() + if refused { PICTURE_PAUSE } else { PICTURE_GAP });
        result
    }
}

async fn picture(http: &dyn HttpClient, found: ProfilePictureLookup, known: Option<&str>) -> Result<Avatar> {
    let picture = match found {
        ProfilePictureLookup::Found(picture) if Some(picture.id.as_str()) == known => return Ok(Avatar::Unchanged),
        ProfilePictureLookup::Found(picture) => picture,
        ProfilePictureLookup::Unchanged if known.is_some() => return Ok(Avatar::Unchanged),
        ProfilePictureLookup::NotFound | ProfilePictureLookup::NotAuthorized => return Ok(Avatar::None),
        _ => bail!("unexpected answer about a picture"),
    };
    let answer = timeout(PICTURE_TIME, http.execute(HttpRequest::get(picture.url)))
        .await
        .map_err(|_| anyhow!("the picture took too long"))?
        // The error text may hold the address.
        .map_err(|_| anyhow!("the picture could not be downloaded"))?;
    ensure!(answer.status_code == 200, "the picture could not be downloaded: {}", answer.status_code);
    let jpeg = answer.body;
    ensure!(jpeg.starts_with(&[0xff, 0xd8]) && jpeg.len() <= PICTURE_SIZE, "the picture is not a small JPEG");
    Ok(Avatar::New { tag: picture.id, jpeg })
}

fn now() -> Result<i64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs().try_into()?)
}

fn message_id(message: &Message) -> Result<MessageId> {
    MessageId::new(message.id.as_str()).map_err(|_| anyhow!("not a message id"))
}

fn ensure_sent(message: &Message) -> Result<()> {
    ensure!(!message.from_me || message.delivery >= Delivery::Sent, "the message was not sent yet");
    Ok(())
}

fn ensure_changeable(message: &Message, window: i64) -> Result<()> {
    ensure!(message.from_me, "only own messages can be changed");
    ensure!(!message.deleted, "the message was deleted");
    ensure_sent(message)?;
    ensure!(now()? - message.timestamp <= window, "the message is too old");
    Ok(())
}

async fn text_content(client: &Client, chat: &Jid, text: &str, quote: Option<&Quote>) -> wa::Message {
    let author = quote.and_then(|quote| Some((quote, parse_person(&quote.sender).ok()?)));
    let Some((quote, author)) = author else { return wa::Message::text(text) };
    // When this lookup fails, the send that follows fails on the same one.
    let author = address(client, author, uses_lid(client, chat).await.unwrap_or(false)).await;
    let quoted = wa::Message::text(quote.body.as_str());
    wa::Message::text_with_context(text, build_quote_context(quote.id.as_str(), author.to_string(), &quoted))
}

/// The history itself names contacts by both addresses, but only after its chats.
fn contact_numbers(history: &LazyHistorySync) -> HashMap<String, Jid> {
    let mut stream = history.stream();
    while let Ok(Some(_)) = stream.next_conversation_bytes() {}
    let contacts = stream.remainder().map(|rest| rest.inline_contacts).unwrap_or_default();
    let pair = |contact: wa::InlineContact| {
        let lid = contact.lid_jid?.parse::<Jid>().ok().filter(|jid| jid.server.is_lid_family())?;
        let number = contact.pn_jid?.parse::<Jid>().ok().filter(|jid| jid.server.is_pn_family())?;
        Some((lid.user.to_string(), number))
    };
    contacts.into_iter().filter_map(pair).collect()
}

/// A chat that moved to a hidden id may still name its old address.
fn other_number(conversation: &wa::Conversation) -> Option<Jid> {
    [&conversation.old_jid, &conversation.new_jid]
        .into_iter()
        .filter_map(|jid| jid.as_deref()?.parse::<Jid>().ok())
        .find(|jid| jid.server.is_pn_family())
}

async fn emit(sink: Arc<dyn EventSink>, id: AccountId, events: Vec<Event>) -> Result<()> {
    spawn_blocking(move || events.into_iter().try_for_each(|event| sink.handle(&id, event)))
        .await
        .map_err(|_| anyhow!("event sink panicked"))?
}

fn parse_chat(chat: &ChatId) -> Result<Jid> {
    // The library's error text would repeat the number.
    let jid: Jid = chat.0.parse().map_err(|_| anyhow!("not a chat address"))?;
    if !map::is_chat(&jid) {
        bail!("not a chat address");
    }
    Ok(jid)
}

fn own_jid(client: &Client) -> Option<Jid> {
    client.pn().map(|jid| jid.to_non_ad())
}

fn is_own(client: &Client, jid: &Jid) -> bool {
    [client.pn(), client.lid()].into_iter().flatten().any(|own| own.user == jid.user && own.server == jid.server)
}

/// One address per person: WhatsApp uses a phone number and a hidden id (LID) for the same chat.
/// Gives the phone number when it is known.
async fn canonical(client: &Client, jid: &Jid, alt: Option<&Jid>) -> Jid {
    if jid.server.is_pn_family() {
        return Jid::pn(jid.user.clone());
    }
    if jid.server.is_lid_family() {
        if let Some(alt) = alt.filter(|alt| alt.server.is_pn_family()) {
            return Jid::pn(alt.user.clone());
        }
        if is_own(client, jid)
            && let Some(own) = own_jid(client)
        {
            return own;
        }
        if let Ok(Some(entry)) = client.get_lid_pn_entry(jid).await {
            return Jid::pn(&*entry.phone_number);
        }
    }
    jid.to_non_ad()
}

async fn chat_jid(client: &Client, jid: &Jid, alt: Option<&Jid>) -> Option<Jid> {
    if map::is_chat(jid) { Some(canonical(client, jid, alt).await) } else { None }
}

async fn chat_id(client: &Client, jid: &Jid, alt: Option<&Jid>) -> Option<ChatId> {
    Some(ChatId(chat_jid(client, jid, alt).await?.to_string()))
}

/// The two addresses of one person, in the form that events use.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Pair {
    hidden: String,
    phone: String,
}

impl Pair {
    /// None unless one is a hidden id and the other a phone address.
    fn new(jid: &Jid, alt: Option<&Jid>) -> Option<Pair> {
        let alt = alt?;
        let (hidden, phone) = if jid.server.is_lid_family() { (jid, alt) } else { (alt, jid) };
        (hidden.server.is_lid_family() && phone.server.is_pn_family())
            .then(|| Pair { hidden: hidden.to_non_ad().to_string(), phone: Jid::pn(phone.user.clone()).to_string() })
    }

    fn event(&self) -> Event {
        Event::ChatMoved { from: ChatId(self.hidden.clone()), to: ChatId(self.phone.clone()) }
    }
}

/// The other address of a person, from local mappings only.
async fn known_pair(client: &Client, address: &str) -> Result<Option<Pair>> {
    let Ok(jid) = address.parse::<Jid>() else { return Ok(None) };
    let entry = client.get_lid_pn_entry(&jid).await.map_err(|_| anyhow!("address lookup failed"))?;
    Ok(entry.and_then(|entry| {
        // The address asked for stays as it is: the library may know a newer one for the other half.
        if jid.server.is_lid_family() {
            Pair::new(&jid, Some(&Jid::pn(&*entry.phone_number)))
        } else {
            Pair::new(&jid, Some(&Jid::lid(&*entry.lid)))
        }
    }))
}

/// Teaches the library a pair that it does not take from this source itself.
async fn learn(client: &Client, pair: &Pair) {
    let users = [&pair.hidden, &pair.phone].map(|address| address.split('@').next().unwrap_or_default());
    if known_pair(client, &pair.hidden).await.is_ok_and(|known| known.is_none())
        && client.add_lid_pn_mapping(users[0], users[1], LearningSource::Other).await.is_err()
    {
        log::warn!("an address was not saved");
    }
}

fn parse_person(jid: &str) -> Result<Jid> {
    // The library's error text would repeat the number.
    let jid: Jid = jid.parse().map_err(|_| anyhow!("not an address"))?;
    ensure!(map::is_chat(&jid) && !map::is_group(&jid), "not a person's address");
    Ok(jid)
}

/// Whether people in this chat are addressed by hidden id. The app stores phone numbers.
async fn uses_lid(client: &Client, chat: &Jid) -> Result<bool> {
    if map::is_group(chat) {
        let routing = client.groups().routing_info(chat).await.map_err(|_| anyhow!("group details are missing"))?;
        return Ok(routing.addressing_mode == AddressingMode::Lid);
    }
    Ok(client.is_lid_migrated().await)
}

async fn address(client: &Client, jid: Jid, by_lid: bool) -> Jid {
    if by_lid && jid.server.is_pn_family() {
        if is_own(client, &jid)
            && let Some(own) = client.lid()
        {
            return own.to_non_ad();
        }
        if let Ok(Some(entry)) = client.get_lid_pn_entry(&jid).await {
            return Jid::lid(&*entry.lid);
        }
    }
    jid
}

/// Matches the server's answers, true for accepted, to the reactions, edits and deletions that wait for them.
#[derive(Default)]
struct Answers {
    /// Answers that came while something is being sent whose id is not known yet.
    early: Option<HashMap<String, bool>>,
    waiting: HashMap<String, oneshot::Sender<bool>>,
}

impl Answers {
    fn listen(&mut self) {
        self.early = Some(HashMap::new());
        self.waiting.retain(|_, waiting| !waiting.is_closed());
    }

    /// Ends `listen`.
    fn expect(&mut self, id: &str) -> oneshot::Receiver<bool> {
        let (sender, receiver) = oneshot::channel();
        match self.early.take().and_then(|mut early| early.remove(id)) {
            Some(answer) => drop(sender.send(answer)),
            None => drop(self.waiting.insert(id.to_owned(), sender)),
        }
        receiver
    }

    fn received(&mut self, id: &str, answer: bool) {
        if let Some(waiting) = self.waiting.remove(id) {
            let _ = waiting.send(answer);
        } else if let Some(early) = &mut self.early {
            early.insert(id.to_owned(), answer);
        }
    }

    /// The connection is gone, and with it the answers.
    fn give_up(&mut self) {
        self.waiting.clear();
    }
}

/// Messages written to the socket that the server has not confirmed yet.
#[derive(Default)]
struct Outbox {
    waiting: HashMap<String, (ChatId, u64)>,
    /// Recently finished ids: a pending list read just before the confirmation may still name them.
    done: VecDeque<String>,
}

impl Outbox {
    /// False when the message is confirmed, or already on its way on this connection.
    fn begin(&mut self, id: &str, chat: &ChatId, connection: u64) -> bool {
        if self.done.iter().any(|done| done == id) || self.waiting.get(id).is_some_and(|(_, on)| *on == connection) {
            return false;
        }
        self.waiting.insert(id.to_owned(), (chat.clone(), connection));
        true
    }

    fn forget(&mut self, id: &str) {
        self.waiting.remove(id);
    }

    /// The new state to report, or None when the message is not ours to report or stays pending.
    fn acknowledged(&mut self, id: &str, error: Option<&str>) -> Option<(ChatId, Delivery)> {
        let (chat, _) = self.waiting.remove(id)?;
        match error {
            None => {
                if self.done.len() == REMEMBERED_ACKS {
                    self.done.pop_front();
                }
                self.done.push_back(id.to_owned());
                Some((chat, Delivery::Sent))
            }
            // The server is busy: try again on the next connection.
            Some(code) if code == "429" || (code.len() == 3 && code.starts_with('5')) => None,
            Some(_) => Some((chat, Delivery::Failed)),
        }
    }
}

#[cfg(test)]
#[path = "account_tests.rs"]
mod tests;
