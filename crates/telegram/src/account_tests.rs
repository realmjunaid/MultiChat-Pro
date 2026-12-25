//! Accounts against a fake of the library's edge. Nothing here reaches the network.

use std::sync::atomic::AtomicUsize;

use grammers_mtsender::{InvocationError, RpcError};
use app_core::LoginStep;
use grammers_session::{BoxFuture, Session};
use grammers_tl_types::{Deserializable, Identifiable, Serializable};
use tokio::sync::oneshot;

use super::*;
use crate::Engine;
use crate::map::{Person, tests::*};
use crate::wire::Wire;

type Answer = Result<Vec<u8>, InvocationError>;

enum Reply {
    Now(Answer),
    /// Only after the test says so.
    After(oneshot::Receiver<()>, Answer),
}

/// Plays Telegram: answers with what a test put in, else with "nothing new".
#[derive(Default)]
struct Server {
    replies: Mutex<HashMap<u32, Vec<Reply>>>,
    asked: Mutex<Vec<(i32, Vec<u8>)>>,
    line: Mutex<Option<(mpsc::Sender<UpdatesLike>, oneshot::Sender<()>)>>,
    hung_up: Mutex<Vec<i32>>,
}

struct FakeWire(Arc<Server>);

impl Wire for FakeWire {
    fn call(&self, dc: i32, request: Vec<u8>) -> BoxFuture<'static, Answer> {
        let server = self.0.clone();
        Box::pin(async move {
            let kind = u32::from_le_bytes(*request.first_chunk().unwrap());
            lock(&server.asked).push((dc, request));
            let reply = {
                let mut replies = lock(&server.replies);
                replies.get_mut(&kind).filter(|replies| !replies.is_empty()).map(|replies| replies.remove(0))
            };
            match reply {
                Some(Reply::Now(answer)) => answer,
                Some(Reply::After(gate, answer)) => {
                    let _ = gate.await;
                    answer
                }
                None => usual(kind),
            }
        })
    }

    fn hang_up(&self, dc: i32) {
        lock(&self.0.hung_up).push(dc);
    }

    fn quit(&self) {
        *lock(&self.0.line) = None;
    }
}

impl Dial for FakeDial {
    fn dial(&self, _: Arc<Storage>, _: i32) -> Line {
        let (sender, updates) = mpsc::channel(1000);
        let (open, closed) = oneshot::channel::<()>();
        *lock(&self.0.line) = Some((sender, open));
        let runner = tokio::spawn(async move {
            let _ = closed.await;
        });
        Line { wire: Arc::new(FakeWire(self.0.clone())), updates, runner }
    }
}

struct FakeDial(Arc<Server>);

fn usual(kind: u32) -> Answer {
    Ok(match kind {
        functions::updates::GetState::CONSTRUCTOR_ID => state(1).to_bytes(),
        functions::updates::GetDifference::CONSTRUCTOR_ID => {
            enums::updates::Difference::Empty(types::updates::DifferenceEmpty { date: 1, seq: 1 }).to_bytes()
        }
        functions::messages::GetDialogs::CONSTRUCTOR_ID => dialogs(vec![], vec![], vec![], vec![]).to_bytes(),
        functions::account::GetNotifySettings::CONSTRUCTOR_ID => settings(None).to_bytes(),
        functions::auth::ExportLoginToken::CONSTRUCTOR_ID => token(b"usual", 30).to_bytes(),
        functions::messages::GetMessages::CONSTRUCTOR_ID => page(vec![]).to_bytes(),
        _ => return refused(400, "NOT_SCRIPTED"),
    })
}

fn refused(code: i32, message: &str) -> Answer {
    Err(InvocationError::Rpc(RpcError::from(types::RpcError { error_code: code, error_message: message.into() })))
}

fn token(token: &[u8], seconds: i64) -> enums::auth::LoginToken {
    types::auth::LoginToken { expires: (now().unwrap() + seconds) as i32, token: token.to_vec() }.into()
}

fn state(pts: i32) -> enums::updates::State {
    types::updates::State { pts, qts: 1, date: 1, seq: 1, unread_count: 0 }.into()
}

fn dialogs(
    dialogs: Vec<types::Dialog>,
    messages: Vec<types::Message>,
    users: Vec<types::User>,
    chats: Vec<enums::Chat>,
) -> enums::messages::Dialogs {
    let dialogs = dialogs.into_iter().map(Into::into).collect();
    let messages = messages.into_iter().map(Into::into).collect();
    let users = users.into_iter().map(Into::into).collect();
    types::messages::Dialogs { dialogs, messages, chats, users }.into()
}

fn page(messages: Vec<types::Message>) -> enums::messages::Messages {
    let messages = messages.into_iter().map(Into::into).collect();
    types::messages::Messages { messages, topics: vec![], chats: vec![], users: vec![] }.into()
}

fn dialog(peer: enums::Peer, top_message: i32, unread_count: i32) -> types::Dialog {
    types::Dialog {
        pinned: false,
        unread_mark: false,
        view_forum_as_messages: false,
        peer,
        top_message,
        read_inbox_max_id: 0,
        read_outbox_max_id: 0,
        unread_count,
        unread_mentions_count: 0,
        unread_reactions_count: 0,
        unread_poll_votes_count: 0,
        notify_settings: settings(None),
        pts: None,
        draft: None,
        folder_id: None,
        ttl_period: None,
    }
}

impl Server {
    /// Queues the answer to the next request of this kind.
    fn on<R: RemoteCall + Identifiable>(&self, answer: R::Return)
    where
        R::Return: Serializable,
    {
        self.reply::<R>(Reply::Now(Ok(answer.to_bytes())));
    }

    fn fail<R: Identifiable>(&self, code: i32, message: &str) {
        self.reply::<R>(Reply::Now(refused(code, message)));
    }

    fn reply<R: Identifiable>(&self, reply: Reply) {
        lock(&self.replies).entry(R::CONSTRUCTOR_ID).or_default().push(reply);
    }

    /// The requests of one kind so far, with their datacenters.
    fn asked<R: Identifiable + Deserializable>(&self) -> Vec<(i32, R)> {
        let asked = lock(&self.asked);
        let of_kind = asked.iter().filter(|(_, body)| body[..4] == R::CONSTRUCTOR_ID.to_le_bytes());
        of_kind.map(|(dc, body)| (*dc, R::from_bytes(&body[4..]).unwrap())).collect()
    }

    fn push(&self, updates: UpdatesLike) {
        lock(&self.line).as_ref().unwrap().0.try_send(updates).unwrap();
    }

    fn update(&self, update: impl Into<enums::Update>) {
        self.push(UpdatesLike::Updates(types::UpdateShort { update: update.into(), date: 0 }.into()));
    }

    fn message(&self, message: types::Message, pts: i32) {
        self.update(types::UpdateNewMessage { message: message.into(), pts, pts_count: 1 });
    }
}

/// Plays the app and its store.
#[derive(Default)]
struct App {
    events: Mutex<Vec<Event>>,
    stored: Mutex<Vec<MessageKey>>,
    broken: AtomicBool,
    lookups: AtomicUsize,
    slow_lookup: AtomicBool,
}

impl EventSink for App {
    fn handle(&self, _: &AccountId, event: Event) -> Result<()> {
        ensure!(!self.broken.load(SeqCst), "disk full");
        let mut stored = lock(&self.stored);
        match &event {
            Event::Message(message) => stored.push(message.key()),
            Event::History(messages) => stored.extend(messages.iter().map(Message::key)),
            Event::Renumbered { target, id } => {
                let place = stored.iter_mut().find(|key| *key == target).expect("Renumbered names a stored message");
                place.id = id.clone();
            }
            _ => {}
        }
        lock(&self.events).push(event);
        Ok(())
    }
}

impl App {
    fn seen(&self) -> Vec<Event> {
        lock(&self.events).clone()
    }

    fn forget(&self) {
        lock(&self.events).clear();
    }

    async fn until(&self, done: impl Fn(&[Event]) -> bool) -> Vec<Event> {
        for _ in 0..12_000 {
            let seen = self.seen();
            if done(&seen) {
                return seen;
            }
            sleep(Duration::from_millis(5)).await;
        }
        panic!("did not happen; seen: {:?}", self.seen());
    }

    fn messages(&self) -> Vec<Message> {
        let messages = self.seen().into_iter().filter_map(|event| match event {
            Event::Message(message) => Some(message),
            _ => None,
        });
        messages.collect()
    }

    async fn message(&self, body: &str) -> Message {
        self.until(|seen| seen.iter().any(|event| matches!(event, Event::Message(message) if message.body == body))).await;
        self.messages().into_iter().find(|message| message.body == body).unwrap()
    }
}

struct Bench {
    engine: Engine,
    server: Arc<Server>,
    app: Arc<App>,
    id: AccountId,
    folder: tempfile::TempDir,
}

fn keys() -> ApiKeys {
    ApiKeys { id: 1, hash: "not-a-key".into() }
}

fn chat(address: &str) -> ChatId {
    ChatId(address.into())
}

fn key(chat: &str, sender: &str, id: &str) -> MessageKey {
    MessageKey { chat: ChatId(chat.into()), sender: sender.into(), id: id.into() }
}

fn is_text(event: &Event, text: &str) -> bool {
    matches!(event, Event::Message(message) if message.body == text)
}

impl Bench {
    fn new() -> Bench {
        let folder = tempfile::tempdir().unwrap();
        let (server, app) = (Arc::new(Server::default()), Arc::new(App::default()));
        let store = app.clone();
        let lookup: Lookup = Arc::new(move |_, id| {
            store.lookups.fetch_add(1, SeqCst);
            if store.slow_lookup.load(SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            lock(&store.stored).iter().filter(|key| key.id == id).cloned().collect()
        });
        let shared = Shared {
            root: folder.path().to_owned(),
            sink: app.clone(),
            lookup,
            dial: Arc::new(FakeDial(server.clone())),
        };
        let engine = Engine::with_shared(tokio::runtime::Handle::current(), shared);
        Bench { engine, server, app, id: AccountId("t1".into()), folder }
    }

    fn storage(&self) -> Storage {
        let folder = self.folder.path().join("accounts/t1");
        std::fs::create_dir_all(&folder).unwrap();
        Storage::open(&folder.join("session.db")).unwrap()
    }

    /// Signed in, with chats: Ann (user 1), group 2, supergroup 4, channel 3. All of it reported before.
    async fn ready() -> Bench {
        let bench = Bench::new();
        let storage = bench.storage();
        let users = [user(OWN, "Me").into(), user(1, "Ann").into()];
        let chats = [group(2, "Team").into(), channel(3, "News", true).into(), channel(4, "Club", false).into()];
        for person in People::new(&users, &chats).full {
            storage.save_person(&person).unwrap();
            storage.list_chat(person.peer).unwrap();
        }
        storage.sign_in(OWN).unwrap();
        let channels = vec![grammers_session::types::ChannelState { id: 3, pts: 30 }];
        let state = grammers_session::types::UpdatesState { pts: 1, qts: 1, date: 1, seq: 1, channels };
        storage.save_state(&state).unwrap();
        storage.set_listed(true).unwrap();
        drop(storage);
        bench.start().await;
        bench.app.until(|seen| seen.contains(&Event::Connected { own_jid: "10@user.tg".into() })).await;
        bench.app.forget();
        bench
    }

    async fn start(&self) {
        self.engine.start(&self.id, keys()).await.unwrap();
    }

    /// Not signed in, at the phone number.
    async fn at_phone() -> Bench {
        let bench = Bench::new();
        bench.start().await;
        bench.engine.use_phone(&bench.id).await.unwrap();
        bench
    }

    async fn account(&self) -> Arc<Account> {
        let slot = self.engine.slot(&self.id);
        slot.lock().await.as_ref().unwrap().account.clone()
    }

    async fn send(&self, chat: &str, text: &str) -> Message {
        self.engine.send_text(&self.id, &ChatId(chat.into()), text, None).await.unwrap();
        self.app.messages().into_iter().rfind(|message| message.body == text).unwrap()
    }

    /// The next message sent gets this id.
    fn accept(&self, id: i32) {
        self.server.on::<functions::messages::SendMessage>(sent(id));
    }
}

fn sent(id: i32) -> enums::Updates {
    let sent: types::UpdateShortSentMessage = types::UpdateShortSentMessage {
        out: true,
        id,
        pts: 0,
        pts_count: 0,
        date: 5,
        media: None,
        entities: None,
        ttl_period: None,
    };
    sent.into()
}

fn updates(updates: Vec<enums::Update>) -> enums::Updates {
    types::Updates { updates, users: vec![], chats: vec![], date: 0, seq: 0 }.into()
}

fn signed_in() -> enums::auth::Authorization {
    let user = user(OWN, "Me").into();
    let done = types::auth::Authorization {
        setup_password_required: false,
        otherwise_relogin_days: None,
        tmp_sessions: None,
        future_auth_token: None,
        user,
    };
    done.into()
}

fn code_sent() -> enums::auth::SentCode {
    let r#type = types::auth::SentCodeTypeApp { length: 5 }.into();
    types::auth::SentCode { r#type, phone_code_hash: "ticket".into(), next_type: None, timeout: None }.into()
}

fn error(result: Result<()>) -> Option<Error> {
    result.unwrap_err().downcast_ref().copied()
}

type SendCode = functions::auth::SendCode;
type SignIn = functions::auth::SignIn;
type SendMessage = functions::messages::SendMessage;
type GetDifference = functions::updates::GetDifference;
type GetHistory = functions::messages::GetHistory;

/// A password check with the hint "pet".
fn password(srp_id: i64) -> enums::account::Password {
    let prime = crate::login::KNOWN_PRIME.as_bytes().chunks(2);
    let p = prime.map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap()).collect();
    let method = types::PasswordKdfAlgoSha256Sha256Pbkdf2Hmacsha512iter100000Sha256ModPow {
        salt1: vec![1; 40],
        salt2: vec![2; 16],
        g: 3,
        p,
    };
    types::account::Password {
        has_recovery: false,
        has_secure_values: false,
        has_password: true,
        current_algo: Some(method.into()),
        srp_b: Some(vec![5; 256]),
        srp_id: Some(srp_id),
        hint: Some("pet".into()),
        email_unconfirmed_pattern: None,
        new_algo: enums::PasswordKdfAlgo::Unknown,
        new_secure_algo: enums::SecurePasswordKdfAlgo::Unknown,
        secure_random: vec![7; 256],
        pending_reset_date: None,
        login_email_pattern: None,
    }
    .into()
}

fn usual_code() -> Event {
    Event::Qr("tg://login?token=dXN1YWw".into())
}

// Login

#[tokio::test]
async fn login_goes_from_the_phone_to_the_chat_list() {
    let bench = Bench::at_phone().await;
    assert_eq!(bench.app.seen(), [usual_code(), Event::Login(LoginStep::Phone)]);

    bench.server.on::<SendCode>(code_sent());
    bench.engine.submit_phone(&bench.id, "+00 (000) 000-01").await.unwrap();
    assert_eq!(bench.server.asked::<SendCode>()[0].1.phone_number, "0000000001");
    assert_eq!(bench.app.seen().last(), Some(&Event::Login(LoginStep::Code { wrong: false })));

    bench.server.on::<SignIn>(signed_in());
    bench.engine.submit_code(&bench.id, "0 00-00").await.unwrap();
    let asked = &bench.server.asked::<SignIn>()[0].1;
    assert_eq!((asked.phone_code.as_deref(), asked.phone_code_hash.as_str()), (Some("00000"), "ticket"));
    bench.app.until(|seen| seen.contains(&Event::Connected { own_jid: "10@user.tg".into() })).await;

    // The login is kept.
    bench.engine.stop(&bench.id).await;
    bench.app.forget();
    bench.start().await;
    bench.app.until(|seen| matches!(seen, [Event::Connected { .. }])).await;
}

#[tokio::test]
async fn login_errors_are_told_apart() {
    let bench = Bench::at_phone().await;
    assert_eq!(error(bench.engine.submit_phone(&bench.id, "12").await), Some(Error::WrongPhone));
    for (code, name, expected) in [
        (400, "PHONE_NUMBER_INVALID", Error::WrongPhone),
        (400, "PHONE_NUMBER_BANNED", Error::Banned),
        (400, "API_ID_INVALID", Error::BadKeys),
        (400, "PHONE_NUMBER_FLOOD", Error::TooMany { seconds: None }),
    ] {
        bench.server.fail::<SendCode>(code, name);
        assert_eq!(error(bench.engine.submit_phone(&bench.id, "0000000001").await), Some(expected));
    }
    assert_eq!(bench.app.seen(), [usual_code(), Event::Login(LoginStep::Phone)]);

    bench.server.on::<SendCode>(code_sent());
    bench.engine.submit_phone(&bench.id, "0000000001").await.unwrap();
    bench.server.fail::<SignIn>(400, "PHONE_CODE_INVALID");
    assert_eq!(error(bench.engine.submit_code(&bench.id, "1").await), Some(Error::WrongCode));
    assert_eq!(bench.app.seen().last(), Some(&Event::Login(LoginStep::Code { wrong: true })));
    bench.server.fail::<SignIn>(400, "PHONE_CODE_EXPIRED");
    assert_eq!(error(bench.engine.submit_code(&bench.id, "1").await), Some(Error::ExpiredCode));
    assert_eq!(bench.app.seen().last(), Some(&Event::Login(LoginStep::Phone)));

    bench.server.fail::<SendCode>(420, "FLOOD_WAIT_77");
    let wait = error(bench.engine.submit_phone(&bench.id, "0000000001").await);
    assert_eq!(wait, Some(Error::TooMany { seconds: Some(77) }));
    // Until then the server is left alone.
    let asked = bench.server.asked::<SendCode>().len();
    assert!(matches!(
        error(bench.engine.submit_phone(&bench.id, "0000000001").await),
        Some(Error::TooMany { seconds: Some(1..=77) })
    ));
    assert_eq!(bench.server.asked::<SendCode>().len(), asked);
}

#[tokio::test]
async fn a_number_without_an_account_is_an_error() {
    let bench = Bench::at_phone().await;
    bench.server.on::<SendCode>(code_sent());
    bench.engine.submit_phone(&bench.id, "0000000001").await.unwrap();
    bench.server.on::<SignIn>(types::auth::AuthorizationSignUpRequired { terms_of_service: None }.into());
    assert_eq!(error(bench.engine.submit_code(&bench.id, "1").await), Some(Error::NoAccount));
    assert_eq!(bench.app.seen().last(), Some(&Event::Login(LoginStep::Phone)));
    assert!(bench.server.asked::<functions::auth::SignUp>().is_empty());
}

#[tokio::test]
async fn login_moves_to_the_datacenter_of_the_account() {
    let bench = Bench::at_phone().await;
    bench.server.fail::<SendCode>(303, "PHONE_MIGRATE_4");
    bench.server.on::<SendCode>(code_sent());
    bench.engine.submit_phone(&bench.id, "0000000001").await.unwrap();
    let asked: Vec<i32> = bench.server.asked::<SendCode>().iter().map(|(dc, _)| *dc).collect();
    assert_eq!((asked, lock(&bench.server.hung_up).clone()), (vec![2, 4], vec![2]));
}

#[tokio::test]
async fn login_asks_for_the_password_until_it_is_right() {
    let bench = Bench::at_phone().await;
    bench.server.on::<SendCode>(code_sent());
    bench.engine.submit_phone(&bench.id, "0000000001").await.unwrap();

    let asks = |wrong| Event::Login(LoginStep::Password { hint: "pet".into(), wrong });
    bench.server.fail::<SignIn>(401, "SESSION_PASSWORD_NEEDED");
    bench.server.on::<functions::account::GetPassword>(password(1));
    bench.engine.submit_code(&bench.id, "1").await.unwrap();
    assert_eq!(bench.app.seen().last(), Some(&asks(false)));

    bench.server.fail::<functions::auth::CheckPassword>(400, "PASSWORD_HASH_INVALID");
    bench.server.on::<functions::account::GetPassword>(password(2));
    assert_eq!(error(bench.engine.submit_password(&bench.id, "wrong").await), Some(Error::WrongPassword));
    assert_eq!(bench.app.seen().last(), Some(&asks(true)));

    bench.server.on::<functions::auth::CheckPassword>(signed_in());
    bench.engine.submit_password(&bench.id, "right").await.unwrap();
    let proofs: Vec<i64> = bench
        .server
        .asked::<functions::auth::CheckPassword>()
        .into_iter()
        .map(|(_, asked)| match asked.password {
            enums::InputCheckPasswordSrp::Srp(proof) => proof.srp_id,
            enums::InputCheckPasswordSrp::InputCheckPasswordEmpty => 0,
        })
        .collect();
    assert_eq!(proofs, [1, 2]);
    bench.app.until(|seen| matches!(seen.last(), Some(Event::Connected { .. }))).await;
}

#[test]
fn keys_do_not_show() {
    assert!(!format!("{:?}", keys()).contains("not-a-key"));
}

// Login by QR code. The time is not real here: it jumps to the next thing that waits.

type Export = functions::auth::ExportLoginToken;
type Import = functions::auth::ImportLoginToken;

fn scanned() -> enums::auth::LoginToken {
    types::auth::LoginTokenSuccess { authorization: signed_in() }.into()
}

fn moved(dc_id: i32) -> enums::auth::LoginToken {
    types::auth::LoginTokenMigrateTo { dc_id, token: b"accepted".to_vec() }.into()
}

fn codes(seen: &[Event]) -> usize {
    seen.iter().filter(|event| matches!(event, Event::Qr(_))).count()
}

fn is_connected(seen: &[Event]) -> bool {
    matches!(seen.last(), Some(Event::Connected { .. }))
}

#[tokio::test(start_paused = true)]
async fn codes_are_renewed_before_they_end() {
    let bench = Bench::new();
    bench.server.on::<Export>(token(b"one", 20));
    bench.server.on::<Export>(token(b"two", 30));
    let begin = Instant::now();
    bench.start().await;
    let code = |text: &str| Event::Qr(format!("tg://login?token={text}"));
    assert_eq!(bench.app.seen(), [code("b25l")]);
    let seen = bench.app.until(|seen| seen.len() == 2).await;
    assert_eq!(seen[1], code("dHdv"));
    assert!((15..20).contains(&begin.elapsed().as_secs()));
    let asked = &bench.server.asked::<Export>()[0].1;
    assert_eq!((asked.api_id, asked.api_hash.as_str()), (1, "not-a-key"));
    // A second start does not disturb them.
    bench.start().await;
    bench.engine.use_qr(&bench.id).await.unwrap();
    assert_eq!(bench.app.seen().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_scan_signs_in_at_once() {
    let bench = Bench::new();
    bench.start().await;
    let begin = Instant::now();
    bench.server.on::<Export>(scanned());
    bench.server.update(enums::Update::LoginToken);
    bench.app.until(is_connected).await;
    assert!(begin.elapsed() < Duration::from_secs(1));
    assert_eq!(codes(&bench.app.seen()), 1);
    // The account works on the same connection.
    bench.server.message(text(20, user_peer(1), "hi"), 2);
    assert!(bench.engine.use_phone(&bench.id).await.is_err() && bench.engine.use_qr(&bench.id).await.is_err());
    bench.engine.stop(&bench.id).await;
    assert_eq!(bench.storage().own(), Some(OWN));
}

#[tokio::test(start_paused = true)]
async fn a_scan_during_a_renewal_is_not_lost() {
    // The update comes while the request for the next code is on its way, and that answer is only a code.
    let bench = Bench::new();
    bench.start().await;
    let (open, gate) = oneshot::channel();
    bench.server.reply::<Export>(Reply::After(gate, Ok(token(b"late", 30).to_bytes())));
    bench.server.on::<Export>(scanned());
    while bench.server.asked::<Export>().len() < 2 {
        sleep(Duration::from_millis(100)).await;
    }
    let begin = Instant::now();
    bench.server.update(enums::Update::LoginToken);
    open.send(()).unwrap();
    bench.app.until(is_connected).await;
    assert!(begin.elapsed() < Duration::from_secs(1));
}

#[tokio::test(start_paused = true)]
async fn a_scan_is_not_lost_with_the_connection() {
    let bench = Bench::new();
    bench.start().await;
    bench.server.reply::<Export>(Reply::Now(Err(InvocationError::Dropped("gone"))));
    bench.server.on::<Export>(scanned());
    let begin = Instant::now();
    bench.server.push(UpdatesLike::ConnectionClosed);
    bench.app.until(is_connected).await;
    assert!(begin.elapsed() < Duration::from_secs(10), "it waited for the next renewal");
}

#[tokio::test(start_paused = true)]
async fn a_scan_with_two_step_verification_asks_for_the_password() {
    let bench = Bench::new();
    bench.start().await;
    bench.server.fail::<Export>(401, "SESSION_PASSWORD_NEEDED");
    bench.server.on::<functions::account::GetPassword>(password(1));
    bench.server.update(enums::Update::LoginToken);
    let asks = Event::Login(LoginStep::Password { hint: "pet".into(), wrong: false });
    bench.app.until(|seen| seen.last() == Some(&asks)).await;
    // No more codes meanwhile.
    sleep(Duration::from_secs(600)).await;
    assert_eq!(bench.app.seen(), [usual_code(), asks]);
    bench.server.on::<functions::auth::CheckPassword>(signed_in());
    bench.engine.submit_password(&bench.id, "right").await.unwrap();
    bench.app.until(is_connected).await;
}

#[tokio::test(start_paused = true)]
async fn an_accepted_login_moves_to_its_datacenter() {
    let bench = Bench::new();
    bench.start().await;
    bench.server.on::<Export>(moved(4));
    // The accepted login must survive a failure on the way.
    bench.server.reply::<Import>(Reply::Now(Err(InvocationError::Dropped("gone"))));
    bench.server.on::<Import>(scanned());
    bench.server.update(enums::Update::LoginToken);
    bench.app.until(is_connected).await;
    let asked = bench.server.asked::<Import>();
    assert_eq!(asked.iter().map(|(dc, asked)| (*dc, &asked.token[..])).collect::<Vec<_>>(), [(4, &b"accepted"[..]); 2]);
    assert_eq!((bench.server.asked::<Export>().len(), lock(&bench.server.hung_up).clone()), (2, vec![2]));
    bench.engine.stop(&bench.id).await;
    assert_eq!(bench.storage().home_dc_id().unwrap(), 4);
}

#[tokio::test(start_paused = true)]
async fn moving_can_also_end_at_the_password() {
    let bench = Bench::new();
    bench.start().await;
    bench.server.on::<Export>(moved(4));
    bench.server.fail::<Import>(401, "SESSION_PASSWORD_NEEDED");
    bench.server.on::<functions::account::GetPassword>(password(1));
    bench.server.update(enums::Update::LoginToken);
    bench.app.until(|seen| matches!(seen.last(), Some(Event::Login(LoginStep::Password { .. })))).await;
    assert_eq!(bench.server.asked::<functions::account::GetPassword>()[0].0, 4);
}

#[tokio::test(start_paused = true)]
async fn codes_run_out_until_they_are_wanted_again() {
    let bench = Bench::new();
    let begin = Instant::now();
    bench.start().await;
    while bench.app.seen().last() != Some(&Event::Disconnected) {
        assert!(begin.elapsed() < Duration::from_secs(400));
        sleep(Duration::from_secs(1)).await;
    }
    assert!(begin.elapsed() >= Duration::from_secs(300));
    let shown = codes(&bench.app.seen());
    assert!((10..=13).contains(&shown), "{shown}");
    let asked = bench.server.asked::<Export>().len();
    sleep(Duration::from_secs(3600)).await;
    assert_eq!((bench.server.asked::<Export>().len(), bench.app.seen().len()), (asked, shown + 1));

    bench.engine.use_qr(&bench.id).await.unwrap();
    assert_eq!(bench.app.seen().last(), Some(&usual_code()));
    while bench.app.seen().last() != Some(&Event::Disconnected) {
        sleep(Duration::from_secs(1)).await;
    }
    bench.start().await;
    assert_eq!(bench.app.seen().last(), Some(&usual_code()));
}

#[tokio::test(start_paused = true)]
async fn the_user_can_switch_between_code_and_phone() {
    let bench = Bench::at_phone().await;
    let asked = bench.server.asked::<Export>().len();
    sleep(Duration::from_secs(600)).await;
    assert_eq!(bench.app.seen(), [usual_code(), Event::Login(LoginStep::Phone)], "no codes at the phone number");
    // `start` leaves the user there.
    bench.start().await;
    assert_eq!(bench.server.asked::<Export>().len(), asked);
    bench.server.on::<SendCode>(code_sent());
    bench.engine.submit_phone(&bench.id, "0000000001").await.unwrap();

    bench.engine.use_qr(&bench.id).await.unwrap();
    assert_eq!(bench.app.seen().last(), Some(&usual_code()));
    bench.engine.use_phone(&bench.id).await.unwrap();
    assert_eq!(bench.app.seen().last(), Some(&Event::Login(LoginStep::Phone)));
    bench.server.on::<SendCode>(code_sent());
    bench.engine.submit_phone(&bench.id, "0000000001").await.unwrap();
    bench.server.on::<SignIn>(signed_in());
    bench.engine.submit_code(&bench.id, "1").await.unwrap();
    bench.app.until(is_connected).await;
}

#[tokio::test(start_paused = true)]
async fn a_code_on_its_way_is_not_shown_after_a_switch() {
    let bench = Bench::new();
    let (open, gate) = oneshot::channel();
    bench.server.reply::<Export>(Reply::After(gate, Ok(token(b"late", 30).to_bytes())));
    let starting = {
        let (engine, id) = (bench.engine.clone(), bench.id.clone());
        tokio::spawn(async move { engine.start(&id, keys()).await })
    };
    while bench.server.asked::<Export>().is_empty() {
        sleep(Duration::from_millis(5)).await;
    }
    bench.engine.use_phone(&bench.id).await.unwrap();
    open.send(()).unwrap();
    starting.await.unwrap().unwrap();
    sleep(Duration::from_secs(60)).await;
    assert_eq!(bench.app.seen(), [Event::Login(LoginStep::Phone)]);
}

#[tokio::test(start_paused = true)]
async fn wrong_keys_are_an_error_and_others_can_follow() {
    let bench = Bench::new();
    bench.server.fail::<Export>(400, "API_ID_INVALID");
    assert_eq!(error(bench.engine.start(&bench.id, keys()).await), Some(Error::BadKeys));
    assert_eq!(bench.app.seen(), []);
    let other = ApiKeys { id: 2, hash: "other".into() };
    bench.engine.start(&bench.id, other).await.unwrap();
    assert_eq!(bench.app.seen(), [usual_code()]);
    assert_eq!(bench.server.asked::<Export>()[1].1.api_id, 2);
}

#[tokio::test(start_paused = true)]
async fn codes_wait_for_the_connection() {
    let bench = Bench::new();
    for _ in 0..3 {
        bench.server.reply::<Export>(Reply::Now(Err(InvocationError::Dropped("gone"))));
    }
    let begin = Instant::now();
    bench.start().await;
    assert_eq!(bench.app.seen(), []);
    bench.app.until(|seen| *seen == [usual_code()]).await.len();
    assert!(begin.elapsed() >= Duration::from_secs(15));
    // Stopping needs no patience.
    let begin = Instant::now();
    bench.engine.stop(&bench.id).await;
    assert!(begin.elapsed() < Duration::from_secs(1));
    assert_eq!(bench.app.seen(), [usual_code()]);
}

// Chat list

#[tokio::test]
async fn the_chat_list_comes_page_by_page_with_the_archive() {
    let bench = Bench::new();
    bench.storage().sign_in(OWN).unwrap();
    let muted = types::Dialog { notify_settings: settings(Some(i32::MAX)), ..dialog(user_peer(1), 7, 2) };
    let mine = types::Message { out: true, ..text(8, channel_peer(4), "mine") };
    let club = types::Dialog { read_outbox_max_id: 8, pts: Some(40), ..dialog(channel_peer(4), 8, 0) };
    let first = types::messages::DialogsSlice {
        count: 3,
        dialogs: vec![muted.into(), club.into()],
        messages: vec![text(7, user_peer(1), "hi").into(), mine.into()],
        chats: vec![channel(4, "Club", false).into()],
        users: vec![user(1, "Ann").into(), user(OWN, "Me").into()],
    };
    bench.server.on::<functions::messages::GetDialogs>(first.into());
    let empty = types::messages::DialogsSlice { count: 3, dialogs: vec![], messages: vec![], chats: vec![], users: vec![] };
    bench.server.on::<functions::messages::GetDialogs>(empty.into());
    let marked = types::Dialog { unread_mark: true, ..dialog(channel_peer(3), 9, 0) };
    let post = types::Message { post: true, ..text(9, channel_peer(3), "post") };
    let archived = dialogs(vec![marked], vec![post], vec![], vec![channel(3, "News", true).into()]);
    bench.server.on::<functions::messages::GetDialogs>(archived);
    bench.start().await;
    let unread = |address, unread| Event::ChatUnread { chat: chat(address), unread };
    let seen = bench.app.until(|seen| seen.contains(&unread("3@channel.tg", 1))).await;

    let named = |address, name: &str| Event::ChatName { chat: chat(address), name: name.into() };
    assert!(matches!(seen[0], Event::Connected { .. }));
    assert!(seen.contains(&named("1@user.tg", "Ann")) && seen.contains(&named("4@group.tg", "Club")));
    assert!(seen.contains(&named("3@channel.tg", "News")));
    assert!(seen.contains(&unread("1@user.tg", 2)));
    assert!(seen.contains(&Event::ChatMuted { chat: chat("1@user.tg"), until: Some(i64::MAX) }));
    let old: Vec<Message> = seen.iter().filter_map(|event| match event {
        Event::History(messages) => Some(messages.clone()),
        _ => None,
    }).flatten().collect();
    assert_eq!(old.iter().map(|message| message.body.as_str()).collect::<Vec<_>>(), ["hi", "mine", "post"]);
    assert_eq!((old[1].delivery, old[2].sender.as_str()), (Delivery::Read, "3@channel.tg"));
    assert!(bench.app.messages().is_empty(), "old messages must not notify");

    let asked = bench.server.asked::<functions::messages::GetDialogs>();
    let places: Vec<_> = asked.iter().map(|(_, asked)| (asked.folder_id, asked.offset_id, asked.exclude_pinned)).collect();
    assert_eq!(places, [(Some(0), 0, false), (Some(0), 8, true), (Some(1), 0, false)]);
    assert!(bench.server.asked::<GetHistory>().is_empty(), "no history until a chat is opened");

    // The next start does not fetch it again.
    bench.engine.stop(&bench.id).await;
    let storage = bench.storage();
    assert!(storage.is_listed().unwrap());
    assert_eq!(storage.state().unwrap().channels[0].pts, 40);
}

// Sending

#[tokio::test]
async fn own_message_is_pending_then_renumbered_then_sent() {
    let bench = Bench::ready().await;
    bench.accept(50);
    let first = bench.send("1@user.tg", "hello").await;
    assert!(first.id.starts_with('r') && first.delivery == Delivery::Pending && first.sender == "10@user.tg");
    let expected = [
        Event::Message(first.clone()),
        Event::Renumbered { target: first.key(), id: "50".into() },
        Event::Delivery { chat: chat("1@user.tg"), ids: vec!["50".into()], delivery: Delivery::Sent },
    ];
    assert_eq!(bench.app.seen(), expected);
    let asked = &bench.server.asked::<SendMessage>()[0].1;
    assert_eq!((format!("r{}", asked.random_id), asked.message.as_str()), (first.id.clone(), "hello"));

    // The same message as an update, twice, is not shown again.
    bench.server.message(types::Message { out: true, ..text(50, user_peer(1), "hello") }, 2);
    bench.server.update(types::UpdateMessageId { id: 50, random_id: asked.random_id });
    bench.server.message(text(51, user_peer(1), "next"), 3);
    bench.app.message("next").await;
    assert_eq!(bench.app.seen().len(), 4);

    // The first id is gone for good, also when the caller read its list a moment too early.
    bench.engine.resend(&bench.id, vec![first.clone()]).await.unwrap();
    assert_eq!((bench.app.seen().len(), bench.server.asked::<SendMessage>().len()), (4, 1));
}

#[tokio::test]
async fn an_update_may_confirm_before_the_answer() {
    let bench = Bench::ready().await;
    let (open, gate) = oneshot::channel();
    bench.server.reply::<SendMessage>(Reply::After(gate, Ok(sent(50).to_bytes())));
    let sending = {
        let (engine, id) = (bench.engine.clone(), bench.id.clone());
        tokio::spawn(async move { engine.send_text(&id, &chat("4@group.tg"), "hello", None).await })
    };
    bench.app.message("hello").await;
    while bench.server.asked::<SendMessage>().is_empty() {
        sleep(Duration::from_millis(5)).await;
    }
    let random_id = bench.server.asked::<SendMessage>()[0].1.random_id;
    let echo = types::Message { out: true, from_id: Some(user_peer(OWN)), ..text(50, channel_peer(4), "hello") };
    // The message comes before its number, which must not matter.
    let echo = types::UpdateNewChannelMessage { message: echo.into(), pts: 9, pts_count: 1 };
    let number = types::UpdateMessageId { id: 50, random_id };
    bench.server.push(UpdatesLike::Updates(updates(vec![echo.into(), number.into()])));
    bench.app.until(|seen| seen.len() == 3).await;
    open.send(()).unwrap();
    let first = sending.await.unwrap().unwrap();
    let seen = bench.app.seen();
    assert_eq!(seen.len(), 3, "each step is reported once");
    assert!(matches!(&seen[1], Event::Renumbered { target, id } if target.id == first && id == "50"));
    assert!(matches!(&seen[2], Event::Delivery { ids, delivery: Delivery::Sent, .. } if ids[..] == ["50"]));
}

#[tokio::test]
async fn a_known_final_id_replaces_the_first_one_everywhere() {
    let bench = Bench::ready().await;
    bench.accept(50);
    // As the user still sees it: with the first id.
    let first = bench.send("1@user.tg", "hello").await;
    let last = key("1@user.tg", "10@user.tg", "50");
    bench.app.forget();

    bench.accept(51);
    let ann = chat("1@user.tg");
    bench.engine.send_text(&bench.id, &ann, "reply", Some(&first)).await.unwrap();
    assert_eq!(bench.app.messages()[0].quote.as_ref().unwrap().id, "50");
    let asked = bench.server.asked::<SendMessage>().pop().unwrap().1;
    assert!(matches!(asked.reply_to, Some(enums::InputReplyTo::Message(reply)) if reply.reply_to_msg_id == 50));

    bench.server.on::<functions::messages::SendReaction>(updates(vec![]));
    bench.engine.react(&bench.id, &first, Some("A")).await.unwrap();
    assert!(matches!(bench.app.seen().last(), Some(Event::Reaction { target, from_me: true, .. }) if *target == last));
    assert_eq!(bench.server.asked::<functions::messages::SendReaction>()[0].1.msg_id, 50);

    bench.server.on::<functions::messages::EditMessage>(updates(vec![]));
    bench.engine.edit(&bench.id, &first, "better").await.unwrap();
    assert!(matches!(bench.app.seen().last(), Some(Event::Edited { target, body, .. }) if *target == last && body == "better"));
    assert_eq!(bench.server.asked::<functions::messages::EditMessage>()[0].1.id, 50);

    let gone = types::messages::AffectedMessages { pts: 2, pts_count: 1 };
    bench.server.on::<functions::messages::DeleteMessages>(gone.into());
    bench.engine.delete(&bench.id, &first).await.unwrap();
    assert_eq!(bench.app.seen().last(), Some(&Event::Deleted { target: last }));
    let asked = bench.server.asked::<functions::messages::DeleteMessages>().pop().unwrap().1;
    assert_eq!((asked.id, asked.revoke), (vec![50], true));
}

#[tokio::test]
async fn a_message_without_a_final_id_cannot_be_changed() {
    let bench = Bench::ready().await;
    bench.server.reply::<SendMessage>(Reply::Now(Err(InvocationError::Dropped("gone"))));
    let first = bench.send("1@user.tg", "hello").await;
    assert_eq!(bench.app.seen(), [Event::Message(first.clone())], "it stays pending");
    assert!(bench.engine.react(&bench.id, &first, Some("A")).await.is_err());
    assert!(bench.engine.edit(&bench.id, &first, "x").await.is_err());
    assert!(bench.engine.delete(&bench.id, &first).await.is_err());
    // The next try uses the same number, so the server can drop a second copy.
    bench.accept(50);
    bench.engine.resend(&bench.id, vec![first.clone()]).await.unwrap();
    let asked = bench.server.asked::<SendMessage>();
    assert_eq!((asked.len(), asked[0].1.random_id), (2, asked[1].1.random_id));
    assert_eq!(bench.app.seen()[1], Event::Renumbered { target: first.key(), id: "50".into() });
}

#[tokio::test]
async fn a_message_that_arrived_before_is_found_again() {
    let bench = Bench::ready().await;
    bench.server.reply::<SendMessage>(Reply::Now(Err(InvocationError::Dropped("gone"))));
    let first = bench.send("1@user.tg", "hello").await;
    bench.server.fail::<SendMessage>(500, "RANDOM_ID_DUPLICATE");
    let date = first.timestamp as i32;
    let old = types::Message { out: true, date: date - 3600, ..text(40, user_peer(1), "hello") };
    let theirs = types::Message { date, ..text(51, user_peer(1), "hello") };
    let mine = types::Message { out: true, date, ..text(50, user_peer(1), "hello") };
    bench.server.on::<GetHistory>(page(vec![theirs, mine, old]));
    bench.engine.resend(&bench.id, vec![first.clone()]).await.unwrap();
    assert_eq!(bench.app.seen()[1], Event::Renumbered { target: first.key(), id: "50".into() });
}

#[tokio::test]
async fn a_flood_wait_is_obeyed_in_order() {
    let bench = Bench::ready().await;
    bench.server.fail::<SendMessage>(420, "FLOOD_WAIT_1");
    bench.send("1@user.tg", "one").await;
    bench.send("1@user.tg", "two").await;
    assert_eq!(bench.server.asked::<SendMessage>().len(), 1);
    bench.accept(50);
    bench.accept(51);
    let seen = bench.app.until(|seen| seen.iter().filter(|event| matches!(event, Event::Renumbered { .. })).count() == 2).await;
    let asked = bench.server.asked::<SendMessage>();
    assert_eq!(asked.iter().map(|(_, asked)| asked.message.as_str()).collect::<Vec<_>>(), ["one", "one", "two"]);
    assert!(!seen.iter().any(|event| matches!(event, Event::Delivery { delivery: Delivery::Failed, .. })));
}

#[tokio::test]
async fn a_refused_message_fails() {
    let bench = Bench::ready().await;
    bench.server.fail::<SendMessage>(403, "CHAT_WRITE_FORBIDDEN");
    let first = bench.send("4@group.tg", "hello").await;
    let failed = Event::Delivery { chat: first.chat.clone(), ids: vec![first.id.clone()], delivery: Delivery::Failed };
    assert_eq!(bench.app.seen(), [Event::Message(first), failed]);
}

#[tokio::test]
async fn a_channel_post_is_from_the_channel_also_as_a_target() {
    let bench = Bench::ready().await;
    bench.accept(31);
    let mine = bench.send("3@channel.tg", "news").await;
    assert_eq!((mine.sender.as_str(), mine.from_me), ("3@channel.tg", true));
    let target = key("3@channel.tg", "3@channel.tg", "31");
    bench.app.forget();

    bench.server.on::<functions::messages::EditMessage>(updates(vec![]));
    bench.engine.edit(&bench.id, &mine, "better").await.unwrap();
    // Somebody reacts, then it is deleted elsewhere.
    let reactions = reaction_list(&[(1, "A", 5)]).into();
    let peer = channel_peer(3);
    bench.server.update(types::UpdateMessageReactions { peer, msg_id: 31, top_msg_id: None, saved_peer_id: None, reactions });
    bench.server.update(types::UpdateDeleteChannelMessages { channel_id: 3, messages: vec![31], pts: 31, pts_count: 1 });
    let seen = bench.app.until(|seen| seen.len() == 3).await;
    assert!(matches!(&seen[0], Event::Edited { target: edited, .. } if *edited == target));
    assert!(matches!(&seen[1], Event::Reaction { target: to, sender, .. } if *to == target && sender == "1@user.tg"));
    assert_eq!(seen[2], Event::Deleted { target });
}

// Updates

#[tokio::test]
async fn changes_of_other_people_arrive() {
    let bench = Bench::ready().await;
    bench.server.message(text(20, user_peer(1), "helo"), 2);
    let first = bench.app.message("helo").await;
    assert_eq!((first.sender_name.as_deref(), first.delivery), (Some("Ann"), Delivery::Delivered));
    bench.app.forget();

    let edited = types::Message { edit_date: Some(3000), ..text(20, user_peer(1), "hello") };
    bench.server.update(types::UpdateEditMessage { message: edited.into(), pts: 3, pts_count: 1 });
    let react = |list: &[(i64, &str, i32)]| types::UpdateMessageReactions {
        peer: user_peer(1),
        msg_id: 20,
        top_msg_id: None,
        saved_peer_id: None,
        reactions: reaction_list(list).into(),
    };
    bench.server.update(react(&[(1, "A", 5)]));
    bench.server.update(react(&[(1, "A", 5)]));
    bench.server.update(react(&[]));
    bench.server.update(types::UpdateUserName {
        user_id: 1,
        first_name: "Anna".into(),
        last_name: String::new(),
        usernames: vec![],
    });
    let peer = types::NotifyPeer { peer: user_peer(1) }.into();
    bench.server.update(types::UpdateNotifySettings { peer, notify_settings: settings(Some(99)) });
    let (peer, notify_settings) = (enums::NotifyPeer::NotifyChats, settings(Some(77)));
    bench.server.update(types::UpdateNotifySettings { peer, notify_settings });
    let read = types::UpdateReadHistoryInbox {
        folder_id: None,
        peer: user_peer(1),
        top_msg_id: None,
        max_id: 20,
        still_unread_count: 0,
        pts: 4,
        pts_count: 1,
    };
    bench.server.update(read);
    let ann = chat("1@user.tg");
    let seen = bench.app.until(|seen| seen.contains(&Event::ChatUnread { chat: ann.clone(), unread: 0 })).await;

    let target = first.key();
    assert_eq!(seen[0], Event::Edited { target: target.clone(), body: "hello".into(), timestamp: 3_000_000 });
    let Event::Reaction { emoji, timestamp: made, sender_name, .. } = &seen[1] else { panic!("{:?}", seen[1]) };
    assert_eq!((emoji.as_deref(), *made, sender_name.as_deref()), (Some("A"), 5000, Some("Ann")));
    let Event::Reaction { target: from, emoji: None, timestamp: gone, .. } = &seen[2] else { panic!("{:?}", seen[2]) };
    assert!(*from == target && gone > made, "taking back must be newer");
    assert_eq!(seen[3], Event::ChatName { chat: ann.clone(), name: "Anna".into() });
    assert_eq!(seen[4], Event::ChatMuted { chat: ann, until: Some(99) });
    let muted: Vec<_> = seen[5..seen.len() - 1].to_vec();
    assert_eq!(muted.len(), 2, "both groups follow the setting for groups");
    assert!(muted.contains(&Event::ChatMuted { chat: chat("2@group.tg"), until: Some(77) }));
}

#[tokio::test]
async fn read_marks_name_the_messages_that_were_read() {
    let bench = Bench::ready().await;
    for (id, text) in [(50, "one"), (51, "two"), (52, "three")] {
        bench.accept(id);
        bench.send("1@user.tg", text).await;
    }
    bench.app.forget();
    bench.server.update(types::UpdateReadHistoryOutbox { peer: user_peer(1), max_id: 51, pts: 2, pts_count: 1 });
    let seen = bench.app.until(|seen| !seen.is_empty()).await;
    let ids = vec!["50".to_owned(), "51".to_owned()];
    assert_eq!(seen, [Event::Delivery { chat: chat("1@user.tg"), ids, delivery: Delivery::Read }]);
}

#[tokio::test]
async fn a_new_chat_is_named_and_a_new_picture_is_reported() {
    let bench = Bench::ready().await;
    let news = types::UpdateNewMessage { message: text(20, user_peer(5), "hi").into(), pts: 2, pts_count: 1 };
    let photo = types::UserProfilePhoto { has_video: false, personal: false, photo_id: 9, stripped_thumb: None, dc_id: 2 };
    let ann = types::User { photo: Some(photo.into()), ..user(1, "Ann") };
    let all = types::Updates {
        updates: vec![news.into()],
        users: vec![user(5, "Eve").into(), ann.into()],
        chats: vec![],
        date: 0,
        seq: 0,
    };
    bench.server.push(UpdatesLike::Updates(all.into()));
    bench.app.message("hi").await;
    let seen = bench.app.seen();
    assert_eq!(seen[0], Event::AvatarChanged { jid: "1@user.tg".into() });
    assert_eq!(seen[1], Event::ChatName { chat: chat("5@user.tg"), name: "Eve".into() });
    assert!(is_text(&seen[2], "hi"));
}

#[tokio::test]
async fn a_deletion_without_a_chat_spares_channels_and_supergroups() {
    let bench = Bench::ready().await;
    let direct = key("1@user.tg", "1@user.tg", "20");
    let basic = key("2@group.tg", "1@user.tg", "21");
    let kept = [
        key("3@channel.tg", "3@channel.tg", "20"),
        key("4@group.tg", "1@user.tg", "20"),
        key("4@group.tg", "1@user.tg", "21"),
    ];
    let all = [&kept[..], &[direct.clone(), basic.clone()]].concat();
    lock(&bench.app.stored).extend(all);
    bench.server.update(types::UpdateDeleteMessages { messages: vec![20, 21], pts: 3, pts_count: 2 });
    bench.server.message(text(22, user_peer(1), "after"), 4);
    let seen = bench.app.until(|seen| seen.len() == 3).await;
    let gone: Vec<_> = seen.iter().filter(|event| matches!(event, Event::Deleted { .. })).collect();
    assert_eq!(gone, [&Event::Deleted { target: direct }, &Event::Deleted { target: basic }]);
}

#[tokio::test]
async fn a_deletion_in_a_supergroup_spares_other_chats() {
    let bench = Bench::ready().await;
    let there = key("4@group.tg", "1@user.tg", "20");
    lock(&bench.app.stored).extend([key("1@user.tg", "1@user.tg", "20"), there.clone()]);
    bench.server.update(types::UpdateDeleteChannelMessages { channel_id: 4, messages: vec![20], pts: 9, pts_count: 1 });
    bench.server.message(text(22, user_peer(1), "after"), 2);
    let seen = bench.app.until(|seen| seen.len() == 2).await;
    assert!(seen.contains(&Event::Deleted { target: there }));
}

#[tokio::test]
async fn a_large_deletion_keeps_its_order_and_lets_messages_through() {
    let bench = Bench::ready().await;
    bench.app.slow_lookup.store(true, SeqCst);
    let ids: Vec<i32> = (100..400).collect();
    lock(&bench.app.stored).extend(ids.iter().map(|id| key("1@user.tg", "1@user.tg", &id.to_string())));
    bench.server.update(types::UpdateDeleteMessages { messages: ids.clone(), pts: 301, pts_count: 300 });
    bench.server.message(text(500, user_peer(1), "after"), 302);
    bench.app.message("after").await;
    let before = bench.app.seen().len();
    assert!(before < 100, "the message waited for {before} deletions");
    // Until all are stored, a crash must bring them again.
    assert_eq!(bench.account().await.storage.state().unwrap().pts, 1);
    let seen = bench.app.until(|seen| seen.len() == 301).await;
    let gone: Vec<String> = seen.into_iter().filter_map(|event| match event {
        Event::Deleted { target } => Some(target.id),
        _ => None,
    }).collect();
    assert_eq!(gone, ids.iter().map(i32::to_string).collect::<Vec<_>>());
    let account = bench.account().await;
    while account.storage.state().unwrap().pts != 302 {
        sleep(Duration::from_millis(5)).await;
    }
}

// Connection

fn missed(messages: Vec<types::Message>, other_updates: Vec<enums::Update>, pts: i32) -> enums::updates::Difference {
    let new_messages = messages.into_iter().map(Into::into).collect();
    let difference = types::updates::Difference {
        new_messages,
        new_encrypted_messages: vec![],
        other_updates,
        chats: vec![],
        users: vec![],
        state: state(pts),
    };
    difference.into()
}

#[tokio::test]
async fn what_was_missed_comes_after_a_reconnect() {
    let bench = Bench::ready().await;
    bench.server.message(text(20, user_peer(1), "before"), 2);
    bench.app.message("before").await;
    let read = types::UpdateReadHistoryInbox {
        folder_id: None,
        peer: user_peer(1),
        top_msg_id: None,
        max_id: 21,
        still_unread_count: 1,
        pts: 0,
        pts_count: 0,
    };
    let two = vec![text(21, user_peer(1), "read elsewhere"), text(22, user_peer(1), "missed")];
    bench.server.on::<GetDifference>(missed(two, vec![read.into()], 5));
    bench.app.forget();
    bench.server.push(UpdatesLike::ConnectionClosed);
    let seen = bench.app.until(|seen| seen.len() == 5).await;
    assert!(matches!(seen[..2], [Event::Disconnected, Event::Connected { .. }]));
    assert!(matches!(&seen[2], Event::History(messages) if messages[0].body == "read elsewhere"));
    assert!(is_text(&seen[3], "missed"));
    assert_eq!(seen[4], Event::ChatUnread { chat: chat("1@user.tg"), unread: 1 });
    assert_eq!(bench.server.asked::<GetDifference>().pop().unwrap().1.pts, 2);
}

#[tokio::test]
async fn nothing_is_lost_when_the_app_cannot_store() {
    let bench = Bench::ready().await;
    bench.app.broken.store(true, SeqCst);
    bench.server.message(text(20, user_peer(1), "kept"), 2);
    while lock(&bench.server.line).is_some() {
        sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(bench.account().await.storage.state().unwrap().pts, 1);
    bench.server.on::<GetDifference>(missed(vec![text(20, user_peer(1), "kept")], vec![], 2));
    bench.app.broken.store(false, SeqCst);
    bench.app.message("kept").await;
    assert_eq!(bench.server.asked::<GetDifference>().pop().unwrap().1.pts, 1);
}

#[tokio::test]
async fn too_much_missed_brings_the_chat_list_again() {
    let bench = Bench::ready().await;
    bench.server.on::<GetDifference>(types::updates::DifferenceTooLong { pts: 900 }.into());
    let list = dialogs(vec![dialog(user_peer(1), 70, 5)], vec![text(70, user_peer(1), "newest")], vec![user(1, "Ann")], vec![]);
    bench.server.on::<functions::messages::GetDialogs>(list);
    bench.app.forget();
    bench.server.push(UpdatesLike::ConnectionClosed);
    let unread = Event::ChatUnread { chat: chat("1@user.tg"), unread: 5 };
    let seen = bench.app.until(|seen| seen.contains(&unread)).await;
    assert!(seen.iter().any(|event| matches!(event, Event::History(messages) if messages[0].body == "newest")));
}

#[tokio::test]
async fn stop_ends_quietly_and_logout_forgets_the_session() {
    let bench = Bench::ready().await;
    bench.engine.stop(&bench.id).await;
    assert_eq!(bench.app.seen(), []);
    assert!(bench.engine.send_text(&bench.id, &chat("1@user.tg"), "x", None).await.is_err());

    bench.start().await;
    bench.app.until(|seen| seen.len() == 1).await;
    bench.app.forget();
    bench.server.on::<functions::auth::LogOut>(types::auth::LoggedOut { future_auth_token: None }.into());
    bench.engine.logout(&bench.id).await.unwrap();
    assert_eq!(bench.app.seen(), [Event::LoggedOut]);
    let storage = bench.storage();
    assert!(storage.own().is_none() && storage.known(Peer::User(1)).unwrap().is_none());
    drop(storage);
    bench.start().await;
    assert_eq!(bench.app.seen(), [Event::LoggedOut, usual_code()]);
}

#[tokio::test]
async fn logout_offline_changes_nothing_and_without_an_answer_keeps_the_session() {
    let bench = Bench::ready().await;
    bench.account().await.online.store(false, SeqCst);
    assert_eq!(error(bench.engine.logout(&bench.id).await), Some(Error::Offline));
    bench.account().await.online.store(true, SeqCst);
    assert!(bench.engine.logout(&bench.id).await.is_err());
    assert_eq!(bench.app.seen(), [Event::Disconnected]);
    assert_eq!(bench.storage().own(), Some(OWN));
}

#[tokio::test]
async fn a_session_ended_elsewhere_is_reported_once() {
    let bench = Bench::ready().await;
    bench.server.fail::<GetDifference>(401, "SESSION_REVOKED");
    bench.server.push(UpdatesLike::MalformedUpdates);
    bench.app.until(|seen| seen == [Event::LoggedOut]).await;
    bench.start().await;
    assert_eq!(bench.app.seen(), [Event::LoggedOut, usual_code()]);
}

// On request

#[tokio::test]
async fn history_comes_oldest_first_with_its_quotes() {
    let bench = Bench::ready().await;
    let answer = types::Message { reply_to: Some(answer_to(3).into()), ..text(9, user_peer(1), "answer") };
    let service = text(8, user_peer(1), "");
    bench.server.on::<GetHistory>(page(vec![answer, service, text(7, user_peer(1), "old")]));
    bench.server.on::<functions::messages::GetMessages>(page(vec![text(3, user_peer(1), "question")]));
    let ann = chat("1@user.tg");
    assert_eq!(bench.engine.load_history(&bench.id, &ann, Some("10"), 1000).await.unwrap(), 2);
    let asked = &bench.server.asked::<GetHistory>()[0].1;
    assert_eq!((asked.offset_id, asked.limit), (10, 100));
    let seen = bench.app.seen();
    let [Event::History(messages)] = &seen[..] else { panic!("{seen:?}") };
    assert_eq!(messages.iter().map(|message| message.id.as_str()).collect::<Vec<_>>(), ["7", "9"]);
    assert_eq!(messages[1].quote.as_ref().unwrap().body, "question");

    // A page with nothing to show is not the start.
    bench.server.on::<GetHistory>(page(vec![text(6, user_peer(1), "")]));
    bench.server.on::<GetHistory>(page(vec![text(5, user_peer(1), "older")]));
    assert_eq!(bench.engine.load_history(&bench.id, &ann, Some("7"), 50).await.unwrap(), 1);
    bench.server.on::<GetHistory>(page(vec![]));
    assert_eq!(bench.engine.load_history(&bench.id, &ann, Some("5"), 50).await.unwrap(), 0);
}

#[tokio::test]
async fn reading_a_chat_is_told_with_the_newest_message() {
    let bench = Bench::ready().await;
    let unread = |id: &str| Message { id: id.into(), chat: chat("4@group.tg"), ..Message::default() };
    bench.server.on::<functions::channels::ReadHistory>(true);
    let messages = vec![unread("9"), unread("12"), unread("3")];
    bench.engine.mark_read(&bench.id, &chat("4@group.tg"), messages).await.unwrap();
    assert_eq!(bench.server.asked::<functions::channels::ReadHistory>()[0].1.max_id, 12);
    bench.engine.mark_read(&bench.id, &chat("4@group.tg"), vec![]).await.unwrap();
}

#[tokio::test]
async fn pictures_come_from_the_datacenter_that_has_them() {
    let bench = Bench::ready().await;
    assert_eq!(bench.engine.avatar(&bench.id, "1@user.tg", None).await.unwrap(), Avatar::None);
    let ann = Person { peer: Peer::User(1), hash: Some(100), broadcast: false, name: None, photo: Some((9, 4)) };
    bench.account().await.storage.save_person(&ann).unwrap();
    assert_eq!(bench.engine.avatar(&bench.id, "1@user.tg", Some("9")).await.unwrap(), Avatar::Unchanged);
    assert!(bench.server.asked::<functions::upload::GetFile>().is_empty());

    let pass = types::auth::ExportedAuthorization { id: 1, bytes: vec![1] };
    bench.server.on::<functions::auth::ExportAuthorization>(pass.into());
    bench.server.on::<functions::auth::ImportAuthorization>(signed_in());
    let jpeg = vec![0xff, 0xd8, 1];
    let file = |bytes: &[u8]| types::upload::File { r#type: enums::storage::FileType::FileJpeg, mtime: 0, bytes: bytes.to_vec() };
    bench.server.on::<functions::upload::GetFile>(file(&jpeg).into());
    let new = bench.engine.avatar(&bench.id, "1@user.tg", None).await.unwrap();
    assert_eq!(new, Avatar::New { tag: "9".into(), jpeg });
    assert_eq!(bench.server.asked::<functions::auth::ImportAuthorization>()[0].0, 4);
    assert_eq!(bench.server.asked::<functions::upload::GetFile>()[0].0, 4);

    bench.server.on::<functions::upload::GetFile>(file(b"<html>").into());
    assert!(bench.engine.avatar(&bench.id, "1@user.tg", None).await.is_err());
    assert_eq!(bench.server.asked::<functions::auth::ExportAuthorization>().len(), 1);
}

#[tokio::test]
async fn offline_changes_are_errors_but_sending_is_not() {
    let bench = Bench::ready().await;
    bench.account().await.online.store(false, SeqCst);
    let first = bench.send("1@user.tg", "later").await;
    assert_eq!(bench.app.seen(), [Event::Message(first)]);
    let theirs = Message { id: "9".into(), chat: chat("1@user.tg"), sender: "1@user.tg".into(), ..Message::default() };
    assert_eq!(error(bench.engine.react(&bench.id, &theirs, Some("A")).await), Some(Error::Offline));
    assert_eq!(error(bench.engine.mark_read(&bench.id, &theirs.chat, vec![theirs.clone()]).await), Some(Error::Offline));
}
