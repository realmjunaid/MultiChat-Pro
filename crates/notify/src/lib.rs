//! Windows notifications, one per chat. A failure is logged and never stops the app.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::Result;
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};
use windows::core::HSTRING;

/// Longer text is cut by Windows anyway.
const MAX_CHARS: usize = 300;

type Key = (String, String);
type OnClick = Arc<dyn Fn(&str, &str) + Send + Sync>;

pub struct Notifier {
    app_id: HSTRING,
    on_click: OnClick,
    /// Clicks reach us only while the notification object lives.
    shown: Mutex<HashMap<Key, ToastNotification>>,
}

impl Notifier {
    /// `on_click` gets the account and chat given to `show`, on a Windows thread.
    pub fn new(app_id: &str, app_name: &str, on_click: impl Fn(&str, &str) + Send + Sync + 'static) -> Self {
        if register(app_id, app_name).is_err() {
            log::warn!("the app could not be registered for notifications");
        }
        Self { app_id: app_id.into(), on_click: Arc::new(on_click), shown: Mutex::default() }
    }

    /// Replaces an earlier notification of the same chat.
    pub fn show(&self, account: &str, chat: &str, title: &str, body: &str) {
        if self.try_show(account, chat, title, body).is_err() {
            log::warn!("a notification could not be shown");
        }
    }

    /// Takes the chat's notification away, also from the notification centre.
    pub fn clear(&self, account: &str, chat: &str) {
        let shown = self.lock().remove(&(account.to_owned(), chat.to_owned()));
        if shown.is_some() {
            let _ = ToastNotificationManager::History()
                .and_then(|history| history.RemoveGroupedTagWithId(&tag(chat), &tag(account), &self.app_id));
        }
    }

    fn try_show(&self, account: &str, chat: &str, title: &str, body: &str) -> Result<()> {
        let document = XmlDocument::new()?;
        document.LoadXml(&HSTRING::from(xml(title, body)))?;
        let toast = ToastNotification::CreateToastNotification(&document)?;
        toast.SetTag(&tag(chat))?;
        toast.SetGroup(&tag(account))?;
        let key = (account.to_owned(), chat.to_owned());
        let (on_click, (account, chat)) = (self.on_click.clone(), key.clone());
        toast.Activated(&TypedEventHandler::new(move |_, _| {
            on_click(&account, &chat);
            Ok(())
        }))?;
        ToastNotificationManager::CreateToastNotifierWithId(&self.app_id)?.Show(&toast)?;
        self.lock().insert(key, toast);
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Key, ToastNotification>> {
        self.shown.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Without an installer, Windows learns the app's name from this registry value.
fn register(app_id: &str, app_name: &str) -> Result<()> {
    let key = HSTRING::from(format!("Software\\Classes\\AppUserModelId\\{app_id}"));
    let name: Vec<u16> = app_name.encode_utf16().chain([0]).collect();
    // SAFETY: the pointer and byte count describe `name`, which outlives the call.
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &key,
            &HSTRING::from("DisplayName"),
            REG_SZ.0,
            Some(name.as_ptr().cast()),
            size_of_val(name.as_slice()) as u32,
        )
        .ok()?;
    }
    Ok(())
}

/// Tags are limited to 64 characters, and chat ids should not land in Windows' own database.
fn tag(text: &str) -> HSTRING {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    format!("{:016x}", hasher.finish()).into()
}

fn xml(title: &str, body: &str) -> String {
    format!(
        "<toast><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual></toast>",
        escape(title),
        escape(body)
    )
}

/// Also drops control characters, which XML does not allow even when escaped.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars().take(MAX_CHARS) {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\n' | '\t' => escaped.push(c),
            c if c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}') => {}
            c => escaped.push(c),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_text_gives_a_valid_document_with_the_same_text() {
        for text in ["<b>\"A\" & 'B'</b> ]]>", "ক্ষমা করো 👨‍👩‍👧 🇧🇩", "", "two\nlines"] {
            let document = XmlDocument::new().unwrap();
            document.LoadXml(&HSTRING::from(xml(text, text))).unwrap();
            let texts = document.GetElementsByTagName(&"text".into()).unwrap();
            assert_eq!(texts.Length().unwrap(), 2);
            assert_eq!(texts.Item(1).unwrap().InnerText().unwrap().to_string_lossy(), text);
        }
        let document = XmlDocument::new().unwrap();
        document.LoadXml(&HSTRING::from(xml("a\0\u{b}\u{ffff}b", "x"))).unwrap();
    }

    #[test]
    fn long_text_is_cut_between_characters() {
        assert_eq!(escape(&"ক".repeat(1000)), "ক".repeat(MAX_CHARS));
    }

    #[test]
    fn tags_differ_and_fit() {
        assert_ne!(tag("a@s.whatsapp.net"), tag("b@s.whatsapp.net"));
        assert_eq!(tag(&"x".repeat(500)).len(), 16);
    }

    #[test]
    #[ignore = "shows a real notification for two seconds"]
    fn shows_replaces_and_clears() {
        let notifier = Notifier::new("Multichat.Test", "Multichat test", |_, _| {});
        notifier.try_show("a1", "c", "Multichat test", "প্রথম").unwrap();
        notifier.try_show("a1", "c", "Multichat test", "দ্বিতীয় 👍").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(2));
        let count = || ToastNotificationManager::History().unwrap().GetHistoryWithId(&"Multichat.Test".into()).unwrap().Size().unwrap();
        assert_eq!(count(), 1);
        notifier.clear("a1", "c");
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(count(), 0);
    }
}
