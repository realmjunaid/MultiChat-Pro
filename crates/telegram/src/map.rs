//! Library types to app types. Pure functions.

use std::collections::HashMap;

use app_core::{ChatId, Delivery, Kind, Message, Quote};
use grammers_tl_types::{enums, types};

/// Characters kept of a quoted text; the app shows three lines of it.
const QUOTE_LENGTH: usize = 1000;
const CHANNEL_BASE: i64 = -1_000_000_000_000;

/// `Channel` is also a supergroup; `Group` is a basic group only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Peer {
    User(i64),
    Group(i64),
    Channel(i64),
}

/// Chats that share one notification setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    Users,
    Groups,
    Channels,
}

impl Peer {
    /// One number for all three kinds, as bots know it.
    pub fn key(self) -> i64 {
        match self {
            Self::User(id) => id,
            Self::Group(id) => -id,
            Self::Channel(id) => CHANNEL_BASE - id,
        }
    }

    pub fn from_key(key: i64) -> Peer {
        match key {
            0.. => Self::User(key),
            CHANNEL_BASE..0 => Self::Group(-key),
            _ => Self::Channel(CHANNEL_BASE - key),
        }
    }

    pub fn scope(self, broadcast: bool) -> Scope {
        match self {
            Self::User(_) => Scope::Users,
            Self::Channel(_) if broadcast => Scope::Channels,
            Self::Group(_) | Self::Channel(_) => Scope::Groups,
        }
    }

    pub fn address(self, broadcast: bool) -> String {
        match self {
            Self::User(id) => format!("{id}@user.tg"),
            Self::Channel(id) if broadcast => format!("{id}@channel.tg"),
            Self::Group(id) | Self::Channel(id) => format!("{id}@group.tg"),
        }
    }

    /// The peers that an address can mean, the likeliest first.
    pub fn from_address(address: &str) -> Vec<Peer> {
        let Some((id, kind)) = address.split_once('@') else { return vec![] };
        let Some(id) = id.parse().ok().filter(|id| *id > 0) else { return vec![] };
        match kind {
            "user.tg" => vec![Self::User(id)],
            "group.tg" => vec![Self::Channel(id), Self::Group(id)],
            "channel.tg" => vec![Self::Channel(id)],
            _ => vec![],
        }
    }
}

impl From<&enums::Peer> for Peer {
    fn from(peer: &enums::Peer) -> Self {
        match peer {
            enums::Peer::User(peer) => Self::User(peer.user_id),
            enums::Peer::Chat(peer) => Self::Group(peer.chat_id),
            enums::Peer::Channel(peer) => Self::Channel(peer.channel_id),
        }
    }
}

/// A person, group or channel as the server described it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Person {
    pub peer: Peer,
    pub hash: Option<i64>,
    pub broadcast: bool,
    pub name: Option<String>,
    pub photo: Option<(i64, i32)>,
}

/// What a response says about the peers it names.
#[derive(Default)]
pub(crate) struct People {
    /// Fully described: may be saved.
    pub full: Vec<Person>,
    /// Names of the others. The rest of what the server says about them holds in that response only.
    pub partial: HashMap<Peer, String>,
    /// Groups that became supergroups, or were closed.
    pub closed: Vec<Peer>,
}

impl People {
    pub fn new(users: &[enums::User], chats: &[enums::Chat]) -> People {
        let mut people = People::default();
        for user in users {
            let enums::User::User(user) = user else { continue };
            let peer = Peer::User(user.id);
            let name = user_name(user);
            if user.min {
                people.partial.insert(peer, name);
                continue;
            }
            let photo = match &user.photo {
                Some(enums::UserProfilePhoto::Photo(photo)) => Some((photo.photo_id, photo.dc_id)),
                _ => None,
            };
            people.full.push(Person { peer, hash: user.access_hash, broadcast: false, name: Some(name), photo });
        }
        for chat in chats {
            let (peer, hash, broadcast, title, photo) = match chat {
                enums::Chat::Chat(chat) => {
                    let peer = Peer::Group(chat.id);
                    if chat.migrated_to.is_some() || chat.deactivated {
                        people.closed.push(peer);
                    }
                    (peer, None, false, &chat.title, chat_photo(&chat.photo))
                }
                enums::Chat::Forbidden(chat) => (Peer::Group(chat.id), None, false, &chat.title, None),
                enums::Chat::Channel(chat) if chat.min => {
                    people.partial.insert(Peer::Channel(chat.id), chat.title.clone());
                    continue;
                }
                enums::Chat::Channel(chat) => {
                    (Peer::Channel(chat.id), chat.access_hash, chat.broadcast, &chat.title, chat_photo(&chat.photo))
                }
                enums::Chat::ChannelForbidden(chat) => {
                    (Peer::Channel(chat.id), Some(chat.access_hash), chat.broadcast, &chat.title, None)
                }
                enums::Chat::Empty(_) | enums::Chat::Community(_) | enums::Chat::CommunityForbidden(_) => continue,
            };
            people.full.push(Person { peer, hash, broadcast, name: some_text(title), photo });
        }
        people
    }

    pub fn name(&self, peer: Peer) -> Option<String> {
        let full = self.full.iter().find(|person| person.peer == peer);
        full.and_then(|person| person.name.clone()).or_else(|| self.partial.get(&peer).cloned())
    }
}

fn chat_photo(photo: &enums::ChatPhoto) -> Option<(i64, i32)> {
    match photo {
        enums::ChatPhoto::Photo(photo) => Some((photo.photo_id, photo.dc_id)),
        enums::ChatPhoto::Empty => None,
    }
}

fn user_name(user: &types::User) -> String {
    if user.is_self {
        return "Saved Messages".to_owned();
    }
    full_name(user.first_name.as_deref(), user.last_name.as_deref())
        .or_else(|| user.username.clone())
        .unwrap_or_else(|| "Deleted account".to_owned())
}

pub(crate) fn full_name(first: Option<&str>, last: Option<&str>) -> Option<String> {
    let parts: Vec<&str> = [first, last].into_iter().flatten().map(str::trim).filter(|part| !part.is_empty()).collect();
    some_text(&parts.join(" "))
}

fn some_text(text: &str) -> Option<String> {
    Some(text.trim()).filter(|text| !text.is_empty()).map(str::to_owned)
}

/// What the mapping of a message needs to know besides the message.
pub(crate) struct View<'a> {
    pub own: i64,
    pub is_broadcast: &'a dyn Fn(Peer) -> bool,
    pub name: &'a dyn Fn(Peer) -> Option<String>,
    /// Own messages up to this id were read by the other side.
    pub read_to: &'a dyn Fn(Peer) -> i32,
    /// The messages that others answer.
    pub quoted: &'a HashMap<(Peer, i32), Quote>,
}

impl View<'_> {
    pub fn address(&self, peer: Peer) -> String {
        peer.address((self.is_broadcast)(peer))
    }
}

/// The chat of a message; None when the server says only that it does not exist.
pub(crate) fn chat_of(message: &enums::Message) -> Option<Peer> {
    match message {
        enums::Message::Empty(_) => None,
        enums::Message::Message(message) => Some((&message.peer_id).into()),
        enums::Message::Service(message) => Some((&message.peer_id).into()),
    }
}

struct Head<'a> {
    id: i32,
    out: bool,
    post: bool,
    from: Option<&'a enums::Peer>,
    peer: &'a enums::Peer,
    date: i32,
}

impl Head<'_> {
    fn message(&self, view: &View) -> Message {
        let chat = Peer::from(self.peer);
        // The server does not mark notes to oneself as sent.
        let from_me = self.out || chat == Peer::User(view.own);
        let sender = match self.from {
            _ if self.post => chat,
            _ if from_me => Peer::User(view.own),
            Some(from) => from.into(),
            // In a direct chat, or from an admin who writes as the group.
            None => chat,
        };
        let read = self.id <= (view.read_to)(chat);
        Message {
            id: self.id.to_string(),
            chat: ChatId(view.address(chat)),
            sender: view.address(sender),
            sender_name: if from_me || self.post { None } else { (view.name)(sender) },
            from_me,
            timestamp: self.date.into(),
            delivery: match (from_me, read) {
                (true, true) => Delivery::Read,
                (true, false) => Delivery::Sent,
                (false, _) => Delivery::Delivered,
            },
            ..Default::default()
        }
    }
}

/// None for messages with nothing to show.
pub(crate) fn message(message: &enums::Message, view: &View) -> Option<Message> {
    match message {
        enums::Message::Empty(_) => None,
        enums::Message::Message(message) => {
            let (kind, body) = content(message)?;
            let head = Head {
                id: message.id,
                out: message.out,
                post: message.post,
                from: message.from_id.as_ref(),
                peer: &message.peer_id,
                date: message.date,
            };
            let mut shown = head.message(view);
            if message.post {
                shown.sender_name = message.post_author.clone();
            }
            shown.quote = answered(message).and_then(|(id, part)| {
                let quote = view.quoted.get(&((&message.peer_id).into(), id))?;
                let body = part.map_or_else(|| quote.body.clone(), shortened);
                Some(Quote { body, ..quote.clone() })
            });
            Some(Message { kind, body, edited: edited_at(message).is_some(), ..shown })
        }
        enums::Message::Service(message) => {
            let body = service_text(&message.action)?.to_owned();
            let head = Head {
                id: message.id,
                out: message.out,
                post: message.post,
                from: message.from_id.as_ref(),
                peer: &message.peer_id,
                date: message.date,
            };
            Some(Message { kind: Kind::Other, body, ..head.message(view) })
        }
    }
}

/// When the author changed the text, in seconds. The server also counts reactions and link previews as edits.
pub(crate) fn edited_at(message: &types::Message) -> Option<i64> {
    message.edit_date.filter(|_| !message.edit_hide).map(i64::from)
}

/// The id of the message in the same chat that this one answers, and the part that it quotes.
pub(crate) fn answered(message: &types::Message) -> Option<(i32, Option<&str>)> {
    let Some(enums::MessageReplyHeader::Header(header)) = &message.reply_to else { return None };
    // Every message of a forum topic names the topic's first message.
    let topic = header.forum_topic && header.reply_to_top_id.is_none();
    let elsewhere = header.reply_to_peer_id.as_ref().is_some_and(|peer| *peer != message.peer_id);
    let id = header.reply_to_msg_id.filter(|_| !topic && !elsewhere && !header.reply_to_scheduled)?;
    Some((id, header.quote_text.as_deref().filter(|text| !text.is_empty())))
}

/// None for a deleted message: there is nothing left to quote.
pub(crate) fn quote_of(message: &Message) -> Option<Quote> {
    (!message.deleted).then(|| Quote {
        id: message.id.clone(),
        sender: message.sender.clone(),
        sender_name: message.sender_name.clone(),
        from_me: message.from_me,
        body: shortened(&message.body),
    })
}

fn shortened(text: &str) -> String {
    text.chars().take(QUOTE_LENGTH).collect()
}

fn content(message: &types::Message) -> Option<(Kind, String)> {
    use enums::MessageMedia as Media;
    let caption = message.message.as_str();
    let with = |kind, name| Some((kind, placeholder(name, caption)));
    let other = |name, detail: &str| Some((Kind::Other, placeholder(name, detail)));
    match &message.media {
        None | Some(Media::Empty | Media::WebPage(_)) => match some_text(caption) {
            Some(_) => Some((Kind::Text, caption.to_owned())),
            None => message.rich_message.is_some().then(|| (Kind::Other, UNSUPPORTED.to_owned())),
        },
        Some(Media::Photo(_)) => with(Kind::Photo, "Photo"),
        Some(Media::Document(media)) => document(media, caption),
        Some(Media::Geo(_)) => other("Location", ""),
        Some(Media::GeoLive(_)) => other("Live location", ""),
        Some(Media::Venue(venue)) => other("Location", &venue.title),
        Some(Media::Contact(contact)) => {
            other("Contact", &full_name(Some(&contact.first_name), Some(&contact.last_name)).unwrap_or_default())
        }
        Some(Media::Poll(poll)) => {
            let enums::Poll::Poll(poll) = &poll.poll;
            let enums::TextWithEntities::Entities(question) = &poll.question;
            other("Poll", &question.text)
        }
        Some(Media::ToDo(_)) => other("Checklist", caption),
        Some(Media::Game(_)) => other("Game", caption),
        Some(Media::Invoice(invoice)) => other("Invoice", &invoice.title),
        Some(Media::Dice(dice)) => Some((Kind::Other, dice.emoticon.clone())),
        Some(Media::Story(_)) => other("Story", caption),
        Some(Media::Giveaway(_) | Media::GiveawayResults(_)) => other("Giveaway", ""),
        Some(Media::PaidMedia(_)) => other("Paid media", caption),
        Some(Media::VideoStream(_)) => other("Live stream", ""),
        Some(Media::Widget(_) | Media::Unsupported) => Some((Kind::Other, UNSUPPORTED.to_owned())),
    }
}

const UNSUPPORTED: &str = "Unsupported message";

fn document(media: &types::MessageMediaDocument, caption: &str) -> Option<(Kind, String)> {
    use enums::DocumentAttribute as Attribute;
    let attributes = match &media.document {
        Some(enums::Document::Document(document)) => document.attributes.as_slice(),
        _ => &[],
    };
    let has = |wanted: fn(&Attribute) -> bool| attributes.iter().any(wanted);
    let (kind, name) = if has(|attribute| matches!(attribute, Attribute::Sticker(_))) {
        return Some((Kind::Sticker, "Sticker".to_owned()));
    } else if media.voice || has(|attribute| matches!(attribute, Attribute::Audio(audio) if audio.voice)) {
        (Kind::Voice, "Voice message")
    } else if media.round {
        (Kind::Video, "Video message")
    } else if has(|attribute| matches!(attribute, Attribute::Animated)) {
        (Kind::Video, "GIF")
    } else if media.video || has(|attribute| matches!(attribute, Attribute::Video(_))) {
        (Kind::Video, "Video")
    } else if has(|attribute| matches!(attribute, Attribute::Audio(_))) {
        (Kind::Audio, "Audio")
    } else {
        let file = attributes.iter().find_map(|attribute| match attribute {
            Attribute::Filename(name) => Some(name.file_name.as_str()),
            _ => None,
        });
        let detail = if caption.trim().is_empty() { file.unwrap_or_default() } else { caption };
        return Some((Kind::Document, placeholder("Document", detail)));
    };
    Some((kind, placeholder(name, caption)))
}

fn placeholder(kind: &str, detail: &str) -> String {
    match detail.trim() {
        "" => kind.to_owned(),
        detail => format!("{kind}: {detail}"),
    }
}

/// Only what a reader of the chat would miss.
fn service_text(action: &enums::MessageAction) -> Option<&'static str> {
    use enums::MessageAction as Action;
    Some(match action {
        Action::ChatCreate(_) => "Group created",
        Action::ChannelCreate(_) => "Channel created",
        Action::ChatAddUser(_)
        | Action::ChatJoinedByLink(_)
        | Action::ChatJoinedByRequest
        | Action::ChatJoinedViaCommunity(_) => "Joined the group",
        Action::ChatDeleteUser(_) => "Left the group",
        Action::ChatEditTitle(_) => "Name changed",
        Action::ChatEditPhoto(_) | Action::ChatDeletePhoto => "Picture changed",
        Action::ChannelMigrateFrom(_) | Action::ChatMigrateTo(_) => "The group became a supergroup",
        Action::PinMessage => "Message pinned",
        Action::PhoneCall(_) | Action::ConferenceCall(_) => "Call",
        Action::GroupCall(_) => "Voice chat",
        Action::ContactSignUp => "Joined Telegram",
        _ => return None,
    })
}

/// One sender's reaction. `date` is in seconds; None when the server does not tell.
#[derive(Debug, PartialEq)]
pub(crate) struct Reacted {
    pub sender: Peer,
    pub emoji: String,
    pub date: Option<i64>,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Reactions {
    pub known: Vec<Reacted>,
    /// Every reaction is in `known`: whoever is missing there took theirs back.
    pub complete: bool,
    /// Our own reaction is in `known`, or there is none.
    pub own_known: bool,
}

/// The app shows one reaction per sender and emoji that fonts have; custom ones are left out.
pub(crate) fn reactions(reactions: &types::MessageReactions, own: i64) -> Reactions {
    // Tags on notes to oneself are not reactions.
    if reactions.reactions_as_tags {
        return Reactions::default();
    }
    let counts = || reactions.results.iter().map(|enums::ReactionCount::Count(count)| count);
    let recent = reactions.recent_reactions.as_deref().unwrap_or_default();
    let mut known: Vec<Reacted> = Vec::new();
    for enums::MessagePeerReaction::Reaction(reaction) in recent {
        let Some(emoji) = plain(&reaction.reaction) else { continue };
        let sender = if reaction.my { Peer::User(own) } else { (&reaction.peer_id).into() };
        let made = Reacted { sender, emoji, date: Some(reaction.date.into()) };
        match known.iter_mut().find(|other| other.sender == sender) {
            Some(other) if other.date < made.date => *other = made,
            Some(_) => {}
            None => known.push(made),
        }
    }
    // The list shows the newest few; the counts always tell which are ours.
    if !known.iter().any(|reaction| reaction.sender == Peer::User(own)) {
        let mine = counts().filter(|count| count.chosen_order.is_some()).max_by_key(|count| count.chosen_order);
        if let Some(emoji) = mine.and_then(|count| plain(&count.reaction)) {
            known.push(Reacted { sender: Peer::User(own), emoji, date: None });
        }
    }
    let total: i64 = counts().map(|count| i64::from(count.count)).sum();
    Reactions { known, complete: !reactions.min && total == recent.len() as i64, own_known: !reactions.min }
}

fn plain(reaction: &enums::Reaction) -> Option<String> {
    match reaction {
        enums::Reaction::Emoji(reaction) => Some(reaction.emoticon.clone()),
        enums::Reaction::Paid => Some("\u{2b50}".to_owned()),
        enums::Reaction::Empty | enums::Reaction::CustomEmoji(_) => None,
    }
}

/// The chat's own mute time; None when it follows the setting for all chats of its kind, 0 when it is not muted.
pub(crate) fn mute(settings: &enums::PeerNotifySettings) -> Option<i64> {
    let enums::PeerNotifySettings::Settings(settings) = settings;
    settings.mute_until.map(|until| if until == i32::MAX { i64::MAX } else { until.max(0).into() })
}

/// In the form of `Event::ChatMuted`.
pub(crate) fn muted_until(own: Option<i64>, scope: Option<i64>) -> Option<i64> {
    own.or(scope).filter(|until| *until > 0)
}

#[cfg(test)]
#[path = "map_tests.rs"]
pub(crate) mod tests;
