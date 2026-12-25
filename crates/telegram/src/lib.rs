//! Telegram connections of all Telegram accounts, behind the types of `app-core`.

mod account;
mod feed;
mod login;
mod map;
mod outbox;
mod qr;
mod session;
mod wire;

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result, ensure};
use app_core::{AccountId, Avatar, ChatId, Delivery, EventSink, Message, MessageKey};
use tokio::runtime::Handle;

use account::{Account, Running, Shared};

/// The user's own keys from my.telegram.org.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKeys {
    pub id: i32,
    pub hash: String,
}

impl fmt::Debug for ApiKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKeys(..)")
    }
}

/// All stored messages of an account with this id, for updates that name no chat.
/// Called from blocking threads.
pub type Lookup = Arc<dyn Fn(&AccountId, &str) -> Vec<MessageKey> + Send + Sync>;

/// Errors that the user can do something about. The methods of `Engine` return them inside `anyhow::Error`:
/// `error.downcast_ref::<app_telegram::Error>()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// Not a phone number.
    WrongPhone,
    /// Telegram banned this number.
    Banned,
    /// Telegram has no account for this number. It has to be made in an official app.
    NoAccount,
    WrongCode,
    /// The code is too old: the login is back at the phone number.
    ExpiredCode,
    WrongPassword,
    /// The API id and hash do not belong together, or are blocked.
    BadKeys,
    /// Try again after this many seconds; `None` when the server does not say.
    TooMany { seconds: Option<u32> },
    /// No connection. Nothing was queued.
    Offline,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::WrongPhone => "the phone number is not valid",
            Self::Banned => "the phone number is banned",
            Self::NoAccount => "there is no account for this phone number",
            Self::WrongCode => "the code is wrong",
            Self::ExpiredCode => "the code has expired",
            Self::WrongPassword => "the password is wrong",
            Self::BadKeys => "the API id or hash is not valid",
            Self::TooMany { seconds: Some(seconds) } => return write!(f, "too many tries: wait {seconds} seconds"),
            Self::TooMany { seconds: None } => "too many tries: wait before trying again",
            Self::Offline => "no connection",
        })
    }
}

impl std::error::Error for Error {}

type Slot = Arc<tokio::sync::Mutex<Option<Running>>>;

/// Cheap to clone. Its methods may be awaited from any executor: the work runs on the given runtime,
/// and goes on when the returned future is dropped. Costs nothing until an account is started.
#[derive(Clone)]
pub struct Engine {
    runtime: Handle,
    shared: Arc<Shared>,
    /// Each account has its own lock, so a slow start or stop never blocks another account.
    slots: Arc<Mutex<HashMap<AccountId, Slot>>>,
}

impl Engine {
    pub fn new(rt: Handle, data_root: PathBuf, sink: Arc<dyn EventSink>, lookup: Lookup) -> Self {
        Self::with_shared(rt, Shared { root: data_root, sink, lookup, dial: Arc::new(wire::Network) })
    }

    fn with_shared(runtime: Handle, shared: Shared) -> Self {
        Self { runtime, shared: Arc::new(shared), slots: Arc::default() }
    }

    /// Starts or resumes the account; emits Qr when it is not signed in. Does nothing when it is running.
    /// A new code replaces each one that ends. After about 5 minutes they stop with Disconnected;
    /// this or `use_qr` brings new ones. A scan leads to Connected, or to Login(Password) first.
    /// Fails with `Error::BadKeys` when Telegram refuses the keys; call it again with others.
    /// Other keys take effect only while the account is not signed in.
    /// After LoggedOut, call it again for a new login.
    pub async fn start(&self, id: &AccountId, keys: ApiKeys) -> Result<()> {
        let safe = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        ensure!((1..=64).contains(&id.0.len()) && id.0.chars().all(safe), "account id is not folder-safe");
        let (slot, shared, id) = (self.slot(id), self.shared.clone(), id.clone());
        self.run(async move {
            let mut slot = slot.lock().await;
            if let Some(running) = slot.take_if(|running| running.account.has_ended() || running.account.wants_other(&keys)) {
                running.close().await;
            }
            let running = match &mut *slot {
                Some(running) => running,
                empty => empty.insert(Running::open(shared, id, keys).await?),
            };
            let first = running.account.resume_codes();
            // The user may stop it or choose the phone number meanwhile.
            drop(slot);
            qr::first_answer(first).await
        })
        .await
    }

    /// Stops the QR codes and emits Login(Phone).
    pub async fn use_phone(&self, id: &AccountId) -> Result<()> {
        self.with_account(id, async move |account| account.use_phone().await).await
    }

    /// Back to QR codes, also after they ran out. Does nothing while they are shown.
    pub async fn use_qr(&self, id: &AccountId) -> Result<()> {
        self.with_account(id, async move |account| {
            ensure!(!account.is_signed_in(), "already signed in");
            qr::first_answer(account.show_codes()).await
        })
        .await
    }

    /// Asks Telegram to send a login code, then emits Login(Code). Also for a corrected number.
    /// These three fail with `Error` when the user can act on it.
    pub async fn submit_phone(&self, id: &AccountId, phone: &str) -> Result<()> {
        let phone = phone.to_owned();
        self.with_account(id, async move |account| account.submit_phone(&phone).await).await
    }

    /// Signs in, or emits Login(Password) for an account with two-step verification.
    /// A wrong code emits Login(Code) again, an expired one Login(Phone); both are also errors.
    pub async fn submit_code(&self, id: &AccountId, code: &str) -> Result<()> {
        let code = code.to_owned();
        self.with_account(id, async move |account| account.submit_code(&code).await).await
    }

    /// Signs in, also after a scan. A wrong password emits Login(Password) again and is also an error.
    pub async fn submit_password(&self, id: &AccountId, password: &str) -> Result<()> {
        let password = password.to_owned();
        self.with_account(id, async move |account| account.submit_password(password).await).await
    }

    /// Returns after the account's last event was handled.
    pub async fn stop(&self, id: &AccountId) {
        let slot = self.slot(id);
        let stopped = self.run(async move {
            let mut slot = slot.lock().await;
            if let Some(running) = slot.take() {
                running.close().await;
            }
            Ok(())
        });
        if stopped.await.is_err() {
            log::error!("account did not stop cleanly");
        }
    }

    /// Ends the session at Telegram, then stops. Forgets the session but keeps the stored chats.
    /// While offline it changes nothing and returns an error.
    pub async fn logout(&self, id: &AccountId) -> Result<()> {
        let slot = self.slot(id);
        self.run(async move {
            let mut slot = slot.lock().await;
            let account = &slot.as_ref().context("account is not running")?.account;
            ensure!(!account.is_signed_in() || account.has_ended() || account.is_online(), Error::Offline);
            match slot.take() {
                Some(running) => running.logout().await,
                None => Ok(()),
            }
        })
        .await
    }

    /// Emits Message(Pending) through the sink, sends, then emits Renumbered and Delivery.
    /// Returns the first id, `r` and a number; the methods below accept it as long as the account runs.
    /// Offline is not an error: the message stays Pending until `resend`.
    /// `reply_to` must be from the same chat. When it was deleted meanwhile, the text goes out without a quote.
    pub async fn send_text(
        &self,
        id: &AccountId,
        chat: &ChatId,
        text: &str,
        reply_to: Option<&Message>,
    ) -> Result<String> {
        let (chat, text, reply_to) = (chat.clone(), text.to_owned(), reply_to.cloned());
        self.with_account(id, async move |account| account.send_text(&chat, &text, reply_to.as_ref()).await).await
    }

    /// Re-sends stored pending messages, keeping their ids. The caller runs it on Connected.
    pub async fn resend(&self, id: &AccountId, pending: Vec<Message>) -> Result<()> {
        self.with_account(id, async move |account| {
            for message in pending.iter().filter(|m| m.from_me && m.delivery <= Delivery::Pending) {
                account.deliver(message).await?;
            }
            Ok(())
        })
        .await
    }

    /// Reacts to a message, or takes the reaction back with `None`. Emits Reaction once the server accepted.
    /// Offline is an error, here and in `edit` and `delete`: these are not queued.
    /// They wait up to 20 seconds for the server.
    pub async fn react(&self, id: &AccountId, message: &Message, emoji: Option<&str>) -> Result<()> {
        let (message, emoji) = (message.clone(), emoji.map(str::to_owned));
        self.with_account(id, async move |account| account.react(&message, emoji.as_deref()).await).await
    }

    /// Replaces the text of an own message. Emits Edited once the server accepted.
    /// Only for `Kind::Text`. The server decides how old a message may be, here and in `delete`.
    pub async fn edit(&self, id: &AccountId, message: &Message, text: &str) -> Result<()> {
        let (message, text) = (message.clone(), text.to_owned());
        self.with_account(id, async move |account| account.edit(&message, &text).await).await
    }

    /// Deletes an own message for everyone. Emits Deleted once the server accepted.
    pub async fn delete(&self, id: &AccountId, message: &Message) -> Result<()> {
        let message = message.clone();
        self.with_account(id, async move |account| account.delete(&message).await).await
    }

    /// Tells Telegram that the chat was read. `messages` are the unread messages of `chat`.
    pub async fn mark_read(&self, id: &AccountId, chat: &ChatId, messages: Vec<Message>) -> Result<()> {
        let chat = chat.clone();
        self.with_account(id, async move |account| account.mark_read(&chat, messages).await).await
    }

    /// Fetches the preview picture of a person, group or channel. `known` is the tag of the cached one.
    /// Requests of one account wait for each other; after "too many" from the server they fail for 10 minutes.
    pub async fn avatar(&self, id: &AccountId, jid: &str, known: Option<&str>) -> Result<Avatar> {
        let (jid, known) = (jid.to_owned(), known.map(str::to_owned));
        self.with_account(id, async move |account| account.avatar(&jid, known.as_deref()).await).await
    }

    /// Fetches older messages of an opened chat and emits them as History. Returns how many came; 0 means the start.
    /// `before` is the id of the oldest stored message; `None` fetches the newest. At most 100 come at once.
    pub async fn load_history(&self, id: &AccountId, chat: &ChatId, before: Option<&str>, limit: u32) -> Result<usize> {
        let (chat, before) = (chat.clone(), before.map(str::to_owned));
        self.with_account(id, async move |account| account.load_history(&chat, before.as_deref(), limit).await).await
    }

    fn slot(&self, id: &AccountId) -> Slot {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner).entry(id.clone()).or_default().clone()
    }

    async fn with_account<T, F, W>(&self, id: &AccountId, work: W) -> Result<T>
    where
        T: Send + 'static,
        F: Future<Output = Result<T>> + Send + 'static,
        W: FnOnce(Arc<Account>) -> F + Send + 'static,
    {
        let slot = self.slot(id);
        self.run(async move {
            let account = slot.lock().await.as_ref().context("account is not running")?.account.clone();
            work(account).await
        })
        .await
    }

    async fn run<T: Send + 'static>(&self, work: impl Future<Output = Result<T>> + Send + 'static) -> Result<T> {
        self.runtime.spawn(work).await.context("engine task failed")?
    }
}
