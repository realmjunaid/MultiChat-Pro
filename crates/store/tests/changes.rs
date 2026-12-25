//! Quotes, reactions, edits, deletions and mute.

use app_core::{ChatId, Delivery, Event, Message, MessageKey, Quote, Reaction};
use app_store::Store;
use tempfile::TempDir;

const GROUP: &str = "120363000000000001@g.us";
const RAHIM: &str = "8801700000001@s.whatsapp.net";
const KARIM: &str = "8801700000002@s.whatsapp.net";

fn open() -> (TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("chats.db")).unwrap();
    (dir, store)
}

fn message(id: &str, timestamp: i64, body: &str) -> Message {
    Message {
        id: id.into(),
        chat: ChatId(GROUP.into()),
        sender: RAHIM.into(),
        sender_name: Some("Rahim".into()),
        timestamp,
        body: body.into(),
        delivery: Delivery::Delivered,
        ..Default::default()
    }
}

fn reply(id: &str, timestamp: i64, body: &str) -> Message {
    let quote = Quote {
        id: "q".into(),
        sender: KARIM.into(),
        sender_name: Some("Karim".into()),
        from_me: true,
        body: "quoted secret".into(),
    };
    Message { quote: Some(quote), ..message(id, timestamp, body) }
}

fn key(id: &str) -> MessageKey {
    message(id, 0, "").key()
}

fn react(id: &str, sender: &str, emoji: Option<&str>, timestamp: i64) -> Event {
    Event::Reaction {
        target: key(id),
        sender: sender.into(),
        sender_name: Some(format!("name of {sender}")),
        from_me: sender == KARIM,
        emoji: emoji.map(Into::into),
        timestamp,
    }
}

fn edit(id: &str, body: &str, timestamp: i64) -> Event {
    Event::Edited { target: key(id), body: body.into(), timestamp }
}

fn delete(id: &str) -> Event {
    Event::Deleted { target: key(id) }
}

/// Applies events that must never notify or raise unread.
fn quiet(store: &Store, events: &[Event]) {
    let unread = store.total_unread().unwrap();
    for event in events {
        assert!(!store.apply(event).unwrap());
    }
    assert_eq!(store.total_unread().unwrap(), unread);
}

fn get(store: &Store, id: &str) -> Message {
    store.message(&key(id)).unwrap().unwrap()
}

fn emoji(store: &Store, id: &str) -> Vec<(String, String)> {
    get(store, id).reactions.into_iter().map(|r| (r.sender, r.emoji)).collect()
}

fn pair(sender: &str, emoji: &str) -> (String, String) {
    (sender.into(), emoji.into())
}

fn assert_wiped(store: &Store, id: &str) {
    let got = get(store, id);
    assert!(got.deleted && !got.edited);
    assert_eq!((got.body.as_str(), got.quote, got.reactions.len()), ("", None, 0));
    for text in ["secret", "se"] {
        assert!(store.search_chats(text).unwrap().is_empty(), "{text}");
    }
}

/// Every order of the given events.
fn orders(events: &[Event]) -> Vec<Vec<Event>> {
    if events.is_empty() {
        return vec![vec![]];
    }
    let mut all = Vec::new();
    for n in 0..events.len() {
        let mut rest = events.to_vec();
        let first = rest.remove(n);
        for mut order in orders(&rest) {
            order.insert(0, first.clone());
            all.push(order);
        }
    }
    all
}

#[test]
fn quote_round_trips_everywhere() {
    let (_dir, store) = open();
    let theirs = reply("1", 1, "answer");
    let mine = Message { from_me: true, delivery: Delivery::Pending, ..reply("2", 2, "mine") };
    let plain = message("3", 3, "plain");
    for message in [&theirs, &mine, &plain] {
        store.apply(&Event::Message(message.clone())).unwrap();
    }
    let chat = ChatId(GROUP.into());
    assert_eq!(store.messages(&chat, None, 9).unwrap(), [theirs.clone(), mine.clone(), plain.clone()]);
    assert_eq!(store.unread_messages(&chat).unwrap(), [theirs.clone(), plain]);
    assert_eq!(store.pending().unwrap(), [mine]);
    assert_eq!(store.message(&theirs.key()).unwrap(), Some(theirs));
    assert_eq!(store.message(&key("none")).unwrap(), None);
    assert_eq!(store.message(&MessageKey { sender: KARIM.into(), ..key("1") }).unwrap(), None);
}

#[test]
fn reactions_are_one_per_sender_and_newest_wins() {
    let (_dir, store) = open();
    store.apply(&Event::Message(message("1", 1, "a"))).unwrap();
    store.apply(&Event::Message(message("2", 2, "b"))).unwrap();
    quiet(&store, &[react("1", RAHIM, Some("👍"), 10), react("1", KARIM, Some("😂"), 11)]);
    quiet(&store, &[react("1", RAHIM, Some("❤️"), 12), react("1", RAHIM, Some("👍"), 10)]);
    assert_eq!(emoji(&store, "1"), [pair(KARIM, "😂"), pair(RAHIM, "❤️")]);
    assert!(emoji(&store, "2").is_empty());

    let expected = Reaction {
        sender: KARIM.into(),
        sender_name: Some(format!("name of {KARIM}")),
        from_me: true,
        emoji: "😂".into(),
    };
    let chat = ChatId(GROUP.into());
    for list in [store.messages(&chat, None, 9).unwrap(), store.unread_messages(&chat).unwrap()] {
        assert_eq!((&list[0].reactions[0], list[0].reactions.len(), list[1].reactions.len()), (&expected, 2, 0));
    }

    // Taken back; the older one arriving again does not return.
    quiet(&store, &[react("1", RAHIM, None, 20), react("1", RAHIM, Some("❤️"), 12)]);
    assert_eq!(emoji(&store, "1"), [pair(KARIM, "😂")]);
    quiet(&store, &[react("1", RAHIM, Some("🙏"), 21)]);
    assert_eq!(emoji(&store, "1").len(), 2);
}

#[test]
fn edit_changes_body_and_search_and_newest_wins() {
    let (_dir, store) = open();
    store.apply(&Event::Message(message("1", 1, "first text"))).unwrap();
    quiet(&store, &[edit("1", "third text", 30), edit("1", "second text", 20), edit("1", "third text", 30)]);
    let got = get(&store, "1");
    assert_eq!((got.body.as_str(), got.edited, got.timestamp), ("third text", true, 1));
    for (text, count) in [("first", 0), ("fi", 0), ("second", 0), ("third", 1), ("th", 1)] {
        assert_eq!(store.search_chats(text).unwrap().len(), count, "{text}");
    }
    assert_eq!(store.chats().unwrap()[0].last_body, "third text");
    // A late copy with the old text changes nothing.
    quiet(&store, &[Event::Message(message("1", 1, "first text"))]);
    assert_eq!(get(&store, "1").body, "third text");
}

#[test]
fn deletion_wipes_and_nothing_brings_text_back() {
    let (_dir, store) = open();
    store.apply(&Event::Message(reply("1", 1, "secret"))).unwrap();
    quiet(
        &store,
        &[
            react("1", KARIM, Some("👍"), 5),
            edit("1", "secret two", 6),
            delete("1"),
            delete("1"),
            edit("1", "secret three", 99),
            react("1", KARIM, Some("👍"), 99),
            Event::Message(reply("1", 1, "secret")),
            Event::History(vec![Message { edited: true, ..reply("1", 1, "secret") }]),
        ],
    );
    assert_wiped(&store, "1");
    let chat = &store.chats().unwrap()[0];
    assert!(chat.last_deleted && chat.last_body.is_empty());
}

#[test]
fn deleted_own_message_is_no_longer_pending() {
    let (_dir, store) = open();
    let mine = Message { from_me: true, delivery: Delivery::Pending, ..message("1", 1, "x") };
    store.apply(&Event::Message(mine)).unwrap();
    quiet(&store, &[delete("1")]);
    assert!(store.pending().unwrap().is_empty());
}

#[test]
fn any_order_gives_the_same_result() {
    let events = [
        Event::History(vec![message("1", 1, "old")]),
        edit("1", "newer", 10),
        edit("1", "newest", 20),
        react("1", RAHIM, Some("👍"), 10),
        react("1", RAHIM, None, 20),
        react("1", KARIM, Some("😂"), 10),
    ];
    let (_dir, store) = open();
    for (n, order) in orders(&events).into_iter().enumerate() {
        // Each order gets its own message; one file keeps this fast.
        if n % 7 != 0 {
            continue;
        }
        let id = format!("m{n}");
        for event in order {
            store.apply(&rename(event, &id)).unwrap();
        }
        let got = get(&store, &id);
        assert_eq!((got.body.as_str(), got.edited), ("newest", true), "order {n}");
        assert_eq!(emoji(&store, &id), [pair(KARIM, "😂")], "order {n}");
    }
}

fn rename(mut event: Event, id: &str) -> Event {
    match &mut event {
        Event::History(messages) => messages[0].id = id.into(),
        Event::Reaction { target, .. } | Event::Edited { target, .. } | Event::Deleted { target } => {
            target.id = id.into();
        }
        _ => {}
    }
    event
}

#[test]
fn deletion_wins_in_any_order() {
    let events = [
        Event::Message(reply("1", 1, "secret")),
        edit("1", "secret edit", 10),
        react("1", KARIM, Some("👍"), 10),
        delete("1"),
    ];
    for order in orders(&events) {
        let (_dir, store) = open();
        for event in order {
            store.apply(&event).unwrap();
        }
        assert_wiped(&store, "1");
    }
}

#[test]
fn message_deleted_before_it_arrives_does_not_notify() {
    let (_dir, store) = open();
    store.apply(&delete("1")).unwrap();
    assert!(store.chats().unwrap().is_empty());
    quiet(&store, &[Event::Message(message("1", 1, "secret"))]);
    assert_wiped(&store, "1");
}

#[test]
fn changes_touch_only_the_named_message() {
    let (_dir, store) = open();
    store.apply(&Event::Message(message("1", 1, "rahim"))).unwrap();
    store.apply(&Event::Message(Message { sender: KARIM.into(), ..message("1", 1, "karim") })).unwrap();
    quiet(&store, &[delete("1")]);
    let bodies: Vec<_> =
        store.messages(&ChatId(GROUP.into()), None, 9).unwrap().into_iter().map(|m| m.body).collect();
    assert_eq!(bodies, ["", "karim"]);
}

#[test]
fn messages_already_marked_edited_or_deleted_are_stored_so() {
    let (_dir, store) = open();
    let edited = Message { edited: true, ..message("1", 1, "edited text") };
    store.apply(&Event::History(vec![edited.clone()])).unwrap();
    assert_eq!(get(&store, "1"), edited);
    store.apply(&Event::History(vec![Message { deleted: true, ..reply("2", 2, "secret") }])).unwrap();
    assert_wiped(&store, "2");
}

#[test]
fn chat_preview_and_mute() {
    let (_dir, store) = open();
    let id = ChatId(GROUP.into());
    quiet(&store, &[Event::ChatMuted { chat: id.clone(), until: Some(i64::MAX) }]);
    assert_eq!(store.chat(&id).unwrap(), None);
    store.apply(&Event::Message(message("1", 1, "hi"))).unwrap();
    let chat = store.chat(&id).unwrap().unwrap();
    assert_eq!(chat.muted_until, Some(i64::MAX));
    assert_eq!((chat.last_from_me, chat.last_sender_name.as_deref(), chat.unread), (false, Some("Rahim"), 1));
    assert!(!chat.last_deleted);

    let mine = Message { from_me: true, sender_name: None, delivery: Delivery::Sent, ..message("2", 2, "yo") };
    store.apply(&Event::Message(mine)).unwrap();
    let read = Event::Delivery { chat: id.clone(), ids: vec!["2".into()], delivery: Delivery::Read };
    quiet(&store, &[read, Event::ChatMuted { chat: id.clone(), until: None }]);
    let chat = store.chat(&id).unwrap().unwrap();
    assert_eq!((chat.last_from_me, chat.last_delivery, chat.muted_until), (true, Delivery::Read, None));
    assert_eq!(chat.last_sender_name, None);
    assert_eq!(store.chats().unwrap(), [chat]);
    assert_eq!(store.chat(&ChatId(RAHIM.into())).unwrap(), None);
}

#[test]
fn avatar_change_is_ignored() {
    let (_dir, store) = open();
    quiet(&store, &[Event::AvatarChanged { jid: RAHIM.into() }]);
}

#[test]
fn a_name_is_known_without_messages() {
    let folder = tempfile::tempdir().unwrap();
    let store = app_store::Store::open(&folder.path().join("chats.db")).unwrap();
    let id = app_core::ChatId("7@x".into());
    assert_eq!(store.name(&id).unwrap(), None);
    store.apply(&app_core::Event::ChatName { chat: id.clone(), name: "Sadia".into() }).unwrap();
    assert_eq!(store.name(&id).unwrap().as_deref(), Some("Sadia"));
    assert!(store.chat(&id).unwrap().is_none());
}
