# MultiChat Pro

A light, native Windows client for several chat accounts at once. Rust and [Slint](https://slint.dev), no browser inside.

![Chat list and conversation](docs/screenshots/chat-light.png)

## Status

Early development.

- **WhatsApp:** login by QR code, chats, text, replies, reactions, edit, delete, profile pictures, notifications, tray.
- **Telegram:** the same features, with login by QR code or phone number. Tested against a simulated server only so far.
- **Planned:** contacts, photos and files, voice notes, calls, installer.

## Build

Needs Windows, stable Rust (MSVC) and the Visual Studio C++ build tools.

```powershell
cargo run --release -p app-ui
```

`--demo` starts the window with made-up data and no connection. `--data <folder>` keeps accounts in another folder than `%LOCALAPPDATA%\Multichat`.

### Telegram key

Telegram asks every app for its own API ID and hash. Create them once at <https://my.telegram.org/apps>, then either type them into the app when it asks, or put them in `telegram-keys.txt` before building:

```
api_id=
api_hash=
```

Git ignores that file. A build made with it contains the key, so do not share that build if the key should stay private.

## Layout

| Crate | Job |
|---|---|
| `crates/core` | Types and events the others share |
| `crates/engine` | WhatsApp connections |
| `crates/telegram` | Telegram connections |
| `crates/store` | SQLite storage, one database per account |
| `crates/notify` | Windows notifications |
| `crates/ui` | Window, tray and the app itself |

## Unofficial

Not affiliated with WhatsApp, Meta or Telegram. Their names and logos are their trademarks and only show which service an account belongs to. WhatsApp does not allow unofficial clients and may block accounts that use one.
