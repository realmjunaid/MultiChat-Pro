CREATE TABLE chats (
    key    INTEGER PRIMARY KEY,
    jid    TEXT NOT NULL UNIQUE,
    name   TEXT,
    unread INTEGER NOT NULL DEFAULT 0
);

-- `key` grows with each insert, so it orders messages within one second.
CREATE TABLE messages (
    key         INTEGER PRIMARY KEY,
    chat        INTEGER NOT NULL REFERENCES chats (key),
    sender      TEXT NOT NULL,
    id          TEXT NOT NULL,
    sender_name TEXT,
    from_me     INTEGER NOT NULL,
    timestamp   INTEGER NOT NULL,
    body        TEXT NOT NULL,
    delivery    INTEGER NOT NULL
);
-- `id` before `sender`, so receipts, which name no sender, can use it too.
CREATE UNIQUE INDEX messages_unique ON messages (chat, id, sender);
-- SQLite adds `key` to the end of every index.
CREATE INDEX messages_by_time ON messages (chat, timestamp);
-- 1 is Delivery::Pending.
CREATE INDEX messages_pending ON messages (timestamp) WHERE from_me = 1 AND delivery = 1;

-- Receipts whose message is not stored yet.
CREATE TABLE early_receipts (
    key      INTEGER PRIMARY KEY,
    chat     INTEGER NOT NULL REFERENCES chats (key),
    id       TEXT NOT NULL,
    delivery INTEGER NOT NULL,
    UNIQUE (chat, id)
);

-- Index only; rowid is messages.key and the text is passed through search::fold first.
-- Trigram, because the default tokenizer drops Bangla vowel signs and matches only word starts.
CREATE VIRTUAL TABLE message_search USING fts5 (
    body, content = '', contentless_delete = 1, tokenize = 'trigram case_sensitive 1'
);
