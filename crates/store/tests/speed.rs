//! cargo test -p app-store --release --test speed -- --ignored --nocapture

use app_core::{ChatId, Delivery, Event, Message, Quote};
use app_store::Store;
use std::time::{Duration, Instant};

const MESSAGES: usize = 100_000;
const CHATS: usize = 500;
const WORDS: [&str; 16] = [
    "আজকে", "শিক্ষার্থীরা", "আসবে", "ভালো", "বাজার", "কেমন", "আছো", "ধন্যবাদ", "meeting", "tomorrow",
    "please", "send", "the", "file", "okay", "😀",
];

fn message(n: usize) -> Message {
    let chat = ChatId(format!("88017{:08}@s.whatsapp.net", n * 7919 % CHATS));
    // Spread word choice so that messages differ.
    let mut seed = n as u64 + 1;
    let mut words = Vec::new();
    for _ in 0..4 + n % 12 {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        words.push(WORDS[(seed >> 60) as usize]);
    }
    if n == MESSAGES / 2 {
        words.push("অদ্বিতীয় needle");
    }
    Message {
        id: format!("3EB0{:016X}", (n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)),
        sender: chat.0.clone(),
        chat,
        sender_name: None,
        from_me: n.is_multiple_of(3),
        timestamp: 1_700_000_000 + n as i64 * 30,
        body: words.join(" "),
        delivery: Delivery::Read,
        ..Default::default()
    }
}

fn time<T>(label: &str, run: impl Fn() -> T) -> T {
    let start = Instant::now();
    let result = run();
    let first = start.elapsed();
    let mut times: Vec<Duration> = (0..15)
        .map(|_| {
            let start = Instant::now();
            run();
            start.elapsed()
        })
        .collect();
    times.sort();
    println!("{label:<34} first {first:>10.2?}  median {:>10.2?}  worst {:>10.2?}", times[7], times[14]);
    result
}

#[test]
#[ignore = "timing; run in release mode"]
fn hundred_thousand_messages() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chats.db");
    let store = Store::open(&path).unwrap();
    let messages: Vec<Message> = (0..MESSAGES).map(message).collect();

    let start = Instant::now();
    let mut slowest = Duration::ZERO;
    for chunk in messages.chunks(5_000) {
        let chunk_start = Instant::now();
        store.apply(&Event::History(chunk.to_vec())).unwrap();
        slowest = slowest.max(chunk_start.elapsed());
    }
    println!("import in chunks of 5,000: {:.2?}, slowest chunk {slowest:.2?}", start.elapsed());
    drop(store);
    println!("chats.db: {:.1} MB", std::fs::metadata(&path).unwrap().len() as f64 / 1e6);

    let store = Store::open(&path).unwrap();
    let chat = message(0).chat;
    assert_eq!(time("chats()", || store.chats().unwrap()).len(), CHATS);
    let newest = time("messages(newest 50)", || store.messages(&chat, None, 50).unwrap());
    assert_eq!(newest.len(), 50);
    let cursor = Some((newest[0].timestamp, newest[0].id.clone()));
    time("messages(older 50)", || store.messages(&chat, cursor.clone(), 50).unwrap());
    time("total_unread()", || store.total_unread().unwrap());
    for (label, text) in [
        ("search 1 char, common", "ক"),
        ("search 2 chars, common", "আছ"),
        ("search 2 chars, no match", "zq"),
        ("search 3 chars, common", "the"),
        ("search word, very common", "শিক্ষার্থী"),
        ("search word, one message", "অদ্বিতীয়"),
        ("search word, no match", "nothinglikeit"),
    ] {
        time(label, || store.search_chats(text).unwrap());
    }

    // New in version 2, so there is no older number to compare with.
    time("chat()", || store.chat(&chat).unwrap());
    time("message()", || store.message(&newest[0].key()).unwrap());
    for (n, message) in newest.iter().enumerate() {
        for sender in ["a", "b", "c"] {
            let event = Event::Reaction {
                target: message.key(),
                sender: sender.into(),
                sender_name: None,
                from_me: false,
                emoji: Some("👍".into()),
                timestamp: n as i64,
            };
            store.apply(&event).unwrap();
        }
    }
    let reacted = time("messages(newest 50), 150 reactions", || store.messages(&chat, None, 50).unwrap());
    assert!(reacted.iter().all(|message| message.reactions.len() == 3));

    // Reads while an import holds the write transaction.
    let more: Vec<Message> = (MESSAGES..MESSAGES + 20_000).map(message).collect();
    std::thread::scope(|scope| {
        let import = scope.spawn(|| store.apply(&Event::History(more)).unwrap());
        let (mut reads, mut worst) = (0, Duration::ZERO);
        while !import.is_finished() {
            let start = Instant::now();
            store.chats().unwrap();
            store.messages(&chat, None, 50).unwrap();
            worst = worst.max(start.elapsed());
            reads += 1;
        }
        println!("during a 20,000 import: {reads} x (chats + messages), worst {worst:.2?}");
    });
}

fn move_and_print(label: &str, store: &Store, from: &ChatId, to: &ChatId) {
    let start = Instant::now();
    store.apply(&Event::ChatMoved { from: from.clone(), to: to.clone() }).unwrap();
    println!("{label:<44} {:>10.2?}", start.elapsed());
}

#[test]
#[ignore = "timing; run in release mode"]
fn moving_chats() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("chats.db")).unwrap();
    let messages: Vec<Message> = (0..MESSAGES).map(message).collect();
    store.apply(&Event::History(messages.clone())).unwrap();
    let new = |n: usize| ChatId(format!("new{n}@s.whatsapp.net"));
    move_and_print("unknown address", &store, &ChatId("nobody@lid".into()), &new(0));
    let start = Instant::now();
    for (n, message) in messages[..1_000].iter().enumerate() {
        store.apply(&Event::ChatMoved { from: ChatId(format!("{n}@lid")), to: message.chat.clone() }).unwrap();
    }
    println!("1,000 moves with nothing to move: {:.2?}", start.elapsed());
    time("lid_addresses()", || store.lid_addresses().unwrap());
    move_and_print("chat of 200 to a new address", &store, &messages[1].chat, &new(1));
    move_and_print("chat of 200 into a chat of 200", &store, &messages[2].chat, &messages[3].chat);
    let start = Instant::now();
    for (from, to) in messages[10..110].iter().zip(&messages[110..210]) {
        store.apply(&Event::ChatMoved { from: from.chat.clone(), to: to.chat.clone() }).unwrap();
    }
    println!("100 such merges: {:.2?}", start.elapsed());

    // Everything in two chats, a tenth of it stored in both.
    let store = Store::open(&dir.path().join("large.db")).unwrap();
    let (from, to) = (ChatId("1@lid".into()), new(0));
    let place = |message: &Message, chat: &ChatId| Message {
        chat: chat.clone(),
        sender: if message.from_me { "me".into() } else { chat.0.clone() },
        ..message.clone()
    };
    let half = MESSAGES / 2;
    let old = messages[..half].iter().map(|message| place(message, &from));
    let known = messages[half - MESSAGES / 10..].iter().map(|message| place(message, &to));
    store.apply(&Event::History(old.chain(known).collect())).unwrap();
    move_and_print("50,000 into 60,000, 10,000 in both", &store, &from, &to);
    assert_eq!(store.messages(&to, None, u32::MAX).unwrap().len(), MESSAGES);
}

#[test]
#[ignore = "timing; run in release mode"]
fn telegram_ids() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("chats.db")).unwrap();
    let mut messages: Vec<Message> = (0..MESSAGES).map(message).collect();
    // Every tenth answers an own message, so quotes of one sender are many.
    for (n, message) in messages.iter_mut().enumerate() {
        message.id = n.to_string();
        if n.is_multiple_of(10) {
            message.quote = Some(Quote { id: (n / 2).to_string(), sender: "me".into(), ..Default::default() });
        }
    }
    store.apply(&Event::History(messages.clone())).unwrap();
    time("keys_with_id(), one match", || store.keys_with_id("77777").unwrap());
    time("keys_with_id(), no match", || store.keys_with_id("nothing").unwrap());

    let sent: Vec<Message> = (0..200)
        .map(|n| Message { id: format!("r{n}"), sender: "me".into(), from_me: true, ..messages[n].clone() })
        .collect();
    store.apply(&Event::History(sent.clone())).unwrap();
    let mut renumbered = Vec::new();
    for (n, message) in sent.iter().enumerate() {
        let start = Instant::now();
        store.apply(&Event::Renumbered { target: message.key(), id: format!("{}", MESSAGES + n) }).unwrap();
        renumbered.push(start.elapsed());
    }
    renumbered.sort();
    println!("Renumbered, with its disk write      median {:.2?}  worst {:.2?}", renumbered[100], renumbered[199]);
    // The disk write that every event has, for comparison.
    let start = Instant::now();
    for n in 0..200 {
        store.apply(&Event::ChatUnread { chat: messages[0].chat.clone(), unread: n }).unwrap();
    }
    println!("ChatUnread, smallest possible write  mean   {:.2?}", start.elapsed() / 200);
}
