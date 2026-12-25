//! Version 1 databases exist on users' PCs. `schema_v1.sql` is what made them; never change it.

use app_core::{ChatId, Delivery, Event, Kind, Message, MessageKey};
use app_store::Store;
use rusqlite::{Connection, params};
use std::path::Path;

const CHAT: &str = "8801700000001@s.whatsapp.net";
const COUNT: i64 = 5_000;

/// Fills a version 1 file the way the first release did.
fn version_1(path: &Path) {
    let mut db = Connection::open(path).unwrap();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    let tx = db.transaction().unwrap();
    tx.execute_batch(include_str!("schema_v1.sql")).unwrap();
    tx.pragma_update(None, "user_version", 1).unwrap();
    tx.execute("INSERT INTO chats (jid, name, unread) VALUES (?1, 'Rahim', 2)", [CHAT]).unwrap();
    for n in 1..=COUNT {
        let body = format!("পুরনো message{n}");
        let from_me = n % 2 == 0;
        tx.execute(
            "INSERT INTO messages (chat, sender, id, sender_name, from_me, timestamp, body, delivery)
             VALUES (1, ?1, ?2, NULL, ?3, ?4, ?5, ?6)",
            params![if from_me { "me" } else { CHAT }, format!("id{n}"), from_me, n / 3, body, 1 + n % 4],
        )
        .unwrap();
        tx.execute("INSERT INTO message_search (rowid, body) VALUES (?1, ?2)", params![n, body]).unwrap();
    }
    tx.execute("INSERT INTO early_receipts (chat, id, delivery) VALUES (1, 'early', 4)", []).unwrap();
    tx.commit().unwrap();
}

fn version(path: &Path) -> i64 {
    Connection::open(path).unwrap().pragma_query_value(None, "user_version", |row| row.get(0)).unwrap()
}

fn expected(n: i64) -> Message {
    let from_me = n % 2 == 0;
    Message {
        id: format!("id{n}"),
        chat: ChatId(CHAT.into()),
        sender: if from_me { "me" } else { CHAT }.into(),
        from_me,
        timestamp: n / 3,
        body: format!("পুরনো message{n}"),
        delivery: [Delivery::Pending, Delivery::Sent, Delivery::Delivered, Delivery::Read][(n % 4) as usize],
        ..Default::default()
    }
}

#[test]
fn version_1_opens_and_keeps_everything() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chats.db");
    version_1(&path);
    let chat = ChatId(CHAT.into());

    // The second round opens the already migrated file.
    for _ in 0..2 {
        let store = Store::open(&path).unwrap();
        let messages = store.messages(&chat, None, COUNT as u32 + 1).unwrap();
        assert!(messages.iter().eq(&(1..=COUNT).map(expected).collect::<Vec<_>>()));
        let chats = store.chats().unwrap();
        assert_eq!((chats[0].name.as_str(), chats[0].unread, chats[0].muted_until), ("Rahim", 2, None));
        assert_eq!(store.search_chats("message4321").unwrap().len(), 1);
        assert_eq!(store.pending().unwrap().len(), COUNT as usize / 4);
    }

    let store = Store::open(&path).unwrap();
    // A receipt kept by version 1 still finds its message.
    let late = Message { id: "early".into(), delivery: Delivery::Sent, ..expected(2) };
    store.apply(&Event::Message(late.clone())).unwrap();
    assert_eq!(store.message(&late.key()).unwrap().unwrap().delivery, Delivery::Read);
    // Old messages take the new events, also in the search index.
    let target = MessageKey { chat: chat.clone(), sender: CHAT.into(), id: "id4321".into() };
    store.apply(&Event::Edited { target: target.clone(), body: "changed".into(), timestamp: 9_999 }).unwrap();
    assert!(store.search_chats("message4321").unwrap().is_empty());
    assert_eq!(store.search_chats("changed").unwrap().len(), 1);
    store.apply(&Event::Deleted { target: target.clone() }).unwrap();
    assert!(store.message(&target).unwrap().unwrap().deleted);
}

#[test]
fn failed_migration_leaves_the_old_file_usable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chats.db");
    version_1(&path);
    // Something in the way makes a late step fail.
    Connection::open(&path).unwrap().execute_batch("CREATE TABLE early_changes (x)").unwrap();
    assert!(Store::open(&path).is_err());

    assert_eq!(version(&path), 1);
    let db = Connection::open(&path).unwrap();
    let columns: i64 =
        db.query_row("SELECT count(*) FROM pragma_table_info('messages')", [], |row| row.get(0)).unwrap();
    assert_eq!(columns, 9);
    let count: i64 = db.query_row("SELECT count(*) FROM messages", [], |row| row.get(0)).unwrap();
    assert_eq!(count, COUNT);
    let check: String = db.query_row("PRAGMA integrity_check", [], |row| row.get(0)).unwrap();
    assert_eq!(check, "ok");

    db.execute_batch("DROP TABLE early_changes").unwrap();
    drop(db);
    let store = Store::open(&path).unwrap();
    assert_eq!(store.messages(&ChatId(CHAT.into()), None, 9_999).unwrap().len(), COUNT as usize);
    assert_eq!(version(&path), 2);
}

#[test]
fn version_1_placeholders_get_their_kind() {
    let cases = [
        ("Photo", Kind::Photo),
        ("Photo: at the beach", Kind::Photo),
        ("Video", Kind::Video),
        ("Video: ঈদ", Kind::Video),
        ("GIF", Kind::Video),
        ("Voice message", Kind::Voice),
        ("Audio", Kind::Audio),
        ("Document", Kind::Document),
        ("Document: bill.pdf", Kind::Document),
        ("Sticker", Kind::Sticker),
        ("photo", Kind::Text),
        ("Photo:", Kind::Text),
        ("Photos", Kind::Text),
        ("Nice Photo", Kind::Text),
        ("Sticker: no", Kind::Text),
        ("Voice message please", Kind::Text),
        ("hello", Kind::Text),
    ];
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chats.db");
    version_1(&path);
    let db = Connection::open(&path).unwrap();
    for (n, (body, _)) in cases.iter().enumerate() {
        db.execute("UPDATE messages SET body = ?2 WHERE key = ?1", params![n as i64 + 1, body]).unwrap();
    }
    drop(db);
    let messages = Store::open(&path).unwrap().messages(&ChatId(CHAT.into()), None, 9_999).unwrap();
    for (message, (body, kind)) in messages.iter().zip(cases) {
        assert_eq!((message.body.as_str(), message.kind), (body, kind));
    }
}
