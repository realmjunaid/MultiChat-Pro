//! One interface over the engines of the services. The account's id tells which one it uses.

use app_core::{AccountId, Avatar, ChatId, Message};
use app_telegram::ApiKeys;

use anyhow::Result;

use crate::Service;

impl Service {
    /// First letter of the ids and folders of this service's accounts.
    pub fn letter(self) -> char {
        match self {
            Service::WhatsApp => 'a',
            Service::Telegram => 't',
        }
    }

    pub fn of(id: &AccountId) -> Self {
        if id.0.starts_with('t') { Service::Telegram } else { Service::WhatsApp }
    }
}

/// Keys the app was built with, from `telegram-keys.txt`.
pub fn built_in_keys() -> Option<ApiKeys> {
    parse_keys(option_env!("TELEGRAM_API_ID")?, option_env!("TELEGRAM_API_HASH")?)
}

pub fn parse_keys(id: &str, hash: &str) -> Option<ApiKeys> {
    let (id, hash) = (id.trim().parse().ok().filter(|id| *id > 0)?, hash.trim());
    (hash.len() == 32 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then(|| ApiKeys { id, hash: hash.to_owned() })
}

#[derive(Clone)]
pub enum Engine {
    WhatsApp(app_engine::Engine),
    Telegram(app_telegram::Engine),
}

/// The same call on whichever engine it is.
macro_rules! either {
    ($engine:expr, $e:ident => $call:expr) => {
        match $engine {
            Engine::WhatsApp($e) => $call,
            Engine::Telegram($e) => $call,
        }
    };
}

impl Engine {
    pub async fn stop(&self, id: &AccountId) {
        either!(self, e => e.stop(id).await)
    }

    pub async fn send_text(
        &self,
        id: &AccountId,
        chat: &ChatId,
        text: &str,
        reply_to: Option<&Message>,
    ) -> Result<String> {
        either!(self, e => e.send_text(id, chat, text, reply_to).await)
    }

    pub async fn resend(&self, id: &AccountId, pending: Vec<Message>) -> Result<()> {
        either!(self, e => e.resend(id, pending).await)
    }

    pub async fn react(&self, id: &AccountId, message: &Message, emoji: Option<&str>) -> Result<()> {
        either!(self, e => e.react(id, message, emoji).await)
    }

    pub async fn edit(&self, id: &AccountId, message: &Message, text: &str) -> Result<()> {
        either!(self, e => e.edit(id, message, text).await)
    }

    pub async fn delete(&self, id: &AccountId, message: &Message) -> Result<()> {
        either!(self, e => e.delete(id, message).await)
    }

    pub async fn mark_read(&self, id: &AccountId, chat: &ChatId, messages: Vec<Message>) -> Result<()> {
        either!(self, e => e.mark_read(id, chat, messages).await)
    }

    pub async fn avatar(&self, id: &AccountId, jid: &str, known: Option<&str>) -> Result<Avatar> {
        either!(self, e => e.avatar(id, jid, known).await)
    }

    /// Only WhatsApp has people with two addresses.
    pub async fn settle_addresses(&self, id: &AccountId, chats: Vec<ChatId>) -> Result<()> {
        match self {
            Engine::WhatsApp(e) => e.settle_addresses(id, chats).await,
            Engine::Telegram(_) => Ok(()),
        }
    }

    /// Fetches messages older than the stored ones. WhatsApp brings its history by itself.
    pub async fn load_history(&self, id: &AccountId, chat: &ChatId, before: Option<&str>, limit: u32) -> Result<usize> {
        match self {
            Engine::WhatsApp(_) => Ok(0),
            Engine::Telegram(e) => e.load_history(id, chat, before, limit).await,
        }
    }
}

/// What to tell the user after a failed login step.
pub fn login_error(error: &anyhow::Error) -> String {
    use app_telegram::Error::*;
    match error.downcast_ref() {
        Some(WrongPhone) => "This phone number is not valid. Include the country code.".into(),
        Some(Banned) => "Telegram has banned this number.".into(),
        Some(NoAccount) => "There is no Telegram account for this number. Create one in the official app first.".into(),
        Some(WrongCode) => "This code is wrong. Try again.".into(),
        Some(ExpiredCode) => "This code has expired. Ask for a new one.".into(),
        Some(WrongPassword) => "This password is wrong. Try again.".into(),
        Some(BadKeys) => "Telegram does not accept this API id and hash. Check both.".into(),
        Some(TooMany { seconds: Some(s) }) if *s >= 120 => {
            format!("Too many tries. Wait {} minutes.", s.div_ceil(60))
        }
        Some(TooMany { seconds: Some(s) }) => format!("Too many tries. Wait {s} seconds."),
        Some(TooMany { seconds: None }) => "Too many tries. Wait a while and try again.".into(),
        Some(Offline) => "No connection. Check your internet and try again.".into(),
        _ => "That did not work. Try again.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_complete_keys_are_accepted() {
        let hash = "0123456789abcdef0123456789abcdef";
        assert_eq!(parse_keys(" 12345 ", &format!("{hash}\r")), Some(ApiKeys { id: 12345, hash: hash.into() }));
        for (id, hash) in [("", hash), ("0", hash), ("-1", hash), ("x", hash), ("1", ""), ("1", "abc")] {
            assert!(parse_keys(id, hash).is_none());
        }
    }
}
