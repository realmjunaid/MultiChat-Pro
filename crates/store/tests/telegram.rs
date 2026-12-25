//! What Telegram needs: final message ids, its addresses, and lookups by id alone.

use app_core::{ChatId, Delivery, Event, LoginStep, Message, MessageKey, Quote};
use app_store::Store;
use tempfile::TempDir;

const ME: &str = "1@user.tg";
const RAHIM: &str = "2@user.tg";
const GROUP: &str = "3@group.tg";
const CHANNEL: &str = "4@channel.tg";
const TEMPORARY: &str = "r-77";

fn open() -> (TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("chats.db")).unwrap();
    (dir, store)
}

fn mine(chat: &str, id: &str, timestamp: i64, delivery: Delivery) -> Message {
    Message {
        id: id.into(),
        chat: ChatId(chat.into()),
        sender: ME.into(),
        from_me: true,
        timestamp,
        body: format!("needle {id}"),
        delivery,
        ..Default::default()
    }
}

fn theirs(chat: &str, id: &str, timestamp: i64) -> Message {
    Message {
        sender: RAHIM.into(),
        from_me: false,
        body: "hi".into(),
        ..mine(chat, id, timestamp, Delivery::Delivered)
    }
}

fn key(chat: &str, id: &str) -> MessageKey {
    mine(chat, id, 0, Delivery::Pending).key()
}

fn renumber(old: &str, new: &str) -> Event {
    Event::Renumbered { target: key(RAHIM, old), id: new.into() }
}

fn react(id: &str, emoji: &str, timestamp: i64) -> Event {
    Event::Reaction {
        target: key(RAHIM, id),
        sender: RAHIM.into(),
        sender_name: None,
        from_me: false,
        emoji: Some(emoji.into()),
        timestamp,
    }
}

fn edit(id: &str, body: &str, timestamp: i64) -> Event {
    Event::Edited { target: key(RAHIM, id), body: body.into(), timestamp }
}

fn delivered(id: &str, delivery: Delivery) -> Event {
    Event::Delivery { chat: ChatId(RAHIM.into()), ids: vec![id.into()], delivery }
}

/// None of these events may notify.
fn apply(store: &Store, events: &[Event]) {
    for event in events {
        assert!(!store.apply(event).unwrap());
    }
}

fn messages(store: &Store, chat: &str) -> Vec<Message> {
    store.messages(&ChatId(chat.into()), None, 100).unwrap()
}

fn ids(store: &Store) -> Vec<String> {
    messages(store, RAHIM).into_iter().map(|m| m.id).collect()
}

fn emoji(message: &Message) -> Vec<&str> {
    message.reactions.iter().map(|r| r.emoji.as_str()).collect()
}

#[test]
fn renumbered_message_keeps_everything_but_its_id() {
    let (_dir, store) = open();
    let quote = Quote { id: "5".into(), sender: RAHIM.into(), body: "q".into(), ..Default::default() };
    let sent = Message { quote: Some(quote), ..mine(RAHIM, TEMPORARY, 10, Delivery::Pending) };
    apply(
        &store,
        &[
            Event::Message(sent.clone()),
            // Same second and later: the place must not change.
            Event::Message(mine(RAHIM, "8", 10, Delivery::Sent)),
            react(TEMPORARY, "👍", 5),
            renumber(TEMPORARY, "9"),
        ],
    );
    assert_eq!(ids(&store), ["9", "8"]);
    let got = &messages(&store, RAHIM)[0];
    assert_eq!((got.delivery, &got.quote, &got.body), (Delivery::Pending, &sent.quote, &sent.body));
    assert_eq!(emoji(got), ["👍"]);
    assert_eq!(store.search_chats(TEMPORARY).unwrap().len(), 1);
    assert_eq!(store.message(&key(RAHIM, TEMPORARY)).unwrap(), None);

    apply(&store, &[delivered("9", Delivery::Sent)]);
    assert!(store.pending().unwrap().is_empty());
}

#[test]
fn copy_that_came_as_an_update_first_is_merged() {
    let (_dir, store) = open();
    let update = Message { timestamp: 11, body: "needle".into(), ..mine(RAHIM, "9", 0, Delivery::Sent) };
    apply(
        &store,
        &[
            Event::Message(Message { body: "needle".into(), ..mine(RAHIM, TEMPORARY, 10, Delivery::Pending) }),
            Event::Message(mine(RAHIM, "8", 10, Delivery::Sent)),
            Event::Message(update),
            react("9", "😂", 5),
            react(TEMPORARY, "👍", 4),
            edit("9", "edited", 6),
            renumber(TEMPORARY, "9"),
        ],
    );
    assert_eq!(ids(&store), ["9", "8"]);
    let got = &messages(&store, RAHIM)[0];
    assert_eq!((got.timestamp, got.delivery, got.body.as_str()), (10, Delivery::Sent, "edited"));
    assert_eq!(emoji(got), ["😂"]);
    assert!(store.pending().unwrap().is_empty());
    // And the other order: the update after the renumbering is a repeat.
    apply(&store, &[Event::Message(mine(RAHIM, "9", 11, Delivery::Sent))]);
    assert_eq!(ids(&store), ["9", "8"]);
}

#[test]
fn deletion_of_the_final_id_wins_the_merge() {
    let (_dir, store) = open();
    apply(
        &store,
        &[
            Event::Message(mine(RAHIM, TEMPORARY, 10, Delivery::Pending)),
            Event::Message(mine(RAHIM, "9", 10, Delivery::Sent)),
            Event::Deleted { target: key(RAHIM, "9") },
            renumber(TEMPORARY, "9"),
        ],
    );
    let got = messages(&store, RAHIM);
    assert!(got.len() == 1 && got[0].deleted && got[0].body.is_empty());
    assert!(store.search_chats("needle").unwrap().is_empty());
}

#[test]
fn what_came_for_the_final_id_first_is_applied() {
    let (_dir, store) = open();
    apply(
        &store,
        &[
            Event::Message(mine(RAHIM, TEMPORARY, 10, Delivery::Pending)),
            react(TEMPORARY, "👍", 4),
            delivered("9", Delivery::Read),
            edit("9", "edited", 6),
            // The same person has a reaction under each id.
            react("9", "😂", 5),
            renumber(TEMPORARY, "9"),
        ],
    );
    let got = &messages(&store, RAHIM)[0];
    assert_eq!((got.id.as_str(), got.delivery, got.body.as_str()), ("9", Delivery::Read, "edited"));
    assert_eq!(emoji(got), ["😂"]);
}

#[test]
fn quotes_follow_the_new_id() {
    let (_dir, store) = open();
    let quoting = |id: &str, sender: &str, chat: &str| {
        let quote = Quote { id: TEMPORARY.into(), sender: sender.into(), from_me: true, ..Default::default() };
        Event::Message(Message { quote: Some(quote), ..mine(chat, id, 20, Delivery::Sent) })
    };
    apply(
        &store,
        &[
            Event::Message(mine(RAHIM, TEMPORARY, 10, Delivery::Pending)),
            quoting("10", ME, RAHIM),
            quoting("11", RAHIM, RAHIM),
            quoting("12", ME, GROUP),
            renumber(TEMPORARY, "9"),
        ],
    );
    let quoted = |chat: &str| -> Vec<_> {
        messages(&store, chat).into_iter().filter_map(|m| m.quote).map(|q| q.id).collect()
    };
    // Another person's message with that id is another message.
    assert_eq!(quoted(RAHIM), ["9", TEMPORARY]);
    assert_eq!(quoted(GROUP), ["9"]);
}

#[test]
fn unknown_target_is_harmless_and_early_changes_follow() {
    let (_dir, store) = open();
    apply(&store, &[renumber(TEMPORARY, "9")]);
    assert!(store.chats().unwrap().is_empty());
    apply(
        &store,
        &[
            edit(TEMPORARY, "edited", 5),
            react(TEMPORARY, "👍", 5),
            delivered(TEMPORARY, Delivery::Read),
            renumber(TEMPORARY, "9"),
            Event::Message(mine(RAHIM, "9", 10, Delivery::Sent)),
        ],
    );
    let got = &messages(&store, RAHIM)[0];
    assert_eq!((got.body.as_str(), got.delivery, emoji(got)), ("edited", Delivery::Read, vec!["👍"]));
}

#[test]
fn repeated_and_same_id_change_nothing() {
    let (_dir, store) = open();
    apply(&store, &[Event::Message(mine(RAHIM, TEMPORARY, 10, Delivery::Pending)), react(TEMPORARY, "👍", 5)]);
    apply(&store, &[renumber(TEMPORARY, TEMPORARY)]);
    assert_eq!(ids(&store), [TEMPORARY]);
    apply(&store, &[renumber(TEMPORARY, "9")]);
    let before = messages(&store, RAHIM);
    apply(&store, &[renumber(TEMPORARY, "9"), renumber("9", "9")]);
    assert_eq!(messages(&store, RAHIM), before);
}

#[test]
fn keys_with_id_finds_every_chat() {
    let (_dir, store) = open();
    assert!(store.keys_with_id("5").unwrap().is_empty());
    let all = [mine(RAHIM, "5", 1, Delivery::Sent), theirs(GROUP, "5", 1), theirs(CHANNEL, "5", 1)];
    store.apply(&Event::History(all.to_vec())).unwrap();
    store.apply(&Event::History(vec![theirs(RAHIM, "55", 1), theirs(GROUP, "05", 1)])).unwrap();
    assert_eq!(store.keys_with_id("5").unwrap(), all.map(|m| m.key()));
    assert!(store.keys_with_id("").unwrap().is_empty());
}

#[test]
fn telegram_groups_are_groups_and_channels_keep_their_name() {
    let (_dir, store) = open();
    for (chat, is_group) in [(RAHIM, false), (GROUP, true), (CHANNEL, false)] {
        store.apply(&Event::ChatName { chat: ChatId(chat.into()), name: format!("name {chat}") }).unwrap();
        store.apply(&Event::Message(theirs(chat, "1", 1))).unwrap();
        let got = store.chat(&ChatId(chat.into())).unwrap().unwrap();
        assert_eq!((got.is_group, got.name), (is_group, format!("name {chat}")));
    }
    let before = store.chats().unwrap();
    apply(&store, &[Event::Login(LoginStep::Phone)]);
    assert_eq!(store.chats().unwrap(), before);
}
