//! Which messages deserve a notification, and its text.

use app_core::{Chat, Message};

use crate::view;

/// Older messages are the backlog of a time offline.
const RECENT: i64 = 10 * 60;

/// Title and text, or None when the user should not be disturbed. `now` is in Unix seconds.
/// The caller leaves out messages the user is looking at.
pub fn alert(chat: &Chat, message: &Message, now: i64) -> Option<(String, String)> {
    let muted = chat.muted_until.is_some_and(|until| until > now);
    if message.from_me || message.deleted || muted || now - message.timestamp > RECENT {
        return None;
    }
    let title = view::display_name(&chat.name, &chat.id.0);
    let body = view::preview(&message.body);
    if !chat.is_group {
        return Some((title, body));
    }
    let sender = view::display_name(message.sender_name.as_deref().unwrap_or_default(), &message.sender);
    Some((title, format!("{sender}: {body}")))
}

#[cfg(test)]
mod tests {
    use app_core::ChatId;

    use super::*;

    const NOW: i64 = 1_000_000;

    fn chat() -> Chat {
        Chat { id: ChatId("8801@s.whatsapp.net".into()), name: "Rahim".into(), ..Default::default() }
    }

    fn message() -> Message {
        Message {
            chat: chat().id,
            sender: "8802@s.whatsapp.net".into(),
            sender_name: Some("Sadia".into()),
            body: "hello\nthere".into(),
            timestamp: NOW - 5,
            ..Default::default()
        }
    }

    #[test]
    fn names_the_chat_and_in_groups_the_sender() {
        assert_eq!(alert(&chat(), &message(), NOW).unwrap(), ("Rahim".into(), view::preview("hello\nthere")));
        let group = Chat { is_group: true, ..chat() };
        assert!(alert(&group, &message(), NOW).unwrap().1.starts_with("Sadia: hello"));
    }

    #[test]
    fn stays_quiet_for_muted_old_own_and_deleted() {
        let quiet = |chat: Chat, message: Message| alert(&chat, &message, NOW).is_none();
        assert!(quiet(Chat { muted_until: Some(NOW + 1), ..chat() }, message()));
        assert!(!quiet(Chat { muted_until: Some(NOW - 1), ..chat() }, message()));
        assert!(quiet(chat(), Message { timestamp: NOW - RECENT - 1, ..message() }));
        assert!(!quiet(chat(), Message { timestamp: NOW - RECENT, ..message() }));
        assert!(quiet(chat(), Message { from_me: true, ..message() }));
        assert!(quiet(chat(), Message { deleted: true, ..message() }));
    }
}
