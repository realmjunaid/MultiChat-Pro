//! Library types to app types. Pure functions: addresses arrive here already resolved.

use app_core::{ChatId, Delivery, Event, Kind, Message, MessageKey, Quote};
use whatsapp_rust::Jid;
use whatsapp_rust::proto_helpers::MessageExt;
use whatsapp_rust::types::events::InboundMessage;
use whatsapp_rust::types::presence::ReceiptType;
use whatsapp_rust::waproto::whatsapp as wa;
use whatsapp_rust::waproto::whatsapp::message::protocol_message::Type as ProtocolType;
use whatsapp_rust::waproto::whatsapp::web_message_info::{Status, StubType};

/// Characters kept of a quoted text; the app shows three lines of it.
pub(crate) const QUOTE_LENGTH: usize = 1000;

pub(crate) struct HistoryChat {
    pub name: Option<String>,
    pub unread: u32,
    pub messages: Vec<Message>,
    /// Reactions, edits and deletions; to be handled after `messages`.
    pub changes: Vec<Event>,
    /// None when the phone did not say.
    pub muted: Option<Option<i64>>,
}

/// Where a message was found, with every address resolved.
pub(crate) struct Frame<'a> {
    pub chat: &'a Jid,
    pub sender: &'a Jid,
    pub own: &'a Jid,
    /// The resolved result of `named`.
    pub named: Option<Jid>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Receipt {
    Delivery(Delivery),
    /// The chat was read on another device of this account.
    ReadByUs,
}

/// Direct chats and groups; status updates, broadcast lists and channels are not shown.
pub(crate) fn is_chat(jid: &Jid) -> bool {
    jid.server.is_pn_family() || jid.server.is_lid_family() || is_group(jid)
}

pub(crate) fn is_group(jid: &Jid) -> bool {
    jid.server == whatsapp_rust::Server::Group
}

/// Text to show, or None for messages with nothing to show, such as keys, reactions and deletions.
pub(crate) fn body(message: &wa::Message) -> Option<String> {
    content(message).map(|(_, body)| body)
}

/// `body` and what it stands for.
fn content(message: &wa::Message) -> Option<(Kind, String)> {
    let base = message.get_base_message();
    if let Some(text) = base.text_content().filter(|text| !text.is_empty()) {
        return Some((Kind::Text, text.to_owned()));
    }
    if let Some(image) = base.image_message.as_option() {
        return Some((Kind::Photo, placeholder("Photo", image.caption.as_deref())));
    }
    if let Some(video) = base.video_message.as_option().or(base.ptv_message.as_option()) {
        let name = if video.gif_playback == Some(true) { "GIF" } else { "Video" };
        return Some((Kind::Video, placeholder(name, video.caption.as_deref())));
    }
    if let Some(audio) = base.audio_message.as_option() {
        let voice = audio.ptt == Some(true);
        let (kind, name) = if voice { (Kind::Voice, "Voice message") } else { (Kind::Audio, "Audio") };
        return Some((kind, name.to_owned()));
    }
    if let Some(document) = base.document_message.as_option() {
        let caption = document.caption.as_deref().filter(|text| !text.is_empty());
        return Some((Kind::Document, placeholder("Document", caption.or(document.file_name.as_deref()))));
    }
    if base.sticker_message.is_set() {
        return Some((Kind::Sticker, "Sticker".to_owned()));
    }
    other(base).map(|body| (Kind::Other, body))
}

fn other(base: &wa::Message) -> Option<String> {
    if let Some(contact) = base.contact_message.as_option() {
        return Some(placeholder("Contact", contact.display_name.as_deref()));
    }
    if let Some(contacts) = base.contacts_array_message.as_option() {
        return Some(placeholder("Contacts", contacts.display_name.as_deref()));
    }
    if let Some(location) = base.location_message.as_option() {
        return Some(placeholder("Location", location.name.as_deref()));
    }
    if base.live_location_message.is_set() {
        return Some("Live location".to_owned());
    }
    let polls = [
        &base.poll_creation_message,
        &base.poll_creation_message_v2,
        &base.poll_creation_message_v3,
        &base.poll_creation_message_v5,
        &base.poll_creation_message_v6,
    ];
    if let Some(poll) = polls.into_iter().find_map(|poll| poll.as_option()) {
        return Some(placeholder("Poll", poll.name.as_deref()));
    }
    business_text(base).filter(|text| !text.is_empty()).map(str::to_owned)
}

/// Text of the button and list messages that companies send, for example one-time codes.
fn business_text(message: &wa::Message) -> Option<&str> {
    if let Some(buttons) = message.buttons_message.as_option() {
        return buttons.content_text.as_deref();
    }
    if let Some(list) = message.list_message.as_option() {
        return list.description.as_deref().or(list.title.as_deref());
    }
    if let Some(template) = message.template_message.as_option() {
        return template.hydrated_template.as_option()?.hydrated_content_text.as_deref();
    }
    message.interactive_message.as_option()?.body.as_option()?.text.as_deref()
}

fn placeholder(kind: &str, detail: Option<&str>) -> String {
    match detail.map(str::trim).filter(|detail| !detail.is_empty()) {
        Some(detail) => format!("{kind}: {detail}"),
        None => kind.to_owned(),
    }
}

/// The person that a message names besides its sender: the author of the message it answers or changes.
pub(crate) fn named(message: &wa::Message, group: bool) -> Option<Jid> {
    let key = changed_key(message.get_base_message());
    let name = match key {
        Some(key) => {
            let remote = key.remote_jid.as_deref().filter(|_| !group);
            key.participant.as_deref().filter(|name| !name.is_empty()).or(remote)
        }
        None => message.context_info()?.participant.as_deref(),
    };
    name?.parse().ok()
}

/// The key of the message that a reaction, edit or deletion is about.
fn changed_key(base: &wa::Message) -> Option<&wa::MessageKey> {
    if let Some(reaction) = base.reaction_message.as_option() {
        return reaction.key.as_option();
    }
    let protocol = base.protocol_message.as_option()?;
    matches!(protocol.r#type, Some(ProtocolType::MESSAGE_EDIT | ProtocolType::REVOKE))
        .then(|| protocol.key.as_option())
        .flatten()
}

/// A reaction, edit or deletion. `timestamp`: when the message came, in seconds. `admin`: the server confirmed that the sender acts as a group admin.
pub(crate) fn change(
    message: &wa::Message,
    frame: &Frame,
    sender_name: Option<String>,
    timestamp: i64,
    admin: bool,
) -> Option<Event> {
    let base = message.get_base_message();
    let key = changed_key(base)?;
    let remote = key.remote_jid.as_deref().and_then(|jid| jid.parse::<Jid>().ok());
    if remote.is_some_and(|remote| !is_chat(&remote)) {
        return None;
    }
    // The key is written from the sender's side, so "from me" means the sender, whoever that is.
    let author = if key.from_me == Some(true) {
        frame.sender
    } else {
        let named = frame.named.as_ref()?;
        if is_group(frame.chat) || named == frame.own { named } else { frame.chat }
    };
    let id = key.id.clone().filter(|id| !id.is_empty())?;
    let target = MessageKey { chat: ChatId(frame.chat.to_string()), sender: author.to_string(), id };
    if let Some(reaction) = base.reaction_message.as_option() {
        return Some(Event::Reaction {
            target,
            sender: frame.sender.to_string(),
            sender_name,
            from_me: frame.sender == frame.own,
            emoji: reaction.text.clone().filter(|emoji| !emoji.is_empty()),
            timestamp: changed_at(base).unwrap_or(timestamp * 1000),
        });
    }
    let by_author = author == frame.sender;
    if let Some(edited) = base.protocol_message.as_option()?.edited_message.as_option()
        && base.protocol_message.as_option()?.r#type == Some(ProtocolType::MESSAGE_EDIT)
    {
        return Some(Event::Edited { target, body: by_author.then(|| body(edited)).flatten()?, timestamp: changed_at(base).unwrap_or(timestamp * 1000) });
    }
    let deletes = base.protocol_message.as_option()?.r#type == Some(ProtocolType::REVOKE);
    (deletes && (by_author || (admin && is_group(frame.chat)))).then_some(Event::Deleted { target })
}

/// When a reaction or edit was made, in milliseconds. This decides which one is the newest, so all
/// change events use this unit; where only the second is known, it is converted.
pub(crate) fn changed_at(message: &wa::Message) -> Option<i64> {
    let reacted = message.reaction_message.as_option().and_then(|reaction| reaction.sender_timestamp_ms);
    reacted.or_else(|| message.protocol_message.as_option()?.timestamp_ms).filter(|time| *time > 0)
}

fn quote(message: &wa::Message, frame: &Frame) -> Option<Quote> {
    let context = message.context_info()?;
    let sender = frame.named.as_ref()?;
    Some(Quote {
        id: context.stanza_id.clone().filter(|id| !id.is_empty())?,
        sender: sender.to_string(),
        sender_name: None,
        from_me: sender == frame.own,
        body: context.quoted_message.as_option().and_then(body).map(shortened).unwrap_or_default(),
    })
}

/// None for a deleted message: there is nothing left to quote.
pub(crate) fn quote_of(message: &Message) -> Option<Quote> {
    (!message.deleted).then(|| Quote {
        id: message.id.clone(),
        sender: message.sender.clone(),
        sender_name: message.sender_name.clone(),
        from_me: message.from_me,
        body: shortened(message.body.clone()),
    })
}

fn shortened(mut text: String) -> String {
    if let Some((end, _)) = text.char_indices().nth(QUOTE_LENGTH) {
        text.truncate(end);
    }
    text
}

/// The phone wraps the current text of an edited message like this in history.
fn is_edited(message: &wa::Message) -> bool {
    let inner = message.ephemeral_message.as_option().and_then(|wrapper| wrapper.message.as_option());
    message.edited_message.is_set() || inner.is_some_and(|inner| inner.edited_message.is_set())
}

pub(crate) fn live(inbound: &InboundMessage, frame: &Frame) -> Option<Message> {
    let info = &inbound.info;
    let from_me = info.source.is_from_me;
    let (kind, body) = content(&inbound.message)?;
    Some(Message {
        id: info.id.to_string(),
        chat: ChatId(frame.chat.to_string()),
        sender: frame.sender.to_string(),
        sender_name: some_text(Some(&info.push_name)),
        from_me,
        timestamp: info.timestamp.as_secs(),
        body,
        kind,
        delivery: if from_me { Delivery::Sent } else { Delivery::Delivered },
        quote: quote(&inbound.message, frame),
        edited: is_edited(&inbound.message),
        ..Default::default()
    })
}

pub(crate) fn history(
    conversation: &wa::Conversation,
    chat: &Jid,
    own: &Jid,
    mut resolve: impl FnMut(&Jid) -> Jid,
) -> HistoryChat {
    let group = is_group(chat);
    let mut messages = Vec::new();
    let mut changes = Vec::new();
    // The phone lists the newest first.
    for item in conversation.messages.iter().rev() {
        let Some(info) = item.message.as_option() else { continue };
        let Some(key) = info.key.as_option() else { continue };
        let Some(id) = key.id.as_deref() else { continue };
        let mut person = |from_me: Option<bool>, participant: Option<&str>| {
            if from_me == Some(true) {
                Some(own.clone())
            } else if group {
                Some(resolve(&participant?.parse().ok()?))
            } else {
                Some(chat.clone())
            }
        };
        let timestamp: i64 = info.message_timestamp.unwrap_or_default().try_into().unwrap_or_default();
        let participant = info.participant.as_deref().or(key.participant.as_deref());
        let Some(sender) = person(key.from_me, participant) else { continue };
        let target = MessageKey { chat: ChatId(chat.to_string()), sender: sender.to_string(), id: id.to_owned() };
        for reaction in &info.reactions {
            // Unlike in a live reaction, the key names the reaction itself and so the one who reacted.
            let Some(by) = reaction.key.as_option() else { continue };
            let Some(by) = person(by.from_me, by.participant.as_deref()) else { continue };
            changes.push(Event::Reaction {
                target: target.clone(),
                sender: by.to_string(),
                sender_name: None,
                from_me: by == *own,
                emoji: reaction.text.clone().filter(|emoji| !emoji.is_empty()),
                timestamp: reaction.sender_timestamp_ms.filter(|time| *time > 0).unwrap_or(timestamp * 1000),
            });
        }
        let from_me = key.from_me == Some(true);
        let mut shown = Message {
            id: target.id.clone(),
            chat: target.chat.clone(),
            sender: target.sender.clone(),
            sender_name: some_text(info.push_name.as_deref()),
            from_me,
            timestamp,
            delivery: if from_me { history_delivery(info.status) } else { Delivery::Delivered },
            ..Default::default()
        };
        if matches!(info.message_stub_type, Some(StubType::REVOKE | StubType::ADMIN_REVOKE)) {
            changes.push(Event::Deleted { target });
            messages.push(Message { deleted: true, ..shown });
            continue;
        }
        let Some(message) = info.message.as_option() else { continue };
        // The current content of an edited message, still inside its edit.
        let edit = message.get_base_message().protocol_message.as_option().filter(|protocol| {
            protocol.r#type == Some(ProtocolType::MESSAGE_EDIT)
                && protocol.key.as_option().and_then(|key| key.id.as_deref()) == Some(id)
        });
        let current = edit.and_then(|edit| edit.edited_message.as_option()).unwrap_or(message);
        let frame = Frame { chat, sender: &sender, own, named: named(current, group).map(|jid| resolve(&jid)) };
        if let Some(change) = change(current, &frame, shown.sender_name.clone(), timestamp, false) {
            changes.push(change);
            continue;
        }
        let Some((kind, body)) = content(current) else { continue };
        shown.edited = edit.is_some() || is_edited(message);
        if shown.edited {
            let timestamp = changed_at(message.get_base_message()).unwrap_or(timestamp * 1000);
            changes.push(Event::Edited { target, body: body.clone(), timestamp });
        }
        messages.push(Message { body, kind, quote: quote(current, &frame), ..shown });
    }
    // Stable, so equal seconds keep the order of the phone.
    messages.sort_by_key(|message| message.timestamp);
    let marked = u32::from(conversation.marked_as_unread == Some(true));
    HistoryChat {
        name: some_text(conversation.name.as_deref()),
        unread: conversation.unread_count.unwrap_or_default().max(marked),
        messages,
        changes,
        muted: conversation.mute_end_time.map(|end| (end != 0).then(|| mute_end(end.try_into().unwrap_or(-1)))),
    }
}

/// Every address in an event that names a chat or a person.
pub(crate) fn addresses(event: &mut Event) -> Vec<&mut String> {
    fn of(message: &mut Message) -> impl Iterator<Item = &mut String> {
        let quoted = message.quote.as_mut().map(|quote| &mut quote.sender);
        [&mut message.chat.0, &mut message.sender].into_iter().chain(quoted)
    }
    match event {
        Event::Message(message) => of(message).collect(),
        Event::History(messages) => messages.iter_mut().flat_map(of).collect(),
        Event::ChatName { chat, .. }
        | Event::ChatUnread { chat, .. }
        | Event::Delivery { chat, .. }
        | Event::ChatMuted { chat, .. } => vec![&mut chat.0],
        Event::Reaction { target, sender, .. } => vec![&mut target.chat.0, &mut target.sender, sender],
        Event::Edited { target, .. } | Event::Deleted { target } | Event::Renumbered { target, .. } => {
            vec![&mut target.chat.0, &mut target.sender]
        }
        Event::AvatarChanged { jid } => vec![jid],
        // A move names both addresses on purpose.
        Event::ChatMoved { .. }
        | Event::Qr(_)
        | Event::Connected { .. }
        | Event::Disconnected
        | Event::LoggedOut
        | Event::Login(_) => vec![],
    }
}

pub(crate) fn muted_until(action: &wa::sync_action_value::MuteAction) -> Option<i64> {
    (action.muted == Some(true)).then(|| mute_end(action.mute_end_timestamp.unwrap_or(-1)))
}

/// App state counts in milliseconds and forever is -1; the unit in history is not documented,
/// so it is taken from the size.
fn mute_end(end: i64) -> i64 {
    match end {
        ..=0 => i64::MAX,
        100_000_000_000.. => end / 1000,
        _ => end,
    }
}

/// Never Pending: that would make this app send a message that the phone is still sending.
pub(crate) fn history_delivery(status: Option<Status>) -> Delivery {
    match status {
        Some(Status::ERROR) => Delivery::Failed,
        Some(Status::DELIVERY_ACK) => Delivery::Delivered,
        Some(Status::READ | Status::PLAYED) => Delivery::Read,
        _ => Delivery::Sent,
    }
}

/// `own`: the receipt was made by a device of this account.
pub(crate) fn receipt(kind: &ReceiptType, own: bool, group: bool) -> Option<Receipt> {
    let delivery = match kind {
        ReceiptType::ReadSelf | ReceiptType::PlayedSelf => return Some(Receipt::ReadByUs),
        ReceiptType::Sent => Delivery::Sent,
        ReceiptType::Delivered | ReceiptType::Inactive => Delivery::Delivered,
        ReceiptType::Read | ReceiptType::Played => Delivery::Read,
        _ => return None,
    };
    // Official ticks change when every member has the message; one member's receipt cannot tell.
    (!own && !group).then_some(Receipt::Delivery(delivery))
}

pub(crate) fn some_text(text: Option<&str>) -> Option<String> {
    text.map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned)
}

#[cfg(test)]
#[path = "map_tests.rs"]
mod tests;
