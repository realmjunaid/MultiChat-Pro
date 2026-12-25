# MultiChat Pro: next steps

A handoff for the AI agent or developer who builds the next phases. Read this file first, then the
documents under "Read before you start". State of 26 December 2026, version 0.1.1, commit `f6485a8`.

**Give one phase to one agent at a time.** Every phase ends in something the owner can use and test.

| # | Phase | Service | Size | Main risk |
|---|---|---|---|---|
| 1 | [New chat, contacts, profile panel](#phase-1-new-chat-contacts-and-profile-panel) | both | medium | number lookups that look like spam |
| 2 | [Photos, files, HD, voice notes](#phase-2-photos-files-and-voice-notes) | both | large | memory use |
| 3 | [Voice call, 1:1](#phase-3-voice-call-11) | WhatsApp | large | may not work with every phone |
| 4 | [Video call, 1:1](#phase-4-video-call-11) | WhatsApp | large | H.264 and camera on Windows |
| 5 | [Telegram extras](#phase-5-telegram-extras) | Telegram | medium | many small features |
| 6 | [Installer and auto-update](#phase-6-installer-and-auto-update) | app | small | unsigned program |

Before phase 1, do the [open checks](#open-checks). They are small, and one may reveal a bug.

## The product in short

A native Windows client for several WhatsApp and Telegram accounts in one window. What the owner asked for:

- Super light and super fast. This comes before features.
- Look and behaviour as close as possible to the official WhatsApp for Windows, for both services. Polished, animated, premium.
- English UI. The owner writes romanized Bangla; answer them in the same.

| Target | Limit | Measured |
|---|---|---|
| Memory, 3 accounts, window open | under 50 MB private | 12.6 to 15.7 MB with 2 connected WhatsApp accounts |
| Memory in the tray | under 30 MB | 9.3 MB with no account logged in |
| CPU when idle | about 0% | 0% |
| Opening a chat, switching account | under 100 ms | not measured with real accounts |

Measure again after each phase. If a feature breaks a target, fix that before going on.

## What works now

- **WhatsApp:** QR login, chat list, history, text, replies, reactions, edit, delete, search, read ticks, unread counts, profile pictures, notifications, tray.
- **Telegram:** the same, with login by QR code or phone number. It has only run against a simulated server.
- **Rail on the left:** WhatsApp logo, its accounts, "+", a line, Telegram logo, its accounts, "+", and Settings at the bottom. The logos are headings, not buttons. Accounts show their own picture and unread count, and no letters.
- **Settings:** light or dark theme, and About.

## Read before you start

| File | What is in it |
|---|---|
| [Design](docs/superpowers/specs/2026-12-25-native-whatsapp-client-design.md) | Goals, look, memory rules, all phases (in romanized Bangla) |
| [Phase 1 plan](docs/superpowers/plans/2026-12-25-phase-1-native-client.md), [phase 2 plan](docs/superpowers/plans/2026-12-25-phase-2-notify-reply.md), [Telegram plan](docs/superpowers/plans/2026-12-25-telegram.md) | Finished work, with the interfaces and rules it set |
| [UI notes](crates/ui/NOTES.md) | Why the software renderer, what animations cost, rules for list rows |
| [README](README.md) | How to build, the Telegram key, crate layout |

The phase numbers in the older documents differ from the ones here. This file has the current order.

## How the code fits together

```
WhatsApp server <-> crates/engine   --\                     /--> crates/store  (SQLite, one per account)
                                       > Event -> app.rs --<
Telegram server <-> crates/telegram --/                     \--> window, notifications
```

- `crates/core`: shared types. Both engines report through `Event` and the `EventSink` trait. An event is stored before the server is told it arrived.
- `crates/ui/src/service.rs`: the `Engine` enum hides which service an account uses. A feature for both services gets one method here.
- `crates/ui/src/app.rs`: joins everything. `State` lives on the UI thread; network work runs on Tokio and comes back through `post`.
- `crates/ui/src/avatars.rs`: fetches pictures one at a time and only for rows on screen. Follow this pattern for thumbnails.
- `crates/ui/src/demo.rs`: made-up data for `--demo`, UI tests and screenshots. Every new screen needs demo data.
- `crates/ui/ui/*.slint`: the window. Sizes, colours and motion times are in `theme.slint`.
- Addresses: WhatsApp uses `...@s.whatsapp.net`, `@lid` and `@g.us`. Telegram uses `...@user.tg`, `@group.tg` and `@channel.tg`.

User data is in `%LOCALAPPDATA%\Multichat`. The folder keeps that old name on purpose.

## Rules

**Privacy and accounts**
1. Never open, copy or change the owner's data folder. Develop with `--demo` or `--data <empty folder>`. Use a real account only when the owner agrees to that test.
2. Never write message text, names, numbers, addresses, QR codes, keys, login codes or passwords to a log, a commit or a chat. The GitHub repository is public.
3. The Telegram API ID and hash stay in `telegram-keys.txt` (ignored by Git) or in the app. Never use another app's keys.
4. No bulk messages, auto-replies, number lists or scraping. WhatsApp does not allow unofficial clients and may block the account, so keep requests few and slow.
5. Do not stop the owner's running app. Ask first.
6. A change of the database format needs a migration, a test for it, and a backup of the owner's data before the first run. Older versions cannot read the new format.

**Dependencies**
- Keep `whatsapp-rust` at `=0.9.0` and the `grammers-*` crates at `=0.12.0`.
- Only one SQLite may be linked: `sqlite-storage` of `grammers-session` stays off.
- Never turn on the `log` feature of `tracing`, or `tracing-pii`. Library traces contain message content.
- No browser engine, and only the software renderer. OpenGL added about 30 MB.

**Interface**
- Do not show a button for something that does not work yet.
- In a list row, an `animate` binding may read the pointer only, never the row's data. No `opacity` on messages.
- All movement must stop when Windows' "Animation effects" is off (`Motion.on`).

**This PC**
- 16 GB of memory. Run one `cargo` build at a time and leave `jobs = 4` in `.cargo/config.toml`. Parallel builds have run it out of memory.
- A full release build takes about 15 minutes, a small change about 5.

## Open checks

- [ ] **Telegram with a real account.** The owner adds their API ID and hash, then scans the QR code. Check login, two-step password, chat list, sending, replies, reactions, notifications and pictures.
- [ ] **WhatsApp history.** Ask the owner whether every account shows all the chats their phone has. If one shows only a few, find out whether the first history sync was cut short.
- [ ] **Real use.** Notifications, clicking one, reply, edit, delete, typing with a Bangla keyboard.
- [ ] **Channels.** Every Telegram channel is read-only, also for its admins. Admins should be able to post.

## Phase 1: New chat, contacts and profile panel

**Goal:** start a chat with a new number, save a contact, and see who a chat is with.

**What the user sees**
- [ ] A "New chat" button above the chat list. It opens a panel over the list with a search field, "New contact" and the known contacts.
- [ ] Typing a number offers "Chat with +880…". The number is looked up once, on click, never while typing.
- [ ] "New contact": name and number. An existing contact can be renamed.
- [ ] Clicking the name above a chat opens a panel on the right. Esc closes it.
  - Person: large picture, name, number or username, about text, mute, groups in common, block.
  - Group: picture, name, description, members with an admin mark, mute, leave.
- [ ] Block and leave ask for confirmation.

**Where to start**

| Need | WhatsApp (`whatsapp-rust`) | Telegram (`grammers-tl-types`) |
|---|---|---|
| Look up | `is_on_whatsapp` | `contacts.resolvePhone`, `contacts.resolveUsername` |
| Save contact | `save_contact`, `remove_contact` | `contacts.importContacts`, `contacts.addContact` |
| Person details | `get_user_info` | `users.getFullUser` |
| Group details | `fetch_metadata` | `messages.getFullChat`, `channels.getFullChannel` |
| Mute | `mute_chat_until`, `unmute_chat` | `account.updateNotifySettings` |
| Block | `block`, `unblock`, `is_blocked` | `contacts.block`, `contacts.unblock` |
| Leave | `leave` | `messages.deleteChatUser`, `channels.leaveChannel` |

- Add a `Profile` type to `crates/core` and a `profile` method to both engines and to `service.rs`.
- The store already keeps names of people without messages, but `Store::chats` lists only chats with messages. Contacts need their own query.
- An empty chat must be able to open. Today `State::open` in `app.rs` closes a chat the store does not list.
- Fetch the large picture only when the panel opens, and drop it when the panel closes.

**Done when**
- [ ] A chat can be started with a saved contact and with a new number, on both services.
- [ ] A number without an account gives a clear message.
- [ ] A group with 1,000 members opens without a pause, and its members' pictures load only when visible.
- [ ] Opening the same panel again within a few minutes sends no new request.

## Phase 2: Photos, files and voice notes

**Goal:** send and receive media as in the official WhatsApp.

Build it in this order. Each part can be used by itself.

**2a. Receive**
- [ ] Photos and videos show the small preview that comes with the message, then load on click. Files show name and size.
- [ ] Photo viewer with zoom, next, previous and save.
- [ ] Progress and cancel for each download.

**2b. Send photos, videos and files**
- [ ] Attach menu, drag and drop, and Ctrl+V.
- [ ] A preview before sending, with a caption and several photos at once.
- [ ] An **HD button** in the preview: standard or HD quality.
- [ ] Upload progress, cancel, and try again after an error.

**2c. Voice notes**
- [ ] Record with the microphone button: time, waveform, pause, delete, listen before sending.
- [ ] Play received ones at 1x, 1.5x and 2x.

**Where to start**
- WhatsApp: `download_to_writer`, and `upload_stream` for large files. Telegram: `upload.getFile`, `upload.saveFilePart`, `upload.saveBigFilePart`, `messages.sendMedia`.
- `Kind` in `crates/core` already tells photo, video, voice and document apart. Messages now hold only a placeholder such as "Photo". The keys needed to download are not stored, so this phase needs a database migration, and older messages may stay placeholders.
- Use Windows' own parts for camera formats, video frames and sound (Media Foundation, WASAPI). WhatsApp voice notes are Ogg with Opus.

**Done when**
- [ ] A 100 MB file can be sent and received without memory growing with the file's size.
- [ ] Scrolling through a chat with 200 photos keeps the app under 50 MB.
- [ ] A photo and a voice note sent from the app open correctly on Android and on iPhone.
- [ ] Damaged or huge files cause an error message, not a crash.

## Phase 3: Voice call, 1:1

**Goal:** make and take WhatsApp voice calls.

> **Test first, build later.** The library supports calls but does not promise that they work with every device. Before any interface, write a small example program and make one real call with the owner. If there is no clear sound in both directions, stop and tell the owner.

- [ ] Example program: call, accept, talk, hang up. Test with Android and iPhone.
- [ ] Call button above the chat. It appears only now.
- [ ] Incoming call window with accept and reject, a ring tone and a notification, also from the tray.
- [ ] During a call: time, mute, microphone and speaker choice, hang up.
- [ ] Missed calls show in the chat.
- [ ] Only one call at a time across all accounts.

**Where to start**
- Turn on the `voip` feature of `whatsapp-rust` and read `src/voip/facade.rs`: `call`, `accept`, `reject_call`, `set_muted`, `hangup_local`. Incoming calls arrive as `Event::IncomingCall`.
- Check first that the feature's Opus dependency builds with MSVC and with the static runtime that `scripts/release.ps1` uses.
- Use WASAPI for sound, with echo cancellation from Windows.

**Done when**
- [ ] A 10-minute call has clear sound both ways, and hanging up ends it on both sides.
- [ ] Unplugging the headset during a call does not end it.
- [ ] Memory and CPU return to their old values after the call.

**Telegram calls** are not in the library in use. Building them means adding Telegram's own call system. Do not promise them; ask the owner after WhatsApp calls work.

## Phase 4: Video call, 1:1

Start only when voice calls work well.

- [ ] Own camera and the other person's video in one window, camera on and off, switch camera.
- [ ] Change from voice to video during a call.
- [ ] The library takes and gives H.264 frames (`start_video`, `accept_video`, `stop_video`). Encode and decode with Media Foundation, so that no `ffmpeg` is needed.

**Done when**
- [ ] Video runs smoothly for 10 minutes in both directions with an Android phone and an iPhone.
- [ ] The camera light goes off as soon as the call or the video ends.

## Phase 5: Telegram extras

Each line is a task of its own. Suggested order:

- [ ] Forward, pin, archive and drafts
- [ ] Chat folders (`messages.getDialogFilters`)
- [ ] Stickers and GIFs (`messages.getStickerSet`)
- [ ] Bot buttons (`messages.getBotCallbackAnswer`)
- [ ] Groups with topics
- [ ] Albums (`messages.sendMultiMedia`) and polls
- [ ] Silent and scheduled messages

Forward, pin and archive also exist in WhatsApp. Build them for both. Secret chats are not in the library.

## Phase 6: Installer and auto-update

- [ ] An installer without administrator rights, with a Start menu entry and an uninstaller that asks whether to keep the chats.
- [ ] "Start with Windows" in Settings, off by default.
- [ ] Update check against GitHub Releases. Verify the download with a signature, not only a checksum, and ask before installing.
- [ ] Tell the owner about code signing. Without a certificate, Windows warns at the first start.

## Finishing a phase

1. Add tests with each change, then run:

   ```powershell
   cargo test --workspace
   cargo clippy --workspace --all-targets -- -D warnings
   ```

2. Remake the screenshots and look at them in light and dark, and at the smallest window size:

   ```powershell
   cargo run -p app-ui --example screenshots -- docs/screenshots
   ```

3. Raise the version in `Cargo.toml` and build the release:

   ```powershell
   scripts\release.ps1
   ```

   Use this script for anything that is published. A plain `cargo build` puts the paths and user name of this PC into the program.

4. Measure memory and CPU with real accounts, together with the owner.
5. Update `README.md` and tick the boxes in this file.
6. Check that no key or database is staged, then push to both `origin` (GitHub, public) and `gitlab` (private).
7. Publish a release only when the owner says so. If `telegram-keys.txt` is filled in, the program contains that key: ask before publishing such a build.

## A prompt to start with

> Read `NEXT_STEPS.md` in this project and follow its rules. Do the open checks that need no real account, then build Phase 1. Write a short plan first and show it to me. Do not use my real accounts without asking. Answer me in romanized Bangla.
