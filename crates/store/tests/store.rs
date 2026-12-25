use app_core::{Chat, ChatId, Delivery, Event, Message};
use app_store::Store;
use tempfile::TempDir;

const RAHIM: &str = "8801700000001@s.whatsapp.net";
const KARIM: &str = "8801700000002@s.whatsapp.net";
const GROUP: &str = "120363000000000001@g.us";

fn open() -> (TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("accounts/a1/chats.db")).unwrap();
    (dir, store)
}

fn chat(jid: &str) -> ChatId {
    ChatId(jid.into())
}

fn incoming(jid: &str, id: &str, timestamp: i64, body: &str) -> Message {
    Message {
        id: id.into(),
        chat: chat(jid),
        sender: jid.into(),
        sender_name: None,
        from_me: false,
        timestamp,
        body: body.into(),
        delivery: Delivery::Delivered,
        ..Default::default()
    }
}

fn outgoing(jid: &str, id: &str, timestamp: i64, delivery: Delivery) -> Message {
    Message {
        sender: "me@s.whatsapp.net".into(),
        from_me: true,
        delivery,
        ..incoming(jid, id, timestamp, "from me")
    }
}

fn deliver(store: &Store, jid: &str, id: &str, delivery: Delivery) {
    let event = Event::Delivery { chat: chat(jid), ids: vec![id.into()], delivery };
    assert!(!store.apply(&event).unwrap());
}

fn delivery_of(store: &Store, jid: &str, id: &str) -> Delivery {
    let messages = store.messages(&chat(jid), None, 1000).unwrap();
    messages.iter().find(|m| m.id == id).unwrap().delivery
}

fn found(store: &Store, text: &str) -> Vec<String> {
    let chats = store.search_chats(text).unwrap();
    chats.into_iter().map(|c| c.id.0).collect()
}

fn ids(messages: &[Message]) -> Vec<&str> {
    messages.iter().map(|m| m.id.as_str()).collect()
}

#[test]
fn store_is_send_and_sync() {
    fn check<T: Send + Sync>() {}
    check::<Store>();
}

#[test]
fn live_message_round_trips_and_raises_unread() {
    let (_dir, store) = open();
    let mut message = incoming(GROUP, "1", 100, "hello");
    message.sender = RAHIM.into();
    message.sender_name = Some("Rahim".into());
    assert!(store.apply(&Event::Message(message.clone())).unwrap());
    store.apply(&Event::ChatName { chat: chat(GROUP), name: "Family".into() }).unwrap();

    assert_eq!(store.messages(&chat(GROUP), None, 50).unwrap(), [message.clone()]);
    assert_eq!(store.unread_messages(&chat(GROUP)).unwrap(), [message]);
    let expected = Chat {
        id: chat(GROUP),
        name: "Family".into(),
        is_group: true,
        last_body: "hello".into(),
        last_timestamp: 100,
        unread: 1,
        last_delivery: Delivery::Delivered,
        last_sender_name: Some("Rahim".into()),
        ..Default::default()
    };
    assert_eq!(store.chats().unwrap(), [expected]);
}

#[test]
fn duplicate_message_is_stored_and_counted_once() {
    let (_dir, store) = open();
    let event = Event::Message(incoming(RAHIM, "1", 100, "hello"));
    assert!(store.apply(&event).unwrap());
    assert!(!store.apply(&event).unwrap());
    assert_eq!(store.messages(&chat(RAHIM), None, 50).unwrap().len(), 1);
    assert_eq!(store.total_unread().unwrap(), 1);
}

#[test]
fn same_id_from_another_sender_or_chat_is_another_message() {
    let (_dir, store) = open();
    for (jid, sender) in [(GROUP, RAHIM), (GROUP, KARIM), (KARIM, KARIM)] {
        let message = Message { sender: sender.into(), ..incoming(jid, "1", 100, "hello") };
        assert!(store.apply(&Event::Message(message)).unwrap());
    }
    assert_eq!(store.messages(&chat(GROUP), None, 50).unwrap().len(), 2);
    assert_eq!(store.messages(&chat(KARIM), None, 50).unwrap().len(), 1);
}

#[test]
fn own_message_neither_notifies_nor_raises_unread() {
    let (_dir, store) = open();
    assert!(!store.apply(&Event::Message(outgoing(RAHIM, "1", 1, Delivery::Sent))).unwrap());
    assert_eq!(store.total_unread().unwrap(), 0);
}

#[test]
fn history_never_raises_unread() {
    let (_dir, store) = open();
    let old = incoming(RAHIM, "1", 100, "old");
    assert!(!store.apply(&Event::History(vec![old.clone()])).unwrap());
    assert_eq!(store.total_unread().unwrap(), 0);
    // The same message arriving live afterwards is not new either.
    assert!(!store.apply(&Event::Message(old)).unwrap());
    assert_eq!(store.total_unread().unwrap(), 0);
}

#[test]
fn unread_count_from_phone_picks_newest_incoming_messages() {
    let (_dir, store) = open();
    let history = vec![
        incoming(RAHIM, "1", 1, "a"),
        incoming(RAHIM, "2", 2, "b"),
        outgoing(RAHIM, "3", 3, Delivery::Read),
        incoming(RAHIM, "4", 4, "c"),
    ];
    store.apply(&Event::ChatUnread { chat: chat(RAHIM), unread: 2 }).unwrap();
    store.apply(&Event::History(history)).unwrap();
    assert_eq!(ids(&store.unread_messages(&chat(RAHIM)).unwrap()), ["2", "4"]);
    assert_eq!(store.total_unread().unwrap(), 2);

    store.mark_read(&chat(RAHIM)).unwrap();
    assert_eq!(store.total_unread().unwrap(), 0);
    assert!(store.unread_messages(&chat(RAHIM)).unwrap().is_empty());
    store.mark_read(&chat("unknown@s.whatsapp.net")).unwrap();
}

#[test]
fn delivery_only_moves_forward() {
    let (_dir, store) = open();
    store.apply(&Event::Message(outgoing(RAHIM, "1", 1, Delivery::Pending))).unwrap();
    for (event, expected) in [
        (Delivery::Failed, Delivery::Failed),
        (Delivery::Sent, Delivery::Sent),
        (Delivery::Read, Delivery::Read),
        (Delivery::Delivered, Delivery::Read),
        (Delivery::Pending, Delivery::Read),
        (Delivery::Failed, Delivery::Read),
    ] {
        deliver(&store, RAHIM, "1", event);
        assert_eq!(delivery_of(&store, RAHIM, "1"), expected);
    }
}

#[test]
fn repeated_own_message_advances_delivery_but_never_lowers_it() {
    let (_dir, store) = open();
    store.apply(&Event::Message(outgoing(RAHIM, "1", 1, Delivery::Pending))).unwrap();
    store.apply(&Event::History(vec![outgoing(RAHIM, "1", 1, Delivery::Read)])).unwrap();
    assert_eq!(delivery_of(&store, RAHIM, "1"), Delivery::Read);
    store.apply(&Event::Message(outgoing(RAHIM, "1", 1, Delivery::Pending))).unwrap();
    assert_eq!(delivery_of(&store, RAHIM, "1"), Delivery::Read);
}

#[test]
fn receipt_before_its_message_is_kept() {
    let (_dir, store) = open();
    deliver(&store, RAHIM, "1", Delivery::Read);
    deliver(&store, RAHIM, "1", Delivery::Delivered);
    deliver(&store, RAHIM, "never-arrives", Delivery::Read);
    assert!(store.chats().unwrap().is_empty());
    store.apply(&Event::Message(outgoing(RAHIM, "1", 1, Delivery::Sent))).unwrap();
    assert_eq!(delivery_of(&store, RAHIM, "1"), Delivery::Read);
}

#[test]
fn receipt_leaves_incoming_messages_and_other_chats_alone() {
    let (_dir, store) = open();
    store.apply(&Event::Message(incoming(RAHIM, "1", 1, "hi"))).unwrap();
    store.apply(&Event::Message(outgoing(KARIM, "1", 1, Delivery::Sent))).unwrap();
    deliver(&store, RAHIM, "1", Delivery::Read);
    assert_eq!(delivery_of(&store, RAHIM, "1"), Delivery::Delivered);
    assert_eq!(delivery_of(&store, KARIM, "1"), Delivery::Sent);
}

#[test]
fn pending_lists_only_unsent_own_messages_oldest_first() {
    let (_dir, store) = open();
    for message in [
        outgoing(RAHIM, "late", 9, Delivery::Pending),
        outgoing(KARIM, "early", 3, Delivery::Pending),
        outgoing(KARIM, "sent", 1, Delivery::Sent),
        outgoing(KARIM, "failed", 1, Delivery::Failed),
        Message { delivery: Delivery::Pending, ..incoming(KARIM, "theirs", 1, "x") },
    ] {
        store.apply(&Event::Message(message)).unwrap();
    }
    assert_eq!(ids(&store.pending().unwrap()), ["early", "late"]);
}

#[test]
fn older_message_does_not_replace_preview() {
    let (_dir, store) = open();
    store.apply(&Event::Message(incoming(RAHIM, "2", 200, "new"))).unwrap();
    store.apply(&Event::Message(incoming(RAHIM, "1", 100, "old"))).unwrap();
    store.apply(&Event::History(vec![incoming(RAHIM, "0", 50, "oldest")])).unwrap();
    let chats = store.chats().unwrap();
    assert_eq!((chats[0].last_body.as_str(), chats[0].last_timestamp), ("new", 200));
}

#[test]
fn chats_are_newest_first() {
    let (_dir, store) = open();
    store.apply(&Event::Message(incoming(RAHIM, "1", 100, "a"))).unwrap();
    store.apply(&Event::Message(incoming(KARIM, "1", 200, "b"))).unwrap();
    assert_eq!(found(&store, ""), [KARIM, RAHIM]);
    store.apply(&Event::Message(incoming(RAHIM, "2", 300, "c"))).unwrap();
    assert_eq!(found(&store, "  "), [RAHIM, KARIM]);
}

#[test]
fn name_without_messages_does_not_list_a_chat_but_is_remembered() {
    let (_dir, store) = open();
    store.apply(&Event::ChatName { chat: chat(RAHIM), name: "Rahim".into() }).unwrap();
    assert!(store.chats().unwrap().is_empty());
    store.apply(&Event::History(vec![incoming(RAHIM, "1", 1, "a")])).unwrap();
    assert_eq!(store.chats().unwrap()[0].name, "Rahim");
}

#[test]
fn nameless_chat_shows_jid_user_part() {
    let (_dir, store) = open();
    store.apply(&Event::Message(incoming(RAHIM, "1", 1, "a"))).unwrap();
    assert_eq!(store.chats().unwrap()[0].name, "8801700000001");
    store.apply(&Event::ChatName { chat: chat(RAHIM), name: "Rahim".into() }).unwrap();
    store.apply(&Event::ChatName { chat: chat(RAHIM), name: " ".into() }).unwrap();
    assert_eq!(store.chats().unwrap()[0].name, "Rahim");
}

/// Walks every page and checks it against the whole conversation.
fn check_paging(store: &Store, limit: u32, total: usize) {
    let mut pages: Vec<Message> = Vec::new();
    let mut before = None;
    loop {
        let mut page = store.messages(&chat(GROUP), before, limit).unwrap();
        let Some(oldest) = page.first() else { break };
        before = Some((oldest.timestamp, oldest.id.clone()));
        page.append(&mut pages);
        pages = page;
    }
    assert_eq!(pages.len(), total);
    assert_eq!(pages, store.messages(&chat(GROUP), None, 1000).unwrap());
    assert!(pages.is_sorted_by_key(|m| m.timestamp));
}

#[test]
fn paging_through_equal_timestamps_loses_and_repeats_nothing() {
    let (_dir, store) = open();
    let history = (0..25).map(|n| incoming(GROUP, &format!("{:02}", n * 7 % 25), 100 + n / 10, "x"));
    store.apply(&Event::History(history.collect())).unwrap();
    for limit in [1, 3, 10, 25] {
        check_paging(&store, limit, 25);
    }
    assert!(store.messages(&chat(GROUP), None, 0).unwrap().is_empty());
}

#[test]
fn paging_keeps_messages_sharing_timestamp_and_id() {
    let (_dir, store) = open();
    let history = (0..5).map(|n| Message { sender: format!("{n}@lid"), ..incoming(GROUP, "same", 100, "x") });
    store.apply(&Event::History(history.collect())).unwrap();
    check_paging(&store, 2, 5);
}

#[test]
fn paging_keeps_messages_sharing_timestamp_and_id_among_others() {
    let (_dir, store) = open();
    let senders = [("x", "0"), ("same", "2"), ("y", "0"), ("same", "1"), ("z", "0"), ("same", "3"), ("w", "0")];
    let history =
        senders.map(|(id, sender)| Message { sender: sender.into(), ..incoming(GROUP, id, 100, "x") });
    store.apply(&Event::History(history.to_vec())).unwrap();
    assert_eq!(store.messages(&chat(GROUP), None, 50).unwrap(), history);
    for limit in 1..=7 {
        check_paging(&store, limit, 7);
    }
}

#[test]
fn messages_in_the_same_second_keep_arrival_order() {
    let (_dir, store) = open();
    let question = Event::Message(incoming(RAHIM, "z", 100, "question"));
    store.apply(&question).unwrap();
    store.apply(&Event::Message(outgoing(RAHIM, "m", 100, Delivery::Pending))).unwrap();
    store.apply(&Event::Message(incoming(RAHIM, "a", 100, "reply"))).unwrap();
    store.apply(&Event::Message(outgoing(RAHIM, "b", 100, Delivery::Pending))).unwrap();
    store.apply(&Event::Message(incoming(RAHIM, "0", 100, "last"))).unwrap();
    // A repeat, live or from history, does not move the message.
    store.apply(&question).unwrap();
    store.apply(&Event::History(vec![incoming(RAHIM, "z", 100, "question")])).unwrap();

    assert_eq!(ids(&store.messages(&chat(RAHIM), None, 50).unwrap()), ["z", "m", "a", "b", "0"]);
    assert_eq!(ids(&store.unread_messages(&chat(RAHIM)).unwrap()), ["z", "a", "0"]);
    assert_eq!(ids(&store.pending().unwrap()), ["m", "b"]);
    assert_eq!(store.chats().unwrap()[0].last_body, "last");
}

#[test]
fn reopening_keeps_everything() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chats.db");
    let store = Store::open(&path).unwrap();
    store.apply(&Event::Message(incoming(RAHIM, "1", 1, "shalom"))).unwrap();
    store.apply(&Event::Message(outgoing(RAHIM, "2", 2, Delivery::Pending))).unwrap();
    let before = (store.chats().unwrap(), store.pending().unwrap());
    drop(store);

    let store = Store::open(&path).unwrap();
    assert_eq!((store.chats().unwrap(), store.pending().unwrap()), before);
    assert_eq!(found(&store, "shal"), [RAHIM]);
}

#[test]
fn newer_schema_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chats.db");
    drop(Store::open(&path).unwrap());
    let db = rusqlite::Connection::open(&path).unwrap();
    db.pragma_update(None, "user_version", 999).unwrap();
    drop(db);
    assert!(Store::open(&path).is_err());
}

#[test]
fn search_finds_names_numbers_and_any_part_of_a_message() {
    let (_dir, store) = open();
    store.apply(&Event::Message(incoming(RAHIM, "1", 1, "Meeting TOMORROW morning"))).unwrap();
    store.apply(&Event::Message(incoming(KARIM, "1", 2, "ok"))).unwrap();
    store.apply(&Event::ChatName { chat: chat(KARIM), name: "Karim Émile".into() }).unwrap();
    // Every length a user passes through while typing.
    for text in ["t", "to", "tom", "tomor", "morrow mor", " tomorrow "] {
        assert_eq!(found(&store, text), [RAHIM], "{text}");
    }
    assert_eq!(found(&store, "émi"), [KARIM]);
    assert_eq!(found(&store, "00001"), [RAHIM]);
    assert!(found(&store, "tomorow").is_empty());
}

#[test]
fn search_finds_partial_bangla() {
    let (_dir, store) = open();
    store.apply(&Event::Message(incoming(RAHIM, "1", 1, "আজকে শিক্ষার্থীরা আসবে"))).unwrap();
    store.apply(&Event::Message(incoming(KARIM, "1", 2, "বাজার থেকে কিনো"))).unwrap();
    store.apply(&Event::ChatName { chat: chat(KARIM), name: "করিম ভাই".into() }).unwrap();
    for text in ["শ", "শি", "শিক", "শিক্", "শিক্ষা", "ক্ষার্থী", "র্থীরা আস"] {
        assert_eq!(found(&store, text), [RAHIM], "{text}");
    }
    for text in ["কি", "কিন", "থেক", "রিম", "ভাই"] {
        assert_eq!(found(&store, text), [KARIM], "{text}");
    }
}

#[test]
fn search_ignores_how_bangla_letters_are_encoded() {
    let (_dir, store) = open();
    // One code point for য় and ো in the message, two in the query; then the reverse.
    store.apply(&Event::Message(incoming(RAHIM, "1", 1, "সম\u{09df} ভাল\u{09cb}"))).unwrap();
    store.apply(&Event::Message(incoming(KARIM, "1", 2, "ব\u{09a1}\u{09bc} ন\u{09c7}\u{09d7}কা"))).unwrap();
    assert_eq!(found(&store, "ম\u{09af}\u{09bc}"), [RAHIM]);
    assert_eq!(found(&store, "ল\u{09c7}\u{09be}"), [RAHIM]);
    assert_eq!(found(&store, "ব\u{09dc}"), [KARIM]);
    assert_eq!(found(&store, "ন\u{09cc}কা"), [KARIM]);
}

#[test]
fn search_treats_symbols_as_plain_text() {
    let (_dir, store) = open();
    store.apply(&Event::Message(incoming(RAHIM, "1", 1, r#"50% off "big_sale" (a*b) C:\x"#))).unwrap();
    store.apply(&Event::Message(incoming(KARIM, "1", 2, "500 offers bigXsale AND OR NOT"))).unwrap();
    for text in ["%", "_", "\"", "*", "\\", "0%", "50%", "50% off", "\"big", "big_sale\"", "(a*b)", "a*b", ":\\x"] {
        assert_eq!(found(&store, text), [RAHIM], "{text}");
    }
    assert_eq!(found(&store, "AND OR"), [KARIM]);
    for text in ["%%%", "___", "\"\"\"", "off*", "a OR b", "'; DROP", "\0", "a\0%_\""] {
        assert!(store.search_chats(text).is_ok(), "{text:?}");
    }
    assert!(found(&store, "%%%").is_empty() && found(&store, "off*").is_empty());
}

#[test]
fn events_that_carry_no_chat_data_change_nothing() {
    let (_dir, store) = open();
    store.apply(&Event::Message(incoming(RAHIM, "1", 1, "a"))).unwrap();
    let before = store.chats().unwrap();
    for event in [
        Event::Qr("payload".into()),
        Event::Connected { own_jid: "me@s.whatsapp.net".into() },
        Event::Disconnected,
        Event::LoggedOut,
    ] {
        assert!(!store.apply(&event).unwrap());
    }
    assert_eq!(store.chats().unwrap(), before);
}
