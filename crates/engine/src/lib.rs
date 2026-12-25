//! WhatsApp connections of all accounts. Hides the library behind the types of `app-core`.

mod account;
mod map;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result, ensure};
use app_core::{AccountId, Avatar, ChatId, Delivery, EventSink, Message};
use tokio::runtime::Handle;
use whatsapp_rust::http::UreqHttpClient;

use account::{Account, Running, Shared};

type Slot = Arc<tokio::sync::Mutex<Option<Running>>>;

/// Cheap to clone. Its methods may be awaited from any executor: the work runs on the given runtime,
/// and goes on when the returned future is dropped.
#[derive(Clone)]
pub struct Engine {
    runtime: Handle,
    shared: Arc<Shared>,
    /// Each account has its own lock, so a slow start or stop never blocks another account.
    slots: Arc<Mutex<HashMap<AccountId, Slot>>>,
}

impl Engine {
    pub fn new(rt: Handle, data_root: PathBuf, sink: Arc<dyn EventSink>) -> Self {
        let http = Arc::new(UreqHttpClient::new());
        Self::with_shared(rt, Shared { root: data_root, sink, http, transport: None })
    }

    fn with_shared(runtime: Handle, shared: Shared) -> Self {
        Self { runtime, shared: Arc::new(shared), slots: Arc::default() }
    }

    /// Starts or resumes the account; emits Qr when it is not linked. Does nothing when it is running.
    /// After LoggedOut, or when the QR codes ran out (Disconnected), call it again for a new QR.
    pub async fn start(&self, id: &AccountId) -> Result<()> {
        let safe = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        ensure!((1..=64).contains(&id.0.len()) && id.0.chars().all(safe), "account id is not folder-safe");
        let (slot, shared, id) = (self.slot(id), self.shared.clone(), id.clone());
        self.run(async move {
            let mut slot = slot.lock().await;
            if let Some(running) = slot.take_if(|running| running.account.has_ended()) {
                running.close().await;
            }
            if slot.is_none() {
                *slot = Some(Running::open(shared, id).await?);
            }
            Ok(())
        })
        .await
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

    /// Unlinks from the phone, then stops. Does not delete local files.
    /// While offline it changes nothing and returns an error.
    pub async fn logout(&self, id: &AccountId) -> Result<()> {
        let slot = self.slot(id);
        self.run(async move {
            let mut slot = slot.lock().await;
            let account = &slot.as_ref().context("account is not running")?.account;
            let linked = account.client().pn().is_some() && !account.has_ended();
            ensure!(!linked || account.is_online(), "offline: the phone cannot be told to unlink");
            match slot.take() {
                Some(running) => running.logout().await,
                None => Ok(()),
            }
        })
        .await
    }

    /// Emits Message(Pending) through the sink, sends, then emits Delivery. Returns the message id.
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
    /// Only for `Kind::Text`.
    pub async fn edit(&self, id: &AccountId, message: &Message, text: &str) -> Result<()> {
        let (message, text) = (message.clone(), text.to_owned());
        self.with_account(id, async move |account| account.edit(&message, &text).await).await
    }

    /// Deletes an own message for everyone. Emits Deleted once the server accepted.
    pub async fn delete(&self, id: &AccountId, message: &Message) -> Result<()> {
        let message = message.clone();
        self.with_account(id, async move |account| account.delete(&message).await).await
    }

    /// Emits ChatMoved for each of these stored `@lid` chats whose phone number is known by now.
    /// Looks only at local mappings, never asks the server. The caller runs it on Connected.
    pub async fn settle_addresses(&self, id: &AccountId, chats: Vec<ChatId>) -> Result<()> {
        self.with_account(id, async move |account| account.settle_addresses(chats).await).await
    }

    /// Fetches the preview picture of a person or group. `known` is the tag of the cached one.
    /// Requests of one account wait for each other; after "too many" from the server they fail for 10 minutes.
    pub async fn avatar(&self, id: &AccountId, jid: &str, known: Option<&str>) -> Result<Avatar> {
        let (jid, known) = (jid.to_owned(), known.map(str::to_owned));
        self.with_account(id, async move |account| account.avatar(&jid, known.as_deref()).await).await
    }

    /// Sends read receipts. `messages` are the unread messages of `chat`.
    pub async fn mark_read(&self, id: &AccountId, chat: &ChatId, messages: Vec<Message>) -> Result<()> {
        let chat = chat.clone();
        self.with_account(id, async move |account| account.mark_read(&chat, messages).await).await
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
