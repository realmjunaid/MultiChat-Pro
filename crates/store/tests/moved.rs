//! One person's chat known under two addresses becomes one.

use app_core::{Chat, ChatId, Delivery, Event, Kind, Message, MessageKey, Quote};
use app_store::Store;
use tempfile::TempDir;

const LID: &str = "111@lid";
const PHONE: &str = "8801700000001@s.whatsapp.net";
const ME: &str = "me@s.whatsapp.net";
const GROUP: &str = "120363000000000001@g.us";

fn open() -> (TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("chats.db")).unwrap();
    (dir, store)
}

fn id(jid: &str) -> ChatId {
    ChatId(jid.into())
}

fn text(chat: &str, sender: &str, name: &str, timestamp: i64, body: &str) -> Message {
    Message {
        id: name.into(),
        chat: id(chat),
        sender: sender.into(),
        from_me: sender == ME,
        timestamp,
        body: body.into(),
        delivery: Delivery::Sent,
        ..Default::default()
    }
}

fn apply(store: &Store, events: Vec<Event>) {
    for event in events {
        store.apply(&event).unwrap();
    }
}

fn live(chat: &str, sender: &str, name: &str, timestamp: i64, body: &str) -> Event {
    Event::Message(text(chat, sender, name, timestamp, body))
}

fn key(chat: &str, sender: &str, name: &str) -> MessageKey {
    text(chat, sender, name, 0, "").key()
}

fn react(target: MessageKey, sender: &str, emoji: Option<&str>, timestamp: i64) -> Event {
    let emoji = emoji.map(Into::into);
    Event::Reaction { target, sender: sender.into(), sender_name: None, from_me: sender == ME, emoji, timestamp }
}

fn edit(target: MessageKey, body: &str, timestamp: i64) -> Event {
    Event::Edited { target, body: body.into(), timestamp }
}

fn move_chat(store: &Store) {
    assert!(!store.apply(&Event::ChatMoved { from: id(LID), to: id(PHONE) }).unwrap());
}

fn messages(store: &Store, chat: &str) -> Vec<Message> {
    store.messages(&id(chat), None, 1000).unwrap()
}

fn ids(store: &Store, chat: &str) -> Vec<String> {
    messages(store, chat).into_iter().map(|m| m.id).collect()
}

fn only_chat(store: &Store) -> Chat {
    let mut chats = store.chats().unwrap();
    assert_eq!(chats.len(), 1);
    assert_eq!(store.chat(&id(LID)).unwrap(), None);
    assert!(messages(store, LID).is_empty());
    chats.remove(0)
}

fn emoji(message: &Message) -> Vec<(&str, &str)> {
    message.reactions.iter().map(|r| (r.sender.as_str(), r.emoji.as_str())).collect()
}

#[test]
fn moves_to_an_address_not_seen_before() {
    let (_dir, store) = open();
    apply(
        &store,
        vec![
            Event::ChatName { chat: id(LID), name: "Rahim".into() },
            Event::ChatMuted { chat: id(LID), until: Some(99) },
            live(LID, LID, "1", 1, "hello"),
            live(LID, ME, "2", 2, "answer"),
        ],
    );
    move_chat(&store);
    let chat = only_chat(&store);
    assert_eq!((chat.id, chat.name.as_str(), chat.unread, chat.muted_until), (id(PHONE), "Rahim", 1, Some(99)));
    assert_eq!(
        messages(&store, PHONE),
        [text(PHONE, PHONE, "1", 1, "hello"), text(PHONE, ME, "2", 2, "answer")]
    );
}

#[test]
fn merges_two_chats_in_time_order() {
    let (_dir, store) = open();
    apply(
        &store,
        vec![
            live(PHONE, PHONE, "b", 2, "two"),
            live(LID, LID, "d", 4, "needle four"),
            live(LID, LID, "a", 1, "one"),
            live(PHONE, ME, "c", 3, "three"),
            // Same second: arrival order.
            live(PHONE, PHONE, "z", 4, "five"),
            live(LID, LID, "y", 4, "six"),
        ],
    );
    move_chat(&store);
    assert_eq!(ids(&store, PHONE), ["a", "b", "c", "d", "z", "y"]);
    let chat = only_chat(&store);
    assert_eq!((chat.last_body.as_str(), chat.last_timestamp, chat.unread), ("six", 4, 5));
    assert_eq!(store.total_unread().unwrap(), 5);
    for text in ["needle", "ne"] {
        assert_eq!(store.search_chats(text).unwrap()[0].id, id(PHONE), "{text}");
    }
    // Later events reach the moved message under its new name.
    apply(&store, vec![edit(key(PHONE, PHONE, "d"), "changed", 9)]);
    assert!(store.search_chats("needle").unwrap().is_empty());
}

#[test]
fn same_message_in_both_becomes_one_with_the_best_of_each() {
    // The copy that keeps its place may be either one.
    for (first, second) in [(LID, PHONE), (PHONE, LID)] {
        let (_dir, store) = open();
        for chat in [first, second] {
            apply(
                &store,
                vec![
                    live(chat, ME, "mine", 1, "mine"),
                    live(chat, chat, "edited", 2, "old"),
                    live(chat, chat, "deleted", 3, "secret"),
                    live(chat, chat, "same", 4, "same"),
                ],
            );
        }
        let read = Event::Delivery { chat: id(LID), ids: vec!["mine".into()], delivery: Delivery::Read };
        apply(
            &store,
            vec![
                read,
                edit(key(LID, LID, "edited"), "newer", 20),
                edit(key(PHONE, PHONE, "edited"), "older", 10),
                Event::Deleted { target: key(PHONE, PHONE, "deleted") },
                react(key(LID, LID, "deleted"), ME, Some("👍"), 9),
                react(key(LID, LID, "same"), ME, Some("👍"), 9),
                react(key(PHONE, PHONE, "same"), PHONE, Some("😂"), 8),
            ],
        );
        move_chat(&store);
        assert_eq!(ids(&store, PHONE), ["mine", "edited", "deleted", "same"]);
        let got = messages(&store, PHONE);
        assert_eq!(got[0].delivery, Delivery::Read);
        assert_eq!((got[1].body.as_str(), got[1].edited), ("newer", true));
        assert!(got[2].deleted && got[2].body.is_empty() && got[2].reactions.is_empty());
        assert_eq!(emoji(&got[3]), [(PHONE, "😂"), (ME, "👍")]);
        assert_eq!(only_chat(&store).unread, 3);
        assert!(store.search_chats("secret").unwrap().is_empty());
        assert!(store.search_chats("older").unwrap().is_empty());
        assert_eq!(store.search_chats("newer").unwrap().len(), 1);
    }
}

#[test]
fn a_copy_that_was_read_is_not_unread_again() {
    let (_dir, store) = open();
    apply(&store, vec![live(PHONE, PHONE, "1", 1, "a"), live(PHONE, PHONE, "2", 2, "b")]);
    store.mark_read(&id(PHONE)).unwrap();
    apply(&store, vec![live(LID, LID, "2", 2, "b"), live(LID, LID, "3", 3, "c")]);
    move_chat(&store);
    assert_eq!(only_chat(&store).unread, 1);
    let unread = store.unread_messages(&id(PHONE)).unwrap();
    assert_eq!((unread.len(), unread[0].id.as_str()), (1, "3"));
}

#[test]
fn one_persons_reactions_under_both_addresses_become_the_newest() {
    let (_dir, store) = open();
    apply(&store, vec![live(GROUP, ME, "1", 1, "a"), live(GROUP, ME, "2", 1, "b"), live(GROUP, ME, "3", 1, "c")]);
    let on = |name: &str| key(GROUP, ME, name);
    apply(
        &store,
        vec![
            react(on("1"), LID, Some("👍"), 5),
            react(on("1"), PHONE, Some("😂"), 6),
            react(on("2"), LID, Some("👍"), 6),
            react(on("2"), PHONE, Some("😂"), 5),
            react(on("3"), LID, None, 6),
            react(on("3"), PHONE, Some("😂"), 5),
        ],
    );
    move_chat(&store);
    let got = messages(&store, GROUP);
    assert_eq!(emoji(&got[0]), [(PHONE, "😂")]);
    assert_eq!(emoji(&got[1]), [(PHONE, "👍")]);
    assert!(got[2].reactions.is_empty());
}

#[test]
fn renames_the_sender_in_groups_and_quotes() {
    let (_dir, store) = open();
    let quote = Quote { id: "1".into(), sender: LID.into(), body: "a".into(), ..Default::default() };
    let reply = Message { quote: Some(quote), ..text(GROUP, ME, "2", 2, "b") };
    apply(&store, vec![live(GROUP, LID, "1", 1, "a"), Event::Message(reply)]);
    // The same group message under both addresses is one, too.
    apply(&store, vec![live(GROUP, LID, "3", 3, "c"), live(GROUP, PHONE, "3", 3, "c")]);
    assert_eq!(store.total_unread().unwrap(), 3);
    move_chat(&store);
    let got = messages(&store, GROUP);
    let senders: Vec<_> = got.iter().map(|m| m.sender.as_str()).collect();
    assert_eq!(senders, [PHONE, ME, PHONE]);
    assert_eq!(got[1].quote.as_ref().unwrap().sender, PHONE);
    assert_eq!(store.total_unread().unwrap(), 2);
}

#[test]
fn name_comes_from_the_new_address_first() {
    for (new, old, expected) in
        [(Some("New"), Some("Old"), "New"), (None, Some("Old"), "Old"), (None, None, "8801700000001")]
    {
        let (_dir, store) = open();
        for (chat, name) in [(PHONE, new), (LID, old)] {
            apply(&store, vec![live(chat, chat, chat, 1, "a")]);
            if let Some(name) = name {
                apply(&store, vec![Event::ChatName { chat: id(chat), name: name.into() }]);
            }
        }
        move_chat(&store);
        assert_eq!(only_chat(&store).name, expected);
    }
}

#[test]
fn mute_of_either_chat_is_kept() {
    for (new, old, expected) in
        [(None, Some(5), Some(5)), (Some(5), None, Some(5)), (Some(3), Some(i64::MAX), Some(i64::MAX)), (None, None, None)]
    {
        let (_dir, store) = open();
        for (chat, until) in [(PHONE, new), (LID, old)] {
            apply(&store, vec![live(chat, chat, chat, 1, "a"), Event::ChatMuted { chat: id(chat), until }]);
        }
        move_chat(&store);
        assert_eq!(only_chat(&store).muted_until, expected);
    }
}

#[test]
fn early_changes_follow_the_move() {
    // `early`: where changes waited; `stored`: where the message is, or arrives afterwards.
    for (early, stored) in [(LID, PHONE), (PHONE, LID), (LID, LID)] {
        for message_first in [true, false] {
            let (_dir, store) = open();
            let arrive = |chat: &str| {
                let events = ["read", "edited", "deleted", "liked"].map(|name| {
                    let sender = if name == "read" { ME } else { chat };
                    live(chat, sender, name, 1, "secret")
                });
                apply(&store, events.to_vec());
            };
            // For (LID, LID) nothing waits when the message comes first; the rename must still hold.
            if message_first {
                arrive(stored);
            }
            apply(
                &store,
                vec![
                    Event::Delivery { chat: id(early), ids: vec!["read".into()], delivery: Delivery::Read },
                    edit(key(early, early, "edited"), "new", 5),
                    Event::Deleted { target: key(early, early, "deleted") },
                    react(key(early, early, "liked"), early, Some("👍"), 5),
                ],
            );
            move_chat(&store);
            if !message_first {
                arrive(PHONE);
            }
            let got = messages(&store, PHONE);
            let case = format!("{early} {stored} {message_first}");
            assert_eq!(got.len(), 4, "{case}");
            assert_eq!(got[0].delivery, Delivery::Read, "{case}");
            assert_eq!(got[1].body, "new", "{case}");
            assert!(got[2].deleted, "{case}");
            assert_eq!(emoji(&got[3]), [(PHONE, "👍")], "{case}");
        }
    }
}

#[test]
fn early_changes_in_a_group_follow_the_sender() {
    let (_dir, store) = open();
    apply(&store, vec![edit(key(GROUP, LID, "1"), "new", 5), react(key(GROUP, ME, "2"), LID, Some("👍"), 5)]);
    move_chat(&store);
    apply(&store, vec![live(GROUP, PHONE, "1", 1, "old"), live(GROUP, ME, "2", 2, "x")]);
    let got = messages(&store, GROUP);
    assert_eq!(got[0].body, "new");
    assert_eq!(emoji(&got[1]), [(PHONE, "👍")]);
}

#[test]
fn repeating_unknown_and_same_address_are_harmless() {
    let (_dir, store) = open();
    move_chat(&store);
    assert!(store.chats().unwrap().is_empty());
    apply(&store, vec![live(PHONE, PHONE, "1", 1, "a")]);
    let before = (store.chats().unwrap(), messages(&store, PHONE));
    move_chat(&store);
    store.apply(&Event::ChatMoved { from: id(PHONE), to: id(PHONE) }).unwrap();
    assert_eq!((store.chats().unwrap(), messages(&store, PHONE)), before);

    apply(&store, vec![live(LID, LID, "2", 2, "b")]);
    move_chat(&store);
    let before = (store.chats().unwrap(), messages(&store, PHONE));
    move_chat(&store);
    assert_eq!((store.chats().unwrap(), messages(&store, PHONE)), before);
    // Used again after the move, the old address starts a new chat that can be moved again.
    apply(&store, vec![live(LID, LID, "3", 3, "c")]);
    move_chat(&store);
    assert_eq!(ids(&store, PHONE), ["1", "2", "3"]);
}

#[test]
fn kind_round_trips_and_survives_a_move() {
    let (_dir, store) = open();
    let kinds = [
        Kind::Text,
        Kind::Photo,
        Kind::Video,
        Kind::Voice,
        Kind::Audio,
        Kind::Document,
        Kind::Sticker,
        Kind::Other,
    ];
    for (n, kind) in kinds.into_iter().enumerate() {
        apply(&store, vec![Event::Message(Message { kind, ..text(LID, LID, &n.to_string(), n as i64, "x") })]);
    }
    move_chat(&store);
    assert!(messages(&store, PHONE).iter().map(|m| m.kind).eq(kinds));
}

#[test]
fn a_move_with_nothing_to_move_writes_nothing() {
    let (dir, store) = open();
    apply(&store, vec![live(PHONE, PHONE, "1", 1, "a"), react(key(PHONE, PHONE, "1"), ME, Some("👍"), 1)]);
    // Changes whenever another connection commits a write.
    let watcher = rusqlite::Connection::open(dir.path().join("chats.db")).unwrap();
    let version = || watcher.pragma_query_value(None, "data_version", |row| row.get::<_, i64>(0)).unwrap();
    let before = version();
    move_chat(&store);
    store.apply(&Event::ChatMoved { from: id(LID), to: id("unknown@s.whatsapp.net") }).unwrap();
    assert_eq!(version(), before);
    apply(&store, vec![live(LID, LID, "2", 2, "b")]);
    assert_ne!(version(), before);
}

#[test]
fn every_single_reference_is_enough_to_move() {
    let quote = Quote { id: "1".into(), sender: LID.into(), ..Default::default() };
    let quoting = Message { quote: Some(quote), ..text(GROUP, ME, "1", 1, "a") };
    let cases = [
        Event::ChatName { chat: id(LID), name: "Rahim".into() },
        live(GROUP, LID, "1", 1, "a"),
        Event::Message(quoting),
        react(key(GROUP, ME, "0"), LID, Some("👍"), 1),
        react(key(GROUP, ME, "early"), LID, Some("👍"), 1),
        react(key(GROUP, LID, "early"), ME, Some("👍"), 1),
        edit(key(GROUP, LID, "early"), "x", 1),
    ];
    for event in cases {
        let (dir, store) = open();
        apply(&store, vec![live(GROUP, ME, "0", 0, "stored"), event.clone()]);
        move_chat(&store);
        let db = rusqlite::Connection::open(dir.path().join("chats.db")).unwrap();
        let left: i64 = db
            .query_row(
                "SELECT (SELECT count(*) FROM chats WHERE jid = ?1)
                     + (SELECT count(*) FROM messages WHERE ?1 IN (sender, quote_sender))
                     + (SELECT count(*) FROM reactions WHERE sender = ?1)
                     + (SELECT count(*) FROM early_changes WHERE target = ?1)
                     + (SELECT count(*) FROM early_reactions WHERE ?1 IN (sender, target))",
                [LID],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(left, 0, "{event:?}");
    }
}

#[test]
fn lid_addresses_lists_each_person_once() {
    let (_dir, store) = open();
    assert!(store.lid_addresses().unwrap().is_empty());
    apply(
        &store,
        vec![
            live("1@lid", "1@lid", "a", 1, "x"),
            live("1@lid", "1@lid", "b", 2, "x"),
            live(GROUP, "2@lid", "a", 1, "x"),
            live(GROUP, "1@lid", "b", 1, "x"),
            live(PHONE, PHONE, "a", 1, "x"),
            react(key(PHONE, PHONE, "a"), "3@lid", Some("👍"), 1),
            react(key(PHONE, PHONE, "a"), ME, Some("👍"), 1),
            Event::ChatName { chat: id("4@lid"), name: "No messages".into() },
        ],
    );
    assert_eq!(store.lid_addresses().unwrap(), ["1@lid", "2@lid", "3@lid", "4@lid"].map(id));
}
