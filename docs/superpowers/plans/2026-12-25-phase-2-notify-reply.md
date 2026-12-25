# Phase 2: Notifications and Replies Implementation Plan

> **For agentic workers:** execute with superpowers:subagent-driven-development. Tasks 1-4 touch separate crates and run in parallel; Task 5 joins them.

**Goal:** Daily use: Windows notifications, tray, reply, reactions, edit, delete and profile pictures.
**Spec:** docs/superpowers/specs/2026-12-25-native-whatsapp-client-design.md (Dhap 2)
**Contract:** `crates/core/src/lib.rs`, already extended. Read it first; do not change it.

## Global Constraints

Those of docs/superpowers/plans/2026-12-25-phase-1-native-client.md still hold, plus:
- The user has real accounts linked. Never open, read, copy or change `%LOCALAPPDATA%\Multichat`, never start the app without `--demo`, never stop a running `app-ui.exe`. Its `target\release\app-ui.exe` is locked while it runs: use dev builds, or a release build with its own `--target-dir` inside your scratch folder.
- Nothing is ever sent, reacted to, edited or deleted without a direct user action.

- Profile pictures are asked for only when a row is on screen, one at a time per account, never for the whole chat list: mass lookups look like scraping and can get a number banned.

## Review Focus

- Reaction, edit or deletion that arrives before its message, or twice, or out of order (Task 2).
- Database from phase 1 with thousands of messages opens and keeps everything (Task 2).
- Reconnecting after hours offline: no flood of notifications (Tasks 4, 5).
- Reply to a message that was deleted, is very long, or is a photo (Tasks 1, 3).
- Edit or delete while offline: the user is told and the text is not lost (Task 5).

### Task 1: Engine

- [ ] `send_text(.., reply_to)`: quotes the message; the emitted `Message` carries `quote`. `resend` rebuilds the quote from `Message::quote`.
- [ ] `react`, `edit`, `delete` as documented in `lib.rs`; each emits its event only after the server accepted. `edit` and `delete` refuse messages that are not `from_me`.
- [ ] Incoming replies fill `quote` (live and history). Incoming reactions, edits and deletions, from others and from the user's phone, become `Reaction`, `Edited`, `Deleted` through the durability hook, so no ack before they are stored. Edits are no longer emitted as `Message`. A deletion by a group admin counts too. A deletion or edit is accepted only from the message's own sender (or a group admin for deletion).
- [ ] History: reactions, edited text and deleted messages come out the same way, after the messages they name.
- [ ] `avatar` as documented, preview size only, one request at a time per account with at least 300 ms between them; hidden or missing gives `Avatar::None`, network trouble gives an error. Picture updates from the server become `AvatarChanged`.
- [ ] Mute state from app state sync becomes `ChatMuted`; also in history when given.
- [ ] `target.sender` has the same canonical form as `Message::sender`; test for own and other messages, direct and group, LID and phone number.

### Task 2: Store

- [ ] Schema version 2 by a real migration from 1. Test with a version 1 file built by the old `schema.sql` text kept in the test.
- [ ] `Reaction`: one per sender and message, newest timestamp wins, `None` removes. `Edited`: newest timestamp wins, body, search index and `edited` change. `Deleted`: body and quote are wiped from the table and the search index, reactions are removed, `deleted` is set; later edits, reactions or a late copy of the message do not bring text back.
- [ ] Each of these may come before its message: keep it (bounded, as early receipts are) and apply it on arrival.
- [ ] `messages`, `unread_messages`, `pending` fill `quote`, `reactions`, `edited`, `deleted`. No query per message.
- [ ] `chats` fills `last_from_me`, `last_delivery`, `last_sender_name`, `last_deleted`, `muted_until`. `ChatMuted` is stored.
- [ ] New: `pub fn chat(&self, id: &ChatId) -> anyhow::Result<Option<Chat>>`; `pub fn message(&self, key: &MessageKey) -> anyhow::Result<Option<Message>>`.
- [ ] Reactions, edits and deletions raise no unread and `apply` returns false for them. Timing test: no call more than twice as slow as before.

### Task 3: UI (`crates/ui`, not `src/app.rs`, `src/main.rs`, `tests/app.rs`)

- [ ] Look and behave as official WhatsApp: quoted block in the bubble (colour bar, name or "You", at most 3 lines) and above the input while replying, with close button and Esc; hover arrow and right-click menu on a bubble: Reply, React (six quick emoji and the panel), Copy, Edit (own, under 15 minutes old), Delete for everyone (own, under 2 days, with a confirm dialog); reaction pill under the bubble with count; "Edited" label; "This message was deleted" in italics with icon; edit mode in the input bar.
- [ ] Clicking a quote scrolls to the message when it is loaded and highlights it briefly.
- [ ] Chat list preview: tick for own messages, "Name: " in groups, deleted text, muted icon.
- [ ] Profile pictures, round, in the chat list, conversation header and beside group senders; the default silhouette until one is there. New `src/avatars.rs`: `Avatars::new(folder, fetch)` where `fetch` is a callback `Fn(jid, known_tag)` that Task 5 connects; `get(jid) -> Image`, called only for rows on screen (a lazy model for the chat list), returns at once and asks for a missing or older than 7 days picture; `answer(jid, Result<Avatar>)`; `stale(jid)`. Disk cache of the JPEG and tag, "none" remembered too, errors retried after 10 minutes at the earliest. Decoded pictures kept: at most 100, scaled to 98 px, least recently used go first. Corrupt files and odd JIDs (path characters) are harmless. Changing a picture repaints only its rows.
- [ ] A small toast line in the window for errors: `show-notice(string)`.
- [ ] Model functions in `timeline.rs`: `update(&Message)` replaces the row of the same key. New callbacks carry the message id and sender, so that Task 5 can find it in the store.
- [ ] Demo data and screenshots for each; headless tests for reply, edit, delete with confirm, react, Esc.

### Task 4: Notifications (`crates/notify`, new)

- [ ] `Notifier::new(app_id, app_name, on_click)`, `show(account, chat, title, body)`, `clear(account, chat)`; one toast per chat, replaced by newer ones; click gives account and chat back.
- [ ] Text is XML-escaped. Works without installer. Failure to notify never stops the app.

### Task 5: Join (`app.rs`, `main.rs`)

- [ ] Reply, react, edit, delete wired; open chat updates live; offline errors use `show-notice` and return the text.
- [ ] Avatars: folder `accounts/<id>/avatars`, fetch through the engine, `AvatarChanged` marks stale. Switching accounts drops the decoded pictures.
- [ ] Notify only for new live messages, not in a muted chat, not when that chat is open in front, and not for messages older than 10 minutes (offline backlog).
- [ ] Close button hides to the tray; tray menu Open and Quit; tray click opens; second start shows the running window.
- [ ] Tests for the notify rules, all tests and clippy, RAM in tray and with window.
