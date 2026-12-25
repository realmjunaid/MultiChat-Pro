use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::AtomicU32;
use std::time::Instant;

use whatsapp_rust::http::{HttpError, HttpRequest, HttpResponse};
use whatsapp_rust::time::Timestamp;
use whatsapp_rust::transport::{Transport, TransportError, TransportEvent};
use whatsapp_rust::types::message::{MessageInfo, MessageSource};
use whatsapp_rust::wacore::types::lid_pn::LearningSource;
use whatsapp_rust::wacore::store::commands::DeviceCommand;
use whatsapp_rust::waproto::protobuf::MessageField;

use app_core::MessageKey;
use whatsapp_rust::types::events::ContactUpdate;

use super::*;
use crate::Engine;

const OWN: &str = "8801000000001@s.whatsapp.net";
const PEER: &str = "8801000000002@s.whatsapp.net";

/// Refuses every connection, so nothing in these tests can reach the network.
struct NoNetwork;

#[async_trait::async_trait]
impl TransportFactory for NoNetwork {
    async fn create_transport(
        &self,
    ) -> Result<(Arc<dyn Transport>, whatsapp_rust::async_channel::Receiver<TransportEvent>), TransportError> {
        Err(std::io::Error::other("no network in tests").into())
    }
}

#[async_trait::async_trait]
impl HttpClient for NoNetwork {
    async fn execute(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
        Err(HttpError::adapter(std::io::Error::other("no network in tests")))
    }
}

#[derive(Default)]
struct Recorder {
    events: Mutex<Vec<(AccountId, Event)>>,
    broken: AtomicBool,
}

impl Recorder {
    /// Without ChatMoved, which has tests of its own.
    fn take(&self) -> Vec<Event> {
        self.take_all().into_iter().filter(|event| !matches!(event, Event::ChatMoved { .. })).collect()
    }

    fn take_all(&self) -> Vec<Event> {
        std::mem::take(&mut *self.events.lock().unwrap()).into_iter().map(|(_, event)| event).collect()
    }
}

impl EventSink for Recorder {
    fn handle(&self, account: &AccountId, event: Event) -> Result<()> {
        if self.broken.load(SeqCst) {
            bail!("disk full");
        }
        self.events.lock().unwrap().push((account.clone(), event));
        Ok(())
    }
}

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!("app-engine-test-{}-{}", std::process::id(), NEXT.fetch_add(1, SeqCst));
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn shared(root: &Path, sink: &Arc<Recorder>) -> Shared {
    Shared {
        root: root.to_owned(),
        sink: sink.clone(),
        http: Arc::new(NoNetwork),
        transport: Some(Arc::new(NoNetwork)),
    }
}

fn a1() -> AccountId {
    AccountId("a1".into())
}

async fn link(client: &Client) {
    client.persistence_manager().process_command(DeviceCommand::SetId(Some(OWN.parse().unwrap()))).await;
}

async fn open(folder: &Folder, sink: &Arc<Recorder>) -> Running {
    let running = Running::open(Arc::new(shared(&folder.0, sink)), a1()).await.unwrap();
    link(&running.account.client()).await;
    running
}

fn incoming(source: MessageSource, text: &str) -> InboundMessage {
    incoming_content(source, wa::Message::text(text), EditAttribute::Empty)
}

fn incoming_content(source: MessageSource, content: wa::Message, edit: EditAttribute) -> InboundMessage {
    let info = MessageInfo {
        edit,
        id: "IN1".into(),
        source,
        timestamp: Timestamp::from_secs(1_700_000_000).unwrap(),
        ..Default::default()
    };
    InboundMessage::builder().message(Arc::new(content)).info(Arc::new(info)).build()
}

fn from_peer(text: &str) -> InboundMessage {
    incoming(MessageSource { chat: jid(PEER), sender: jid(PEER), ..Default::default() }, text)
}

fn jid(text: &str) -> Jid {
    text.parse().unwrap()
}

fn hook(running: &Running) -> Incoming {
    let slot = AccountSlot::default();
    slot.set(&running.account);
    Incoming(slot)
}

fn only_message(events: Vec<Event>) -> Message {
    match <[Event; 1]>::try_from(events) {
        Ok([Event::Message(message)]) => message,
        other => panic!("expected one message, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn incoming_message_is_acknowledged_only_when_stored() {
    let (folder, sink) = (Folder::new(), Arc::new(Recorder::default()));
    let running = open(&folder, &sink).await;
    let client = running.account.client();
    let hook = hook(&running);

    sink.broken.store(true, SeqCst);
    assert!(hook.on_messages(client.clone(), &[from_peer("hi")]).await.is_err());

    sink.broken.store(false, SeqCst);
    assert!(hook.on_messages(client.clone(), &[from_peer("hi")]).await.is_ok());
    assert_eq!(only_message(sink.take()).body, "hi");
    drop(client);
    running.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_account_acknowledges_nothing() {
    let (folder, sink) = (Folder::new(), Arc::new(Recorder::default()));
    let running = open(&folder, &sink).await;
    let (client, hook) = (running.account.client(), hook(&running));
    running.close().await;
    assert!(hook.on_messages(client, &[from_peer("hi")]).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn hidden_ids_become_phone_numbers() {
    let (folder, sink) = (Folder::new(), Arc::new(Recorder::default()));
    let running = open(&folder, &sink).await;
    let (client, hook) = (running.account.client(), hook(&running));

    let source = MessageSource {
        chat: jid("77@lid"),
        sender: jid("77:3@lid"),
        sender_alt: Some(jid(PEER)),
        ..Default::default()
    };
    hook.on_messages(client.clone(), &[incoming(source, "in")]).await.unwrap();
    let message = only_message(sink.take());
    assert_eq!((message.chat.0.as_str(), message.sender.as_str()), (PEER, PEER));

    // Written on the user's phone.
    let source = MessageSource {
        chat: jid("77@lid"),
        sender: jid("11:0@lid"),
        is_from_me: true,
        recipient_alt: Some(jid(PEER)),
        ..Default::default()
    };
    hook.on_messages(client.clone(), &[incoming(source, "out")]).await.unwrap();
    let message = only_message(sink.take());
    assert!(message.from_me);
    assert_eq!((message.chat.0.as_str(), message.sender.as_str()), (PEER, OWN));
    drop(client);
    running.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sending_offline_leaves_the_message_pending() {
    let (folder, sink) = (Folder::new(), Arc::new(Recorder::default()));
    let engine = Engine::with_shared(Handle::current(), shared(&folder.0, &sink));
    engine.start(&a1()).await.unwrap();
    let chat = ChatId(PEER.into());
    assert!(engine.send_text(&a1(), &chat, "early", None).await.is_err(), "not linked yet");
    let slot = engine.slot(&a1());
    link(&slot.lock().await.as_ref().unwrap().account.client()).await;

    let id = engine.send_text(&a1(), &chat, "আছি", None).await.unwrap();
    let message = only_message(sink.take());
    assert_eq!((message.id.as_str(), message.sender.as_str()), (id.as_str(), OWN));
    assert_eq!((message.body.as_str(), message.delivery), ("আছি", Delivery::Pending));

    engine.resend(&a1(), vec![message]).await.unwrap();
    assert_eq!(sink.take(), [], "still offline: neither Sent nor Failed");
    assert!(engine.send_text(&a1(), &chat, " \n", None).await.is_err());
    assert!(engine.logout(&a1()).await.is_err(), "offline logout must not drop the session");
    engine.stop(&a1()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_cannot_be_stored_is_not_sent() {
    let (folder, sink) = (Folder::new(), Arc::new(Recorder::default()));
    let running = open(&folder, &sink).await;
    sink.broken.store(true, SeqCst);
    assert!(running.account.send_text(&ChatId(PEER.into()), "hi", None).await.is_err());
    running.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn start_and_stop_repeat_and_accounts_are_separate() {
    let (folder, sink) = (Folder::new(), Arc::new(Recorder::default()));
    let engine = Engine::with_shared(Handle::current(), shared(&folder.0, &sink));
    let other = AccountId("b2".into());
    let id = a1();
    let (first, second, third) = tokio::join!(engine.start(&id), engine.start(&id), engine.start(&other));
    first.unwrap();
    second.unwrap();
    third.unwrap();

    engine.stop(&a1()).await;
    engine.stop(&a1()).await;
    assert!(engine.mark_read(&a1(), &ChatId(PEER.into()), vec![]).await.is_err(), "stopped");
    assert!(engine.mark_read(&other, &ChatId(PEER.into()), vec![]).await.is_ok(), "still running");
    // Fails on Windows when the session file is still open.
    std::fs::remove_dir_all(folder.0.join("accounts").join("a1")).unwrap();
    engine.start(&a1()).await.unwrap();
    engine.stop(&a1()).await;
    engine.stop(&other).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unsafe_account_ids_are_refused() {
    let (folder, sink) = (Folder::new(), Arc::new(Recorder::default()));
    let engine = Engine::with_shared(Handle::current(), shared(&folder.0, &sink));
    for id in ["", "..", "a/b", "a\\b", "C:"] {
        assert!(engine.start(&AccountId(id.into())).await.is_err(), "{id}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn logged_out_account_starts_with_a_new_session() {
    let (folder, sink) = (Folder::new(), Arc::new(Recorder::default()));
    let engine = Engine::with_shared(Handle::current(), shared(&folder.0, &sink));
    engine.start(&a1()).await.unwrap();
    let slot = engine.slot(&a1());
    let account = slot.lock().await.as_ref().unwrap().account.clone();
    let client = account.client();
    link(&client).await;
    // What the library does when the phone unlinks this device.
    let event = whatsapp_rust::types::events::LoggedOut::builder()
        .on_connect(false)
        .reason(whatsapp_rust::types::events::ConnectFailureReason::LoggedOut)
        .build();
    client.core_event(WaEvent::LoggedOut(Box::new(event)), &account);
    wait_for(&sink, |events| events.contains(&Event::LoggedOut)).await;
    drop(client);
    drop(account);

    engine.start(&a1()).await.unwrap();
    let fresh = slot.lock().await.as_ref().unwrap().account.client();
    assert_eq!(fresh.pn(), None);
    drop(fresh);
    engine.stop(&a1()).await;
}

/// Delivers an event the way the library's bus does.
trait CoreEvent {
    fn core_event(&self, event: WaEvent, account: &Arc<Account>);
}

impl CoreEvent for Client {
    fn core_event(&self, event: WaEvent, account: &Arc<Account>) {
        let slot = AccountSlot::default();
        slot.set(account);
        let (events, jobs) = unbounded_channel();
        let (history, history_jobs) = unbounded_channel();
        let observer = Observer { slot, events, history };
        assert!(observer.interest().wants(event.kind()));
        observer.handle_event(Arc::new(event));
        tokio::spawn(account.clone().work(jobs));
        tokio::spawn(account.clone().work(history_jobs));
    }
}

async fn wait_for(sink: &Recorder, found: impl Fn(&[Event]) -> bool) -> Vec<Event> {
    let start = Instant::now();
    loop {
        let events: Vec<Event> = sink.events.lock().unwrap().iter().map(|(_, event)| event.clone()).collect();
        if found(&events) {
            return events;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "events so far: {events:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn history_is_emitted_per_conversation_in_chunks() {
    let (folder, sink) = (Folder::new(), Arc::new(Recorder::default()));
    let running = open(&folder, &sink).await;
    let account = running.account.clone();
    let client = account.client();

    let messages = (0..HISTORY_CHUNK + 1).map(|n| {
        let mut key = wa::MessageKey::default();
        key.id = Some(format!("H{n}"));
        let mut info = wa::WebMessageInfo::default();
        info.key = MessageField::some(key);
        info.message = MessageField::some(wa::Message::text("old"));
        let mut item = wa::HistorySyncMsg::default();
        item.message = MessageField::some(info);
        item
    });
    let mut conversation = wa::Conversation::default();
    conversation.id = "77@lid".into();
    conversation.pn_jid = Some(PEER.into());
    conversation.name = Some("Rahim".into());
    conversation.unread_count = Some(2);
    conversation.messages = messages.collect();
    let mut status = wa::Conversation::default();
    status.id = "status@broadcast".into();
    let mut history = wa::HistorySync::default();
    history.sync_type = wa::history_sync::HistorySyncType::INITIAL_BOOTSTRAP;
    history.conversations = vec![status, conversation];
    let (packed, size) = pack(&history);
    let history = LazyHistorySync::new(packed.into(), size, 0, None, None);
    client.core_event(WaEvent::HistorySync(Box::new(history)), &account);

    let events = wait_for(&sink, |events| matches!(events.last(), Some(Event::ChatUnread { .. }))).await;
    let chat = ChatId(PEER.into());
    let [Event::ChatMoved { .. }, name, Event::History(first), Event::History(second), unread] = events.as_slice() else {
        panic!("unexpected events")
    };
    assert_eq!(*name, Event::ChatName { chat: chat.clone(), name: "Rahim".into() });
    assert_eq!((first.len(), second.len()), (HISTORY_CHUNK, 1));
    assert_eq!(second[0].chat, chat);
    assert_eq!(*unread, Event::ChatUnread { chat, unread: 2 });
    drop((client, account));
    running.close().await;
}

/// The store keys messages by (chat, sender, id), so every copy of a message must agree on all three.
#[tokio::test(flavor = "multi_thread")]
async fn all_copies_of_a_message_have_the_same_addresses() {
    let (folder, sink) = (Folder::new(), Arc::new(Recorder::default()));
    let running = open(&folder, &sink).await;
    let account = running.account.clone();
    let (client, hook) = (account.client(), hook(&running));
    client.persistence_manager().process_command(DeviceCommand::SetLid(Some(jid("11:4@lid")))).await;
    client.persistence_manager().process_command(DeviceCommand::SetId(Some(jid("8801000000001:4@s.whatsapp.net")))).await;
    client.add_lid_pn_mapping("77", "8801000000002", LearningSource::Usync).await.unwrap();
    let group = "120363000000000001@g.us";

    for (chat, sender, from_me) in [
        // Direct chat, received: by number, by LID, from another device.
        (PEER, "8801000000002:9@s.whatsapp.net", false),
        ("77@lid", "77:3@lid", false),
        // Direct chat, written on the phone.
        (PEER, "8801000000001:0@s.whatsapp.net", true),
        ("77@lid", "11@lid", true),
        // Group.
        (group, "77:2@lid", false),
        (group, "8801000000002:5@s.whatsapp.net", false),
        (group, "11:1@lid", true),
    ] {
        let is_group = chat == group;
        let source =
            MessageSource { chat: jid(chat), sender: jid(sender), is_from_me: from_me, is_group, ..Default::default() };
        hook.on_messages(client.clone(), &[incoming(source, "x")]).await.unwrap();
    }
    account.send_text(&ChatId(PEER.into()), "x", None).await.unwrap();

    let old = |from_me: bool, participant: Option<&str>| {
        let mut key = wa::MessageKey::default();
        key.id = Some("IN1".into());
        key.from_me = Some(from_me);
        key.participant = participant.map(Into::into);
        let mut info = wa::WebMessageInfo::default();
        info.key = MessageField::some(key);
        info.message = MessageField::some(wa::Message::text("x"));
        let mut item = wa::HistorySyncMsg::default();
        item.message = MessageField::some(info);
        item
    };
    let mut direct = wa::Conversation::default();
    direct.id = "77@lid".into();
    direct.messages = vec![old(false, None), old(true, None)];
    let mut many = wa::Conversation::default();
    many.id = group.into();
    many.messages = vec![old(false, Some("77:2@lid")), old(false, Some(PEER)), old(true, Some("11@lid"))];
    let mut history = wa::HistorySync::default();
    history.conversations = vec![direct, many];
    let (packed, size) = pack(&history);
    account.import_for_test(&client, LazyHistorySync::new(packed.into(), size, 3, None, None)).await;

    let mut seen = BTreeSet::new();
    let mut count = 0;
    for event in sink.take() {
        let messages = match event {
            Event::Message(message) => vec![message],
            Event::History(messages) => messages,
            _ => continue,
        };
        for message in messages {
            count += 1;
            seen.insert((message.chat.0, message.sender, message.from_me));
        }
    }
    let expected = [(PEER, PEER, false), (PEER, OWN, true), (group, PEER, false), (group, OWN, true)];
    assert_eq!(count, 13);
    assert_eq!(seen, expected.map(|(chat, sender, me)| (chat.to_owned(), sender.to_owned(), me)).into());
    drop((client, account, hook));
    running.close().await;
}

impl Account {
    async fn import_for_test(self: &Arc<Self>, client: &Arc<Client>, history: LazyHistorySync) {
        let (account, client) = (self.clone(), client.clone());
        spawn_blocking(move || account.import(&client, &history)).await.unwrap().unwrap();
    }
}

/// The phone sends zlib data; stored blocks are valid zlib and need no compressor.
fn pack(history: &wa::HistorySync) -> (Vec<u8>, usize) {
    use whatsapp_rust::waproto::protobuf::Message as _;
    let raw = history.encode_to_vec();
    let mut packed = vec![0x78, 0x01];
    let mut blocks = raw.chunks(0xffff).peekable();
    while let Some(block) = blocks.next() {
        let size = block.len() as u16;
        packed.push(u8::from(blocks.peek().is_none()));
        packed.extend(size.to_le_bytes());
        packed.extend((!size).to_le_bytes());
        packed.extend(block);
    }
    let (a, b) = raw.iter().fold((1u32, 0u32), |(a, b), byte| {
        let a = (a + u32::from(*byte)) % 65521;
        (a, (b + a) % 65521)
    });
    packed.extend(((b << 16) | a).to_be_bytes());
    (packed, raw.len())
}

#[test]
fn outbox_sends_once_per_connection_and_reports_confirmation() {
    let chat = ChatId(PEER.into());
    let mut outbox = Outbox::default();
    assert!(outbox.begin("m", &chat, 1));
    assert!(!outbox.begin("m", &chat, 1), "already on its way");
    assert!(outbox.begin("m", &chat, 2), "never confirmed before the connection was lost");
    assert_eq!(outbox.acknowledged("m", None), Some((chat.clone(), Delivery::Sent)));
    assert!(!outbox.begin("m", &chat, 3), "a stale pending list must not send it again");
    assert_eq!(outbox.acknowledged("m", None), None);

    assert!(outbox.begin("busy", &chat, 3));
    assert_eq!(outbox.acknowledged("busy", Some("503")), None);
    assert!(outbox.begin("busy", &chat, 3), "stays pending");
    assert_eq!(outbox.acknowledged("busy", Some("479")), Some((chat, Delivery::Failed)));
}

const GROUP: &str = "120363000000000001@g.us";

/// Knows both addresses of the user and of the peer.
async fn open_with_lids(folder: &Folder, sink: &Arc<Recorder>) -> Running {
    let running = open(folder, sink).await;
    let client = running.account.client();
    client.persistence_manager().process_command(DeviceCommand::SetLid(Some(jid("11:4@lid")))).await;
    client.add_lid_pn_mapping("77", "8801000000002", LearningSource::Usync).await.unwrap();
    running
}

fn key(remote: &str, from_me: bool, participant: Option<&str>) -> wa::MessageKey {
    let mut key = wa::MessageKey::default();
    key.id = Some("IN1".into());
    key.remote_jid = Some(remote.into());
    key.from_me = Some(from_me);
    key.participant = participant.map(Into::into);
    key
}

fn reaction(key: wa::MessageKey) -> wa::Message {
    whatsapp_rust::proto_helpers::build_reaction_message(key, "x", 60_000)
}

fn revoke(key: wa::MessageKey) -> wa::Message {
    let mut protocol = wa::message::ProtocolMessage::default();
    protocol.r#type = Some(wa::message::protocol_message::Type::REVOKE);
    protocol.key = MessageField::some(key);
    let mut message = wa::Message::default();
    message.protocol_message = MessageField::some(protocol);
    message
}

fn source(chat: &str, sender: &str) -> MessageSource {
    MessageSource {
        chat: jid(chat),
        sender: jid(sender),
        is_from_me: sender.starts_with("11") || sender == OWN,
        is_group: chat == GROUP,
        ..Default::default()
    }
}

/// The store finds a message by its key, so a change must name it exactly as the message named itself.
#[tokio::test(flavor = "multi_thread")]
async fn changes_name_messages_like_the_messages_themselves() {
    let (folder, sink) = (Folder::new(), Arc::new(Recorder::default()));
    let running = open_with_lids(&folder, &sink).await;
    let (client, hook) = (running.account.client(), hook(&running));
    // Where the message is, who wrote it, who reacts, and the key they send.
    for (chat, author, reactor, key) in [
        (PEER, PEER, OWN, key(PEER, false, None)),
        ("77@lid", "77:3@lid", "11:2@lid", key("77@lid", false, None)),
        (PEER, OWN, PEER, key(OWN, false, None)),
        ("77@lid", "11@lid", "77@lid", key("11@lid", false, None)),
        ("77@lid", "77@lid", "77:1@lid", key("11@lid", true, None)),
        (GROUP, "77@lid", "11@lid", key(GROUP, false, Some("77@lid"))),
        (GROUP, "11@lid", "77@lid", key(GROUP, false, Some("11@lid"))),
        (GROUP, OWN, PEER, key(GROUP, false, Some(OWN))),
        (GROUP, "77@lid", "77:5@lid", key(GROUP, true, Some("77@lid"))),
    ] {
        let batch = [
            incoming(source(chat, author), "x"),
            incoming_content(source(chat, reactor), reaction(key), EditAttribute::Empty),
        ];
        hook.on_messages(client.clone(), &batch).await.unwrap();
        let events = sink.take();
        let [Event::Message(message), Event::Reaction { target, sender, from_me, .. }] = events.as_slice() else {
            panic!("{events:?}")
        };
        assert_eq!(*target, message.key(), "{chat} {author} {reactor}");
        assert_eq!((sender == OWN, sender == PEER), (*from_me, !*from_me));
    }
    drop((client, hook));
    running.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn changes_are_acknowledged_only_when_stored() {
    let (folder, sink) = (Folder::new(), Arc::new(Recorder::default()));
    let running = open_with_lids(&folder, &sink).await;
    let (client, hook) = (running.account.client(), hook(&running));
    let by_admin = |edit| incoming_content(source(GROUP, "77@lid"), revoke(key(GROUP, false, Some("11@lid"))), edit);

    sink.broken.store(true, SeqCst);
    assert!(hook.on_messages(client.clone(), &[by_admin(EditAttribute::AdminRevoke)]).await.is_err());
    sink.broken.store(false, SeqCst);
    hook.on_messages(client.clone(), &[by_admin(EditAttribute::AdminRevoke)]).await.unwrap();
    let target = MessageKey { chat: ChatId(GROUP.into()), sender: OWN.into(), id: "IN1".into() };
    assert_eq!(sink.take(), [Event::Deleted { target }]);

    hook.on_messages(client.clone(), &[by_admin(EditAttribute::SenderRevoke)]).await.unwrap();
    assert_eq!(sink.take(), [], "not an admin");
    drop((client, hook));
    running.close().await;
}

fn sent(age: i64) -> Message {
    Message {
        id: "M1".into(),
        chat: ChatId(PEER.into()),
        sender: OWN.into(),
        from_me: true,
        timestamp: now().unwrap() - age,
        body: "text".into(),
        delivery: Delivery::Sent,
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reply_keeps_its_quote_for_the_resend() {
    let (folder, sink) = (Folder::new(), Arc::new(Recorder::default()));
    let running = open_with_lids(&folder, &sink).await;
    let (account, chat) = (&running.account, ChatId(PEER.into()));
    let mut original = Message { sender: PEER.into(), from_me: false, ..sent(5) };
    account.send_text(&chat, "answer", Some(&original)).await.unwrap();
    let message = only_message(sink.take());
    let quote = message.quote.clone().unwrap();
    assert_eq!((quote.id.as_str(), quote.sender.as_str(), quote.body.as_str()), ("M1", PEER, "text"));

    // What `deliver` sends, for new and pending messages alike.
    let client = account.client();
    let content = text_content(&client, &jid(PEER), &message.body, message.quote.as_ref()).await;
    let text = content.extended_text_message.as_option().unwrap();
    let context = text.context_info.as_option().unwrap();
    assert_eq!(text.text.as_deref(), Some("answer"));
    assert_eq!((context.stanza_id.as_deref(), context.participant.as_deref()), (Some("M1"), Some(PEER)));
    assert_eq!(context.quoted_message.as_option().unwrap().conversation.as_deref(), Some("text"));
    assert_eq!(address(&client, jid(PEER), true).await, jid("77@lid"));
    assert_eq!(address(&client, jid(OWN), true).await, jid("11@lid"));

    original.deleted = true;
    account.send_text(&chat, "late answer", Some(&original)).await.unwrap();
    assert_eq!(only_message(sink.take()).quote, None);
    original.chat = ChatId(GROUP.into());
    assert!(account.send_text(&chat, "x", Some(&original)).await.is_err());
    assert_eq!(sink.take(), []);
    drop(client);
    running.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn changes_and_pictures_are_refused_offline() {
    let (folder, sink) = (Folder::new(), Arc::new(Recorder::default()));
    let running = open(&folder, &sink).await;
    let account = &running.account;
    let text = |result: Result<()>| result.unwrap_err().to_string();
    assert!(text(account.react(&sent(5), Some("x")).await).contains("offline"));
    assert!(text(account.edit(&sent(5), "new").await).contains("offline"));
    assert!(text(account.delete(&sent(5)).await).contains("offline"));
    let photo = Message { kind: Kind::Photo, ..sent(5) };
    assert!(text(account.edit(&photo, "new").await).contains("only text"));
    assert!(text(account.avatar(PEER, None).await.map(drop)).contains("offline"));
    assert!(account.avatar("not an address", None).await.is_err());
    assert_eq!(sink.take(), []);
    running.close().await;
}

#[test]
fn only_own_sent_recent_messages_can_be_changed() {
    assert!(ensure_changeable(&sent(60), EDIT_WINDOW).is_ok());
    assert!(ensure_changeable(&sent(EDIT_WINDOW + 5), EDIT_WINDOW).is_err());
    assert!(ensure_changeable(&Message { from_me: false, ..sent(5) }, EDIT_WINDOW).is_err());
    assert!(ensure_changeable(&Message { deleted: true, ..sent(5) }, EDIT_WINDOW).is_err());
    assert!(ensure_changeable(&Message { delivery: Delivery::Pending, ..sent(5) }, EDIT_WINDOW).is_err());
}

#[tokio::test]
async fn answers_reach_the_one_who_waits() {
    let mut answers = Answers::default();
    // Faster than the send itself, next to the answer to an ordinary message.
    answers.listen();
    answers.received("text", true);
    answers.received("a", true);
    assert_eq!(answers.expect("a").try_recv(), Ok(true));
    assert!(answers.early.is_none());

    answers.listen();
    let waiting = answers.expect("b");
    answers.received("a", true);
    answers.received("b", false);
    assert_eq!(waiting.await, Ok(false));

    answers.listen();
    let waiting = answers.expect("c");
    answers.give_up();
    assert!(waiting.await.is_err());
}

/// The part of `react`, `edit` and `delete` that needs no server.
#[tokio::test(flavor = "multi_thread")]
async fn server_answers_come_through_the_event_handler() {
    let (folder, sink) = (Folder::new(), Arc::new(Recorder::default()));
    let running = open(&folder, &sink).await;
    let account = running.account.clone();
    let client = account.client();
    account.answers().listen();
    let waiting = account.answers().expect("OUT");
    let ack = |class: &str| {
        whatsapp_rust::types::events::ServerAck::builder().id("OUT".into()).class(class.into()).build()
    };
    client.core_event(WaEvent::ServerAck(ack("receipt")), &account);
    client.core_event(WaEvent::ServerAck(ack("message")), &account);
    assert_eq!(waiting.await, Ok(true));
    assert_eq!(sink.take(), []);
    drop((client, account));
    running.close().await;
}

struct Download(u16, Vec<u8>);

#[async_trait::async_trait]
impl HttpClient for Download {
    async fn execute(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
        Ok(HttpResponse::new(self.0, self.1.clone()))
    }
}

#[tokio::test]
async fn picture_answers() {
    use ProfilePictureLookup::*;
    let found = || {
        let url = "https://example.invalid/p".into();
        Found(whatsapp_rust::wacore::iq::contacts::ProfilePicture { id: "7".into(), url, direct_path: None, hash: None })
    };
    let jpeg = Download(200, vec![0xff, 0xd8, 1]);
    let new = Avatar::New { tag: "7".into(), jpeg: jpeg.1.clone() };
    assert_eq!(picture(&jpeg, found(), None).await.unwrap(), new);
    assert_eq!(picture(&jpeg, found(), Some("6")).await.unwrap(), new);
    assert_eq!(picture(&NoNetwork, found(), Some("7")).await.unwrap(), Avatar::Unchanged);
    assert_eq!(picture(&NoNetwork, Unchanged, Some("7")).await.unwrap(), Avatar::Unchanged);
    assert_eq!(picture(&NoNetwork, NotFound, None).await.unwrap(), Avatar::None);
    assert_eq!(picture(&NoNetwork, NotAuthorized, Some("7")).await.unwrap(), Avatar::None);
    assert!(picture(&NoNetwork, found(), None).await.is_err());
    assert!(picture(&Download(404, vec![]), found(), None).await.is_err());
    assert!(picture(&Download(200, b"<html>".to_vec()), found(), None).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn picture_requests_are_paced() {
    let pace = Pace::default();
    let running = AtomicU32::new(0);
    let one = || {
        pace.run(async {
            assert_eq!(running.fetch_add(1, SeqCst), 0, "one at a time");
            tokio::time::sleep(Duration::from_millis(5)).await;
            running.fetch_sub(1, SeqCst);
            anyhow::Ok(std::time::Instant::now())
        })
    };
    let (a, b, c) = tokio::join!(one(), one(), one());
    let mut times = [a.unwrap(), b.unwrap(), c.unwrap()];
    times.sort();
    assert!(times[1] - times[0] >= PICTURE_GAP && times[2] - times[1] >= PICTURE_GAP);

    assert!(pace.run(async { Err::<(), _>(TooMany.into()) }).await.is_err());
    let refused = pace.run(async { anyhow::Ok(()) }).await.unwrap_err();
    assert!(refused.to_string().contains("paused"));
}

#[tokio::test(flavor = "multi_thread")]
async fn mutes_and_new_pictures_are_reported() {
    use whatsapp_rust::types::events::{MuteUpdate, PictureUpdate};
    let (folder, sink) = (Folder::new(), Arc::new(Recorder::default()));
    let running = open_with_lids(&folder, &sink).await;
    let account = running.account.clone();
    let client = account.client();
    let time = Timestamp::from_secs(5).unwrap();
    let mut action = wa::sync_action_value::MuteAction::default();
    action.muted = Some(true);
    action.mute_end_timestamp = Some(-1);
    let mute = MuteUpdate::builder().jid(jid("77@lid")).timestamp(time).action(Box::new(action)).from_full_sync(true);
    client.core_event(WaEvent::MuteUpdate(mute.build()), &account);
    let muted = Event::ChatMuted { chat: ChatId(PEER.into()), until: Some(i64::MAX) };
    wait_for(&sink, |events| events.contains(&muted)).await;

    let update = PictureUpdate::builder().jid(jid("77@lid")).timestamp(time).removed(false).build();
    client.core_event(WaEvent::PictureUpdate(update), &account);
    wait_for(&sink, |events| events.contains(&Event::AvatarChanged { jid: PEER.into() })).await;
    drop((client, account));
    running.close().await;
}

/// Also proves that later live messages get the address that history gave the chat.
#[tokio::test(flavor = "multi_thread")]
async fn history_finds_the_number_of_a_hidden_chat() {
    let (folder, sink) = (Folder::new(), Arc::new(Recorder::default()));
    let running = open(&folder, &sink).await;
    let (account, hook) = (running.account.clone(), hook(&running));
    let client = account.client();
    let chat = |id: &str, old: Option<&str>| {
        let mut conversation = wa::Conversation::default();
        conversation.id = id.into();
        conversation.old_jid = old.map(Into::into);
        conversation.name = Some(id.into());
        conversation.mute_end_time = Some(0);
        conversation
    };
    let mut contact = wa::InlineContact::default();
    contact.lid_jid = Some("88@lid".into());
    contact.pn_jid = Some("8801000000003@s.whatsapp.net".into());
    let mut history = wa::HistorySync::default();
    history.sync_type = wa::history_sync::HistorySyncType::INITIAL_BOOTSTRAP;
    history.conversations = vec![chat("77@lid", Some(PEER)), chat("88@lid", None), chat("99@lid", None)];
    history.inline_contacts = vec![contact];
    let (packed, size) = pack(&history);
    account.import_for_test(&client, LazyHistorySync::new(packed.into(), size, 0, None, None)).await;
    let muted: Vec<_> = sink
        .take()
        .into_iter()
        .filter_map(|event| match event {
            Event::ChatMuted { chat, until: None } => Some(chat.0),
            _ => None,
        })
        .collect();
    assert_eq!(muted, [PEER, "8801000000003@s.whatsapp.net", "99@lid"]);

    for (lid, number) in [("77@lid", PEER), ("88@lid", "8801000000003@s.whatsapp.net")] {
        hook.on_messages(client.clone(), &[incoming(source(lid, lid), "x")]).await.unwrap();
        assert_eq!(only_message(sink.take()).chat.0, number);
    }

    // Already reported under its hidden id: the move comes before anything with the new address.
    let mut later = wa::HistorySync::default();
    later.sync_type = wa::history_sync::HistorySyncType::INITIAL_BOOTSTRAP;
    later.conversations = vec![chat("99@lid", Some("8801000000004@s.whatsapp.net"))];
    let (packed, size) = pack(&later);
    account.import_for_test(&client, LazyHistorySync::new(packed.into(), size, 0, None, None)).await;
    let number = "8801000000004@s.whatsapp.net";
    let events = sink.take_all();
    assert_eq!(events[0], moved("99@lid", number));
    assert!(events.contains(&Event::ChatMuted { chat: ChatId(number.into()), until: None }));
    assert_eq!(events.iter().filter(|event| matches!(event, Event::ChatMoved { .. })).count(), 1);
    drop((client, account, hook));
    running.close().await;
}

fn moved(from: &str, to: &str) -> Event {
    Event::ChatMoved { from: ChatId(from.into()), to: ChatId(to.into()) }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chat_moves_before_the_first_event_with_its_number() {
    let (folder, sink) = (Folder::new(), Arc::new(Recorder::default()));
    let running = open(&folder, &sink).await;
    let (account, hook) = (running.account.clone(), hook(&running));
    let client = account.client();
    let hidden = || incoming(source("77@lid", "77@lid"), "x");
    hook.on_messages(client.clone(), &[hidden()]).await.unwrap();
    let old = only_message(sink.take_all());
    assert_eq!(old.chat.0, "77@lid");

    // Learned from the message itself. Not stored is not told: it comes again with the next try.
    let mut named = source("77@lid", "77:3@lid");
    named.sender_alt = Some(jid(PEER));
    sink.broken.store(true, SeqCst);
    assert!(hook.on_messages(client.clone(), &[incoming(named.clone(), "x")]).await.is_err());
    sink.broken.store(false, SeqCst);
    hook.on_messages(client.clone(), &[incoming(named, "x")]).await.unwrap();
    let events = sink.take_all();
    let [first, Event::Message(message)] = events.as_slice() else { panic!("{events:?}") };
    assert_eq!(*first, moved("77@lid", PEER));
    assert_eq!((message.chat.0.as_str(), message.sender.as_str()), (PEER, PEER));

    // Told once per run, and the old address is gone even though the library never learned the pair.
    assert!(known_pair(&client, "77@lid").await.unwrap().is_none());
    hook.on_messages(client.clone(), &[hidden()]).await.unwrap();
    assert_eq!(only_message(sink.take_all()).chat.0, PEER);
    // What the app still holds from before the move is brought up to date too.
    let quoting = account.send_text(&ChatId(PEER.into()), "x", Some(&old)).await;
    quoting.unwrap();
    assert_eq!(only_message(sink.take_all()).quote.unwrap().sender, PEER);
    account.emit(vec![Event::Edited { target: old.key(), body: "y".into(), timestamp: 1 }]).await.unwrap();
    let target = MessageKey { chat: ChatId(PEER.into()), sender: PEER.into(), id: "IN1".into() };
    assert_eq!(sink.take_all(), [Event::Edited { target, body: "y".into(), timestamp: 1 }]);
    account.emit(vec![Event::Delivery { chat: old.chat.clone(), ids: vec![], delivery: Delivery::Read }]).await.unwrap();
    assert_eq!(sink.take_all(), [Event::Delivery { chat: ChatId(PEER.into()), ids: vec![], delivery: Delivery::Read }]);
    drop((client, account, hook));
    running.close().await;
}

/// The library learns pairs without any event, and messages may then come by number.
#[tokio::test(flavor = "multi_thread")]
async fn silently_learned_numbers_move_chats_and_senders() {
    let (folder, sink) = (Folder::new(), Arc::new(Recorder::default()));
    let running = open_with_lids(&folder, &sink).await;
    let (client, hook) = (running.account.client(), hook(&running));
    hook.on_messages(client.clone(), &[incoming(source(GROUP, PEER), "x")]).await.unwrap();
    let events = sink.take_all();
    let [first, Event::Message(_)] = events.as_slice() else { panic!("{events:?}") };
    assert_eq!(*first, moved("77@lid", PEER));
    hook.on_messages(client.clone(), &[from_peer("x")]).await.unwrap();
    only_message(sink.take_all());
    drop((client, hook));
    running.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stored_chats_are_settled_from_local_mappings() {
    let (folder, sink) = (Folder::new(), Arc::new(Recorder::default()));
    let running = open_with_lids(&folder, &sink).await;
    let chats = ["77@lid", "99@lid", PEER, GROUP, "nonsense"].map(|chat| ChatId(chat.into()));
    running.account.settle_addresses(chats.into()).await.unwrap();
    assert_eq!(sink.take_all(), [moved("77@lid", PEER)]);
    running.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_address_book_names_hidden_chats() {
    let (folder, sink) = (Folder::new(), Arc::new(Recorder::default()));
    let running = open(&folder, &sink).await;
    let account = running.account.clone();
    let client = account.client();
    let mut action = wa::sync_action_value::ContactAction::default();
    action.full_name = Some("Rahim".into());
    action.lid_jid = Some("77@lid".into());
    action.pn_jid = Some(PEER.into());
    let update = ContactUpdate::builder()
        .jid(jid(PEER))
        .timestamp(Timestamp::from_secs(5).unwrap())
        .action(Box::new(action))
        .from_full_sync(true)
        .build();
    client.core_event(WaEvent::ContactUpdate(update), &account);
    let name = Event::ChatName { chat: ChatId(PEER.into()), name: "Rahim".into() };
    let events = wait_for(&sink, |events| events.contains(&name)).await;
    assert_eq!(events, [moved("77@lid", PEER), name]);
    assert!(known_pair(&client, "77@lid").await.unwrap().is_some());
    drop((client, account));
    running.close().await;
}
