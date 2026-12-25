# Phase 1 Native Client Implementation Plan

> **For agentic workers:** execute with superpowers:subagent-driven-development. Tasks 1-3 touch separate crates and run in parallel; Task 4 joins them.

**Goal:** A Windows app that logs in several WhatsApp accounts by QR, shows chats and sends/receives text, with a UI that matches official WhatsApp, so RAM can be measured.

**Architecture:** `app-core` holds shared types. `app-engine` wraps whatsapp-rust and emits `Event`s into an `EventSink`. `app-store` persists them. `app-ui` (Slint) reads the store and commands the engine; it never sees whatsapp-rust types.

**Tech Stack:** Rust 2024, whatsapp-rust =0.9.0, Slint 1.19, rusqlite, Tokio.

**Spec:** docs/superpowers/specs/2026-12-25-native-whatsapp-client-design.md

## Global Constraints

- `crates/core/src/lib.rs` is the fixed contract. Do not change it; report a needed change instead.
- Stay inside your own crate folder. Do not edit the root `Cargo.toml`.
- Never log message text, phone numbers, JIDs, QR payloads or keys.
- No bulk send, auto-reply, scraping or other automation.
- Never connect to WhatsApp in a test. Real login happens only by the user's hand, with an extra number.
- No WhatsApp name, logo or asset files. Icons: open-source set, licence noted.
- One shared Tokio runtime for all accounts. One account's failure never affects another.
- Data: `%LOCALAPPDATA%\<app>\accounts\<id>\` with `session.db` and `chats.db`. Root path is always passed in.
- Use the shared `target/` with `-p <crate>`; do not commit to git.

## Review Focus

- Same message delivered twice: stored once, unread raised once (Task 2).
- Receipt arrives late or out of order: ticks never go backwards (Task 2).
- Sending while offline: message stays Pending and goes out on reconnect (Task 1).
- Very long, empty, Bangla and emoji names/messages: layout holds (Task 3).
- `%`, `_` and `"` in search: treated as plain text (Task 2).

### Task 1: Engine (`crates/engine`)

**Produces:**
```rust
pub struct Engine; // cheap to clone
impl Engine {
    pub fn new(rt: tokio::runtime::Handle, data_root: PathBuf, sink: Arc<dyn EventSink>) -> Self;
    /// Starts or resumes; emits Qr when unpaired. Starting a running account is a no-op.
    pub async fn start(&self, id: &AccountId) -> anyhow::Result<()>;
    pub async fn stop(&self, id: &AccountId);
    /// Unlinks from the phone, then stops. Does not delete local files.
    pub async fn logout(&self, id: &AccountId) -> anyhow::Result<()>;
    /// Emits Message(Pending) through the sink, sends, then emits Delivery. Returns the message id.
    pub async fn send_text(&self, id: &AccountId, chat: &ChatId, text: &str) -> anyhow::Result<String>;
    /// Re-sends stored pending messages, keeping their ids. The caller runs it on Connected.
    pub async fn resend(&self, id: &AccountId, pending: Vec<Message>) -> anyhow::Result<()>;
    pub async fn mark_read(&self, id: &AccountId, chat: &ChatId, messages: Vec<Message>) -> anyhow::Result<()>;
}
```
- [x] Mapping in `src/map.rs` as pure functions, tests first: text, extended text, edited/ephemeral wrappers, media placeholders (`Photo`, `Video`, `Voice message`, `Document`, `Sticker`), group sender, history sync conversation, receipts to `Delivery`, protocol messages with nothing to show give `None`.
- [x] Incoming live messages go through `InboundDurabilityHook` to `EventSink::handle`; a sink error returns `Err`, so there is no ack. Do not emit them again from `Event::Messages`.
- [x] Messages sent from the user's phone arrive as `from_me: true`.
- [x] Test: with a sink that fails, the hook returns `Err`. Test: send while offline emits `Message(Pending)` and not `Failed`.
- [x] `examples/two_accounts.rs`: takes a data folder and account ids, prints which account needs a scan and event kinds only (QR drawn in terminal is allowed).
- [x] `cargo test -p app-engine` and `cargo clippy -p app-engine --all-targets` pass.

### Task 2: Store (`crates/store`)

**Produces:**
```rust
pub struct Store; // one per account; Send + Sync
impl Store {
    pub fn open(path: &Path) -> anyhow::Result<Store>; // creates parent folders
    /// Applies Message, History, ChatName, ChatUnread, Delivery in one transaction each; other events are no-ops.
    /// Returns true only when a live message from someone else was new (caller notifies).
    pub fn apply(&self, event: &Event) -> anyhow::Result<bool>;
    pub fn chats(&self) -> anyhow::Result<Vec<Chat>>;                 // newest first
    pub fn search_chats(&self, text: &str) -> anyhow::Result<Vec<Chat>>; // name or message text
    pub fn messages(&self, chat: &ChatId, before: Option<(i64, String)>, limit: u32) -> anyhow::Result<Vec<Message>>; // oldest first; cursor (timestamp, id)
    pub fn unread_messages(&self, chat: &ChatId) -> anyhow::Result<Vec<Message>>;
    pub fn mark_read(&self, chat: &ChatId) -> anyhow::Result<()>;
    pub fn pending(&self) -> anyhow::Result<Vec<Message>>;            // from_me and Pending, oldest first
    pub fn total_unread(&self) -> anyhow::Result<u32>;
}
```
- [x] Unique key `(chat, sender, id)`. WAL, `synchronous=FULL`, page cache at most 1 MB per connection, schema version through `user_version`.
- [x] Tests first: duplicate message; history raises no unread; delivery only moves forward (Failed to Sent allowed); older message does not replace the chat preview; paging with equal timestamps loses and repeats nothing; reopen keeps data; nameless chat shows the part of the JID before `@`; Bangla search; `%`, `_`, `"` search.
- [x] `cargo test -p app-store` and clippy pass.

### Task 3: UI (`crates/ui`)

**Produces:** `ui/*.slint` split into theme, icons, rail, chat list, conversation, QR screen; `src/view.rs` with pure functions (time labels, date separators, QR image); `src/main.rs` running with sample data under `--demo`.
Task 4 consumes: window `AppWindow` with models `accounts`, `chats`, `messages`, properties `qr`, `connection`, `dark`, and callbacks `select-account(int)`, `add-account()`, `select-chat(string)`, `send(string)`, `search(string)`, `load-older()`.
- [x] Look: official WhatsApp Windows/Web, light and dark: panel, header and bubble colours, bubble tails, tick icons, spacing, list row height, unread badge, date chips, doodle-free plain wallpaper, input bar, empty state. Extra: account rail with unread count.
- [x] Behaviour: Enter sends, Shift+Enter new line, empty text not sent, Ctrl+1..9 account switch, list opens at the newest message, `load-older` keeps scroll position, only visible rows are built.
- [x] Demo data: 3 accounts, 200 chats, 500 messages, with Bangla juktakkhor, emoji, a 3000-character message, a very long name, an empty name.
- [x] Compare software and FemtoVG renderers in a release build: private working set, Bangla shaping, colour emoji. Pick one, record the numbers in `crates/ui/NOTES.md`.
- [x] Unit tests for `view.rs`; screenshots of light, dark and QR screens looked at by the implementer; clippy passes.

### Task 4: Join, measure

- [x] `src/app.rs`: opens every account under the data root, sink = store, then UI refresh through `slint::invoke_from_event_loop`; on Connected call `resend(pending)`; opening a chat marks it read in store and engine.
- [x] Test with a fake engine event stream: message to account A changes only A; LoggedOut shows QR and keeps chats.
- [ ] All tests and clippy pass; release build runs; user scans QR; measure private working set for 2 accounts with the window open, 10 minutes after history sync. Over 150 MB: find the cause and tell the user first.
