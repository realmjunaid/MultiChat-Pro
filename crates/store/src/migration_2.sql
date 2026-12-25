-- Version 1 to 2. Runs on real data, inside one transaction.
ALTER TABLE chats ADD COLUMN muted_until INTEGER;

-- Time of the newest edit; NULL when never edited.
ALTER TABLE messages ADD COLUMN edited_at INTEGER;
ALTER TABLE messages ADD COLUMN deleted INTEGER NOT NULL DEFAULT 0;
-- All NULL without a quote.
ALTER TABLE messages ADD COLUMN quote_id TEXT;
ALTER TABLE messages ADD COLUMN quote_sender TEXT;
ALTER TABLE messages ADD COLUMN quote_sender_name TEXT;
ALTER TABLE messages ADD COLUMN quote_from_me INTEGER;
ALTER TABLE messages ADD COLUMN quote_body TEXT;
-- For finding an address that changed. Every person is looked up on each start, so nothing may be scanned.
CREATE INDEX messages_sender ON messages (sender);
-- With `quote_id` it also finds the quotes of a message whose id changed.
CREATE INDEX messages_quoted ON messages (quote_sender, quote_id) WHERE quote_sender IS NOT NULL;

-- Codes as in `kind_code`. Version 1 kept only these placeholder texts.
ALTER TABLE messages ADD COLUMN kind INTEGER NOT NULL DEFAULT 0;
UPDATE messages SET kind = CASE
    WHEN body = 'Photo' OR body GLOB 'Photo: *' THEN 1
    WHEN body IN ('Video', 'GIF') OR body GLOB 'Video: *' OR body GLOB 'GIF: *' THEN 2
    WHEN body = 'Voice message' THEN 3
    WHEN body = 'Audio' THEN 4
    WHEN body = 'Document' OR body GLOB 'Document: *' THEN 5
    ELSE 6
END
WHERE body IN ('Photo', 'Video', 'GIF', 'Voice message', 'Audio', 'Document', 'Sticker')
    OR body GLOB 'Photo: *' OR body GLOB 'Video: *' OR body GLOB 'GIF: *' OR body GLOB 'Document: *';

-- `emoji` is NULL once taken back; the row stays, so that an older reaction arriving late loses.
CREATE TABLE reactions (
    message     INTEGER NOT NULL REFERENCES messages (key),
    sender      TEXT NOT NULL,
    sender_name TEXT,
    from_me     INTEGER NOT NULL,
    emoji       TEXT,
    timestamp   INTEGER NOT NULL,
    PRIMARY KEY (message, sender)
) WITHOUT ROWID;

-- Reactions, edits and deletions whose message is not stored yet.
CREATE TABLE early_reactions (
    key         INTEGER PRIMARY KEY,
    chat        INTEGER NOT NULL REFERENCES chats (key),
    id          TEXT NOT NULL,
    target      TEXT NOT NULL, -- sender of the message
    sender      TEXT NOT NULL,
    sender_name TEXT,
    from_me     INTEGER NOT NULL,
    emoji       TEXT,
    timestamp   INTEGER NOT NULL,
    UNIQUE (chat, id, target, sender)
);
CREATE TABLE early_changes (
    key       INTEGER PRIMARY KEY,
    chat      INTEGER NOT NULL REFERENCES chats (key),
    id        TEXT NOT NULL,
    target    TEXT NOT NULL,
    body      TEXT, -- NULL is a deletion
    timestamp INTEGER NOT NULL,
    UNIQUE (chat, id, target)
);

-- For the same lookup as `messages_sender`.
CREATE INDEX reactions_sender ON reactions (sender);
CREATE INDEX early_reactions_target ON early_reactions (target);
CREATE INDEX early_reactions_sender ON early_reactions (sender);
CREATE INDEX early_changes_target ON early_changes (target);
