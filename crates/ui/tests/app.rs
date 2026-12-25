//! Feeds engine events into the joined app, without an engine.

mod headless;

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc::{Receiver, channel},
    },
    time::{Duration, Instant},
};

use app_core::{AccountId, ChatId, Delivery, Event, EventSink, Kind, LoginStep, Message, Quote};
use app_ui::{
    Connection, Service, TelegramStep, Tick,
    app::{Host, Shared, attach, go_to},
};
use headless::App;
use slint::Model;

struct Joined {
    app: App,
    shared: Arc<Shared>,
    jobs: Receiver<Box<dyn FnOnce() + Send>>,
    /// Notifications as "account chat title: body", or "account chat cleared".
    alerts: Receiver<String>,
    _runtime: tokio::runtime::Runtime,
}

impl Joined {
    fn new(root: &Path, in_front: fn() -> bool) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).build().unwrap();
        let (sender, jobs) = channel();
        let (alert, alerts) = channel();
        let mut shared = None;
        let app = App::with(1200, 760, |ui| {
            let host = Host {
                root: root.to_owned(),
                runtime: runtime.handle().clone(),
                post: Box::new(move |job| drop(sender.send(job))),
                in_front,
                notify: Box::new(move |account, chat, text| {
                    let text = text.map_or("cleared".into(), |(title, body)| format!("{title}: {body}"));
                    drop(alert.send(format!("{} {} {text}", account.0, chat.0)));
                }),
                keys: None,
                online: false,
            };
            shared = Some(attach(ui, host).unwrap());
        });
        Self { app, shared: shared.unwrap(), jobs, alerts, _runtime: runtime }
    }

    fn emit(&self, account: &str, event: Event) {
        self.shared.handle(&AccountId(account.into()), event).unwrap();
    }

    /// Runs posted jobs until the condition holds.
    fn until(&self, what: &str, done: impl Fn(&App) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !done(&self.app) {
            assert!(Instant::now() < end, "timed out: {what}");
            self.run();
        }
    }

    fn run(&self) {
        self.jobs.try_iter().for_each(|job| job());
        self.app.settle();
    }

    fn open(&self, chat: &str) {
        self.app.ui.invoke_select_chat(chat.into());
        self.run();
        assert_eq!(self.app.ui.get_selected_chat(), chat);
    }

    /// The next notification that is shown, not cleared.
    fn next_alert(&self) -> String {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            self.run();
            if let Some(alert) = self.alerts.try_iter().find(|a| !a.ends_with("cleared")) {
                return alert;
            }
            assert!(Instant::now() < end, "no notification");
        }
    }

    fn unread(&self, account: usize) -> i32 {
        self.app.ui.get_accounts().row_data(account).unwrap().unread
    }
}

fn accounts(root: &Path, ids: &[&str]) {
    for id in ids {
        std::fs::create_dir_all(root.join("accounts").join(id)).unwrap();
    }
}

fn message(id: &str, chat: &str, timestamp: i64, from_me: bool) -> Message {
    Message {
        id: id.into(),
        chat: ChatId(chat.into()),
        sender: if from_me { "me@x" } else { chat }.into(),
        sender_name: None,
        from_me,
        timestamp,
        body: format!("text {id}"),
        delivery: if from_me { Delivery::Pending } else { Delivery::Read },
        ..Default::default()
    }
}

fn bodies(app: &App) -> Vec<String> {
    app.ui.get_messages().iter().map(|m| m.body.to_string()).collect()
}

#[test]
fn a_message_changes_only_its_own_account() {
    let root = tempfile::tempdir().unwrap();
    // "a10" sorts after "a2", and other folders are not accounts.
    accounts(root.path(), &["a10", "a2", "backup"]);
    let j = Joined::new(root.path(), || true);
    let names: Vec<_> = j.app.ui.get_accounts().iter().map(|a| a.name.to_string()).collect();
    assert_eq!(names, ["2", "10"]);

    j.emit("a10", Event::Message(message("1", "x@x", 100, false)));
    j.until("unread on a10", |_| j.unread(1) == 1);
    assert_eq!(j.unread(0), 0);
    assert_eq!(j.app.ui.get_chats().row_count(), 0);

    j.app.ui.invoke_select_account(1);
    j.until("chats of a10", |app| app.ui.get_chats().row_count() == 1);
}

#[test]
fn open_chat_follows_messages_ticks_and_late_arrivals() {
    let root = tempfile::tempdir().unwrap();
    accounts(root.path(), &["a1"]);
    let j = Joined::new(root.path(), || true);
    j.emit("a1", Event::Message(message("1", "x@x", 100, false)));
    j.until("chat", |app| app.ui.get_chats().row_count() == 1);
    j.open("x@x");
    j.until("read once seen", |_| j.unread(0) == 0);

    j.emit("a1", Event::Message(message("3", "x@x", 300, true)));
    j.emit("a1", Event::Message(message("other", "y@x", 310, false)));
    j.emit("a1", Event::Message(message("2", "x@x", 200, false)));
    j.emit("a1", Event::Delivery { chat: ChatId("x@x".into()), ids: vec!["3".into()], delivery: Delivery::Sent });
    j.until("all three", |app| bodies(app) == ["text 1", "text 2", "text 3"]);
    j.until("tick", |app| app.ui.get_messages().row_data(2).unwrap().tick == Tick::Sent);
    j.until("only y is unread", |_| j.unread(0) == 1);
}

#[test]
fn nothing_is_marked_read_while_the_window_is_behind() {
    static IN_FRONT: AtomicBool = AtomicBool::new(false);
    let root = tempfile::tempdir().unwrap();
    accounts(root.path(), &["a1"]);
    let j = Joined::new(root.path(), || IN_FRONT.load(SeqCst));
    j.emit("a1", Event::Message(message("1", "x@x", 100, false)));
    j.until("chat", |app| app.ui.get_chats().row_count() == 1);
    j.open("x@x");
    j.emit("a1", Event::Message(message("2", "x@x", 200, false)));
    j.until("both unread", |_| j.unread(0) == 2);
    let end = Instant::now() + Duration::from_millis(1_300);
    while Instant::now() < end {
        j.run();
    }
    assert_eq!(j.unread(0), 2);
    IN_FRONT.store(true, SeqCst);
    j.until("read after coming to the front", |_| j.unread(0) == 0);
}

#[test]
fn logout_shows_the_qr_and_keeps_chats() {
    let root = tempfile::tempdir().unwrap();
    accounts(root.path(), &["a1"]);
    let j = Joined::new(root.path(), || true);
    j.emit("a1", Event::Connected { own_jid: "me@x".into() });
    j.emit("a1", Event::Message(message("1", "x@x", 100, false)));
    j.until("chat", |app| app.ui.get_chats().row_count() == 1);
    assert_eq!(j.app.ui.get_connection(), Connection::Connected);
    j.open("x@x");

    j.emit("a1", Event::LoggedOut);
    j.emit("a1", Event::Qr("code".into()));
    j.until("QR", |app| app.ui.get_qr().size().width > 0);
    assert_eq!(j.app.ui.get_connection(), Connection::LoggedOut);
    assert_eq!(j.app.ui.get_selected_chat(), "");
    assert_eq!(j.app.ui.get_chats().row_count(), 1);
}

#[test]
fn the_chosen_theme_is_there_after_the_next_start() {
    let root = tempfile::tempdir().unwrap();
    for dark in [true, false] {
        let path = root.path().to_owned();
        std::thread::spawn(move || Joined::new(&path, || true).app.ui.invoke_dark_chosen(dark)).join().unwrap();
        let path = root.path().to_owned();
        let seen = std::thread::spawn(move || Joined::new(&path, || true).app.ui.get_dark()).join().unwrap();
        assert_eq!(seen, dark);
    }
}

#[test]
fn accounts_show_their_stored_picture_before_they_connect() {
    let root = tempfile::tempdir().unwrap();
    accounts(root.path(), &["a1", "a2"]);
    let own = root.path().join("accounts/a2/own");
    std::fs::create_dir_all(&own).unwrap();
    let mut file = b"tag\n".to_vec();
    let picture = image::RgbImage::from_pixel(64, 64, image::Rgb([200, 30, 30]));
    picture.write_with_encoder(image::codecs::jpeg::JpegEncoder::new(&mut file)).unwrap();
    std::fs::write(own.join("6d65"), file).unwrap(); // "me" in hex

    let j = Joined::new(root.path(), || true);
    let widths = || -> Vec<_> { j.app.ui.get_accounts().iter().map(|a| a.picture.size().width).collect() };
    assert_eq!(widths(), [0, 98]);
    // A failed request keeps it.
    j.emit("a2", Event::Connected { own_jid: "me@x".into() });
    j.run();
    std::thread::sleep(Duration::from_millis(400));
    j.run();
    j.run();
    assert_eq!(widths(), [0, 98]);
}

#[test]
fn first_run_offers_one_account_and_adds_no_second_unused_one() {
    let root = tempfile::tempdir().unwrap();
    let j = Joined::new(root.path(), || true);
    assert_eq!(j.app.ui.get_accounts().row_count(), 1);
    assert_eq!(j.app.ui.get_connection(), Connection::LoggedOut);
    j.app.ui.invoke_add_account();
    assert_eq!(j.app.ui.get_accounts().row_count(), 1);

    j.emit("a1", Event::Connected { own_jid: "me@x".into() });
    j.run();
    j.app.ui.invoke_add_account();
    assert_eq!(j.app.ui.get_accounts().row_count(), 2);
    assert_eq!(j.app.ui.get_selected_account(), 1);
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

#[test]
fn notifies_unless_the_chat_is_before_the_users_eyes() {
    static IN_FRONT: AtomicBool = AtomicBool::new(true);
    let root = tempfile::tempdir().unwrap();
    accounts(root.path(), &["a1", "a2"]);
    let j = Joined::new(root.path(), || IN_FRONT.load(SeqCst));
    j.emit("a1", Event::ChatName { chat: ChatId("x@x".into()), name: "Rahim".into() });
    j.emit("a1", Event::Message(message("1", "x@x", now(), false)));
    assert_eq!(j.next_alert(), "a1 x@x Rahim: text 1");

    j.open("x@x");
    j.until("read", |_| j.unread(0) == 0);
    assert!(j.alerts.try_iter().any(|a| a == "a1 x@x cleared"));

    // Quiet: seen, repeated, own, muted, old. The other account's message comes after them all.
    j.emit("a1", Event::Message(message("2", "x@x", now(), false)));
    j.emit("a1", Event::Message(message("1", "x@x", now(), false)));
    j.emit("a1", Event::Message(message("3", "y@x", now(), true)));
    j.emit("a1", Event::ChatMuted { chat: ChatId("z@x".into()), until: Some(i64::MAX) });
    j.emit("a1", Event::Message(message("4", "z@x", now(), false)));
    j.emit("a1", Event::Message(message("5", "y@x", now() - 3600, false)));
    j.emit("a2", Event::Message(message("6", "x@x", now(), false)));
    assert!(j.next_alert().starts_with("a2 x@x"));

    IN_FRONT.store(false, SeqCst);
    j.emit("a1", Event::Message(message("7", "x@x", now(), false)));
    assert_eq!(j.next_alert(), "a1 x@x Rahim: text 7");
}

#[test]
fn a_clicked_notification_opens_its_account_and_chat() {
    let root = tempfile::tempdir().unwrap();
    accounts(root.path(), &["a1", "a2"]);
    let j = Joined::new(root.path(), || true);
    j.emit("a2", Event::Message(message("1", "x@x", 100, false)));
    j.run();
    go_to(&AccountId("a2".into()), &ChatId("x@x".into()));
    assert_eq!(j.app.ui.get_selected_account(), 1);
    assert_eq!(j.app.ui.get_selected_chat(), "x@x");
    assert_eq!(bodies(&j.app), ["text 1"]);
}

#[test]
fn open_chat_shows_reactions_edits_and_deletions_live() {
    let root = tempfile::tempdir().unwrap();
    accounts(root.path(), &["a1"]);
    let j = Joined::new(root.path(), || true);
    let (first, second) = (message("1", "x@x", 100, false), message("2", "x@x", 200, false));
    j.emit("a1", Event::Message(first.clone()));
    j.emit("a1", Event::Message(second.clone()));
    j.until("chat", |app| app.ui.get_chats().row_count() == 1);
    j.open("x@x");

    j.emit("a1", Event::Edited { target: first.key(), body: "changed".into(), timestamp: 1 });
    j.emit("a1", Event::Deleted { target: second.key() });
    j.emit(
        "a1",
        Event::Reaction {
            target: first.key(),
            sender: "me@x".into(),
            sender_name: None,
            from_me: true,
            emoji: Some("👍".into()),
            timestamp: 2,
        },
    );
    j.until("all changes", |app| {
        let rows: Vec<_> = app.ui.get_messages().iter().collect();
        rows[0].body == "changed" && rows[0].edited && rows[0].own_reaction == "👍" && rows[1].deleted
    });
}

#[test]
fn a_moved_chat_stays_open_with_its_draft_and_messages() {
    let root = tempfile::tempdir().unwrap();
    accounts(root.path(), &["a1"]);
    let j = Joined::new(root.path(), || true);
    j.emit("a1", Event::Message(message("1", "7@lid", 100, false)));
    j.until("chat", |app| app.ui.get_chats().row_count() == 1);
    j.open("7@lid");
    j.app.ui.set_draft("half a thought".into());
    j.emit("a1", Event::ChatMoved { from: ChatId("7@lid".into()), to: ChatId("88@x".into()) });
    j.until("the new address", |app| app.ui.get_selected_chat() == "88@x");
    assert_eq!(j.app.ui.get_draft(), "half a thought");
    j.emit("a1", Event::Message(message("2", "88@x", 200, false)));
    j.until("both", |app| bodies(app) == ["text 1", "text 2"]);
}

#[test]
fn quotes_name_their_author_and_failed_changes_are_reported() {
    let root = tempfile::tempdir().unwrap();
    accounts(root.path(), &["a1"]);
    let j = Joined::new(root.path(), || true);
    j.emit("a1", Event::ChatName { chat: ChatId("s@x".into()), name: "Sadia".into() });
    let quote = Quote { id: "0".into(), sender: "s@x".into(), body: "old".into(), ..Default::default() };
    let photo = Message { quote: Some(quote), kind: Kind::Photo, ..message("1", "g@g.us", now(), true) };
    j.emit("a1", Event::Message(photo.clone()));
    j.until("chat", |app| app.ui.get_chats().row_count() == 1);
    j.open("g@g.us");
    assert_eq!(j.app.ui.get_messages().row_data(0).unwrap().quote.name, "Sadia");

    let ui = &j.app.ui;
    ui.invoke_edit_message("1".into(), photo.sender.as_str().into(), "new".into());
    assert_eq!(ui.get_notice(), "Only text messages can be edited.");
    ui.invoke_delete_message("1".into(), photo.sender.as_str().into());
    assert_eq!(ui.get_notice(), "Message not deleted. Check your connection.");
}

#[test]
fn telegram_asks_for_its_keys_once_and_then_only_for_a_scan() {
    let root = tempfile::tempdir().unwrap();
    accounts(root.path(), &["t2", "a1"]);
    let hash = "0123456789abcdef0123456789abcdef";
    // Each start of the app needs a thread of its own: Slint allows one window per thread here.
    let start = |check: fn(Joined, &str)| {
        std::thread::scope(|s| s.spawn(|| check(Joined::new(root.path(), || true), hash)).join().unwrap());
    };
    start(|j, hash| {
        let services: Vec<_> = j.app.ui.get_accounts().iter().map(|a| a.service).collect();
        assert_eq!(services, [Service::WhatsApp, Service::Telegram]);

        let ui = &j.app.ui;
        ui.invoke_select_account(1);
        assert_eq!(ui.get_telegram_step(), TelegramStep::ApiKeys);
        ui.invoke_submit_api_keys("12345".into(), "too short".into());
        assert_eq!(ui.get_telegram_step(), TelegramStep::ApiKeys);
        assert_ne!(ui.get_telegram_error(), "");
        ui.invoke_submit_api_keys("12345".into(), hash.into());
        assert_eq!((ui.get_telegram_step(), ui.get_telegram_error().as_str()), (TelegramStep::Qr, ""));
    });
    let file = std::fs::read(root.path().join("telegram.keys")).unwrap();
    assert!(!file.windows(hash.len()).any(|part| part == hash.as_bytes()));

    start(|j, _| {
        j.app.ui.invoke_select_account(1);
        assert_eq!(j.app.ui.get_telegram_step(), TelegramStep::Qr);
    });
}

#[test]
fn telegram_login_follows_the_engine_step_by_step() {
    let root = tempfile::tempdir().unwrap();
    accounts(root.path(), &["t1"]);
    let j = Joined::new(root.path(), || true);
    let ui = &j.app.ui;
    j.emit("t1", Event::Qr("tg://login?token=abc".into()));
    j.until("QR", |app| app.ui.get_qr().size().width > 0);
    assert_eq!(ui.get_telegram_step(), TelegramStep::Qr);

    // The codes ran out; new ones are asked for by themselves while the user looks.
    j.emit("t1", Event::Disconnected);
    j.until("no code", |app| app.ui.get_qr().size().width == 0);
    assert_eq!((ui.get_connection(), ui.get_telegram_step()), (Connection::LoggedOut, TelegramStep::Qr));

    j.emit("t1", Event::Login(LoginStep::Password { hint: "the usual".into(), wrong: false }));
    j.until("password", |app| app.ui.get_telegram_step() == TelegramStep::Password);
    assert_eq!(ui.get_telegram_hint(), "the usual");
    assert_eq!(ui.get_qr().size().width, 0);

    j.emit("t1", Event::Connected { own_jid: "1@user.tg".into() });
    j.until("connected", |app| app.ui.get_connection() == Connection::Connected);
    ui.invoke_add_telegram_account();
    assert_eq!(ui.get_accounts().row_data(1).unwrap().id, "t2");
    ui.invoke_add_account();
    let ids: Vec<_> = ui.get_accounts().iter().map(|a| a.id.to_string()).collect();
    assert_eq!((ids, ui.get_selected_account()), (["a1", "t1", "t2"].map(String::from).to_vec(), 0));
}

#[test]
fn telegram_messages_get_their_final_id_and_channels_are_read_only() {
    let root = tempfile::tempdir().unwrap();
    accounts(root.path(), &["t1"]);
    let j = Joined::new(root.path(), || true);
    let sent = message("r77", "5@user.tg", 100, true);
    j.emit("t1", Event::Message(sent.clone()));
    j.emit("t1", Event::Message(message("9", "6@channel.tg", 90, false)));
    j.until("chats", |app| app.ui.get_chats().row_count() == 2);
    j.open("5@user.tg");
    assert!(!j.app.ui.get_chat_read_only());
    j.emit("t1", Event::Renumbered { target: sent.key(), id: "42".into() });
    j.emit("t1", Event::Message(Message { id: "42".into(), delivery: Delivery::Sent, ..sent }));
    j.until("one message, sent", |app| {
        let rows: Vec<_> = app.ui.get_messages().iter().collect();
        rows.len() == 1 && rows[0].id == "42" && rows[0].tick == Tick::Sent
    });
    j.open("6@channel.tg");
    assert!(j.app.ui.get_chat_read_only());
}
