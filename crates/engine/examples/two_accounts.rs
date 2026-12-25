//! Links several accounts by hand: `two_accounts <data folder> <account id>...`
//! Prints event kinds only. Use extra numbers: this is an unofficial client.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, anyhow, ensure};
use app_core::{AccountId, Event, EventSink};
use app_engine::Engine;
use qrcode::QrCode;
use qrcode::render::unicode::Dense1x2;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

struct Printer(UnboundedSender<AccountId>);

impl EventSink for Printer {
    fn handle(&self, account: &AccountId, event: Event) -> Result<()> {
        let kind = match event {
            Event::Qr(code) => {
                let picture = QrCode::new(code).map_err(|_| anyhow!("QR data too long"))?.render::<Dense1x2>().build();
                println!("[{}] needs a scan:\n{picture}", account.0);
                return Ok(());
            }
            Event::Connected { .. } => "Connected",
            Event::Disconnected => "Disconnected",
            Event::LoggedOut => "LoggedOut",
            Event::Message(_) => "Message",
            Event::History(_) => "History",
            Event::ChatName { .. } => "ChatName",
            Event::ChatUnread { .. } => "ChatUnread",
            Event::Delivery { .. } => "Delivery",
            Event::Reaction { .. } => "Reaction",
            Event::Edited { .. } => "Edited",
            Event::Deleted { .. } => "Deleted",
            Event::ChatMuted { .. } => "ChatMuted",
            Event::AvatarChanged { .. } => "AvatarChanged",
            Event::ChatMoved { .. } => "ChatMoved",
            Event::Renumbered { .. } => "Renumbered",
            Event::Login(_) => "Login",
        };
        println!("[{}] {kind}", account.0);
        if kind == "LoggedOut" {
            self.0.send(account.clone())?;
        }
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let folder = args.next().map(PathBuf::from);
    let accounts: Vec<_> = args.map(AccountId).collect();
    ensure!(folder.is_some() && !accounts.is_empty(), "usage: two_accounts <data folder> <account id>...");

    let (restart, mut restarts) = unbounded_channel();
    let runtime = tokio::runtime::Handle::current();
    let engine = Engine::new(runtime, folder.unwrap_or_default(), Arc::new(Printer(restart)));
    for account in &accounts {
        engine.start(account).await?;
    }
    println!("Press Enter to stop.");
    // A plain thread: a read that waits on the keyboard would keep the runtime from ending.
    let (stop, mut stopped) = unbounded_channel();
    std::thread::spawn(move || {
        let _ = std::io::stdin().read_line(&mut String::new());
        let _ = stop.send(());
    });
    loop {
        tokio::select! {
            Some(account) = restarts.recv() => engine.start(&account).await?,
            _ = stopped.recv() => break,
        }
    }
    for account in &accounts {
        engine.stop(account).await;
    }
    Ok(())
}
