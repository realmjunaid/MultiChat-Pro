//! Signs in to one account by hand: `login <data folder>`
//! Asks for the API id and hash (from my.telegram.org), the phone number, the code and the password.
//! The QR code is only counted as an event: its content is a secret, and this goes on with the phone number.
//! Prints event kinds only. The folder then holds a session with full access to the account:
//! log out at the end, or delete the folder and end the session in an official app.

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use app_core::{AccountId, Event, EventSink, LoginStep};
use app_telegram::{ApiKeys, Engine, Error};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

enum Signal {
    Step(LoginStep),
    Connected,
    LoggedOut,
}

struct Printer(UnboundedSender<Signal>);

impl EventSink for Printer {
    fn handle(&self, _: &AccountId, event: Event) -> Result<()> {
        let (kind, signal) = match event {
            Event::Login(step) => ("Login", Some(Signal::Step(step))),
            Event::Connected { .. } => ("Connected", Some(Signal::Connected)),
            Event::LoggedOut => ("LoggedOut", Some(Signal::LoggedOut)),
            Event::Disconnected => ("Disconnected", None),
            Event::Message(_) => ("Message", None),
            Event::History(_) => ("History", None),
            Event::ChatName { .. } => ("ChatName", None),
            Event::ChatUnread { .. } => ("ChatUnread", None),
            Event::ChatMuted { .. } => ("ChatMuted", None),
            Event::ChatMoved { .. } => ("ChatMoved", None),
            Event::Delivery { .. } => ("Delivery", None),
            Event::Reaction { .. } => ("Reaction", None),
            Event::Edited { .. } => ("Edited", None),
            Event::Deleted { .. } => ("Deleted", None),
            Event::Renumbered { .. } => ("Renumbered", None),
            Event::AvatarChanged { .. } => ("AvatarChanged", None),
            Event::Qr(_) => ("Qr", None),
        };
        println!("{kind}");
        if let Some(signal) = signal {
            self.0.send(signal)?;
        }
        Ok(())
    }
}

/// The keyboard, on a plain thread: a read that waits there would keep the runtime from ending.
struct Keyboard {
    ask: UnboundedSender<(String, bool)>,
    lines: UnboundedReceiver<Result<String>>,
}

impl Keyboard {
    fn new() -> Keyboard {
        let (ask, mut asked) = unbounded_channel::<(String, bool)>();
        let (answer, lines) = unbounded_channel();
        std::thread::spawn(move || {
            while let Some((prompt, secret)) = asked.blocking_recv() {
                if answer.send(read(&prompt, secret)).is_err() {
                    return;
                }
            }
        });
        Keyboard { ask, lines }
    }

    async fn line(&mut self, prompt: &str, secret: bool) -> Result<String> {
        self.ask.send((prompt.to_owned(), secret))?;
        self.lines.recv().await.context("no keyboard")?
    }
}

fn read(prompt: &str, secret: bool) -> Result<String> {
    print!("{prompt}: ");
    std::io::stdout().flush()?;
    let hidden = if secret { Some(console::Hidden::new()?) } else { None };
    let mut line = String::new();
    let count = std::io::stdin().lock().read_line(&mut line)?;
    if hidden.is_some() {
        println!();
    }
    ensure!(count > 0, "the input ended");
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}

#[cfg(windows)]
mod console {
    use std::ffi::c_void;

    use anyhow::{Result, ensure};

    const STD_INPUT_HANDLE: u32 = -10i32 as u32;
    const ENABLE_ECHO_INPUT: u32 = 4;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(kind: u32) -> *mut c_void;
        fn GetConsoleMode(console: *mut c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(console: *mut c_void, mode: u32) -> i32;
    }

    /// What is typed does not show until this is dropped.
    pub struct Hidden(u32);

    impl Hidden {
        pub fn new() -> Result<Hidden> {
            let mut mode = 0;
            // SAFETY: plain calls; `mode` outlives them, and a bad handle only makes them return 0.
            let done = unsafe {
                let input = GetStdHandle(STD_INPUT_HANDLE);
                GetConsoleMode(input, &mut mode) != 0 && SetConsoleMode(input, mode & !ENABLE_ECHO_INPUT) != 0
            };
            ensure!(done, "run this in a console window: secrets cannot be hidden here");
            Ok(Hidden(mode))
        }
    }

    impl Drop for Hidden {
        fn drop(&mut self) {
            // SAFETY: as above.
            unsafe { SetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), self.0) };
        }
    }
}

#[cfg(not(windows))]
mod console {
    pub struct Hidden;

    impl Hidden {
        pub fn new() -> anyhow::Result<Hidden> {
            anyhow::bail!("secrets can be hidden on Windows only")
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let folder = std::env::args().nth(1).map(PathBuf::from).context("usage: login <data folder>")?;
    let mut keyboard = Keyboard::new();
    let id = keyboard.line("API id", false).await?.trim().parse().ok().context("the API id is a number")?;
    let hash = keyboard.line("API hash (hidden)", true).await?.trim().to_owned();

    let (signal, mut signals) = unbounded_channel();
    let runtime = tokio::runtime::Handle::current();
    // Nothing is stored here, so a deletion without a chat finds nothing.
    let engine = Engine::new(runtime, folder, Arc::new(Printer(signal)), Arc::new(|_, _| Vec::new()));
    let account = AccountId("t1".to_owned());
    engine.start(&account, ApiKeys { id, hash }).await?;
    engine.use_phone(&account).await?;

    let mut step = None;
    loop {
        // After an error without a new step, the last one is asked again.
        match signals.try_recv() {
            Ok(Signal::Step(next)) => step = Some(next),
            Ok(Signal::Connected) => break,
            Ok(Signal::LoggedOut) => return Ok(()),
            Err(_) if step.is_none() => match signals.recv().await {
                Some(Signal::Step(next)) => step = Some(next),
                Some(Signal::Connected) => break,
                Some(Signal::LoggedOut) | None => return Ok(()),
            },
            Err(_) => {}
        }
        // More steps may wait; only the newest counts.
        if !signals.is_empty() {
            continue;
        }
        let result = match &step {
            Some(LoginStep::Phone) => {
                let phone = keyboard.line("Phone number with country code", false).await?;
                engine.submit_phone(&account, &phone).await
            }
            Some(LoginStep::Code { .. }) => {
                let code = keyboard.line("Code", false).await?;
                engine.submit_code(&account, &code).await
            }
            Some(LoginStep::Password { hint, .. }) => {
                let hint = if hint.is_empty() { String::new() } else { format!(", hint: {hint}") };
                let password = keyboard.line(&format!("Password (hidden{hint})"), true).await?;
                engine.submit_password(&account, &password).await
            }
            None => continue,
        };
        match result {
            // The next step, or Connected, comes as an event.
            Ok(()) => step = None,
            Err(error) => {
                println!("{error}");
                if error.downcast_ref() == Some(&Error::BadKeys) {
                    engine.stop(&account).await;
                    return Ok(());
                }
            }
        }
    }

    let answer = keyboard.line("Signed in. Enter stops, \"logout\" also ends the session\n", false).await?;
    if answer.trim() == "logout" {
        engine.logout(&account).await?;
    }
    engine.stop(&account).await;
    Ok(())
}
