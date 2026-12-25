//! Types shared by the engine, the store and the UI. No WhatsApp library types leak in here.

/// Folder-safe local account id, e.g. "a1".
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AccountId(pub String);

/// WhatsApp JID as text. Telegram chats use the same shape: `<id>@user.tg`, `<id>@group.tg`
/// (basic groups and supergroups) and `<id>@channel.tg` (broadcast channels).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ChatId(pub String);

/// Declared in delivery order, so `max` never moves a message backwards.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Delivery {
    Failed,
    #[default]
    Pending,
    Sent,
    Delivered,
    Read,
}

/// Names one message. An id alone is not unique.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct MessageKey {
    pub chat: ChatId,
    /// Same form as `Message::sender`.
    pub sender: String,
    pub id: String,
}

/// The message a reply answers, as it was when the reply was written.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Quote {
    pub id: String,
    pub sender: String,
    pub sender_name: Option<String>,
    pub from_me: bool,
    pub body: String,
}

/// One per sender and message.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reaction {
    pub sender: String,
    pub sender_name: Option<String>,
    pub from_me: bool,
    pub emoji: String,
}

/// What a message is. Only `Text` can be edited.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Text,
    Photo,
    Video,
    Voice,
    Audio,
    Document,
    Sticker,
    /// Contact, location, poll and so on.
    Other,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Message {
    pub id: String,
    pub chat: ChatId,
    pub sender: String,
    pub sender_name: Option<String>,
    pub from_me: bool,
    /// Unix seconds.
    pub timestamp: i64,
    /// Text, or a placeholder such as "Photo" for kinds not supported yet.
    pub body: String,
    pub kind: Kind,
    /// Meaningful only when `from_me`.
    pub delivery: Delivery,
    pub quote: Option<Quote>,
    /// Filled by the store; always empty in engine events.
    pub reactions: Vec<Reaction>,
    pub edited: bool,
    /// Deleted for everyone: `body` and `quote` are empty.
    pub deleted: bool,
}

impl Message {
    pub fn key(&self) -> MessageKey {
        MessageKey { chat: self.chat.clone(), sender: self.sender.clone(), id: self.id.clone() }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Chat {
    pub id: ChatId,
    pub name: String,
    pub is_group: bool,
    pub last_body: String,
    pub last_timestamp: i64,
    pub unread: u32,
    pub last_from_me: bool,
    /// Meaningful only when `last_from_me`.
    pub last_delivery: Delivery,
    pub last_sender_name: Option<String>,
    pub last_deleted: bool,
    /// Unix seconds; `i64::MAX` is forever. May lie in the past.
    pub muted_until: Option<i64>,
}

/// What a Telegram login asks the user for next.
#[derive(Clone, Debug, PartialEq)]
pub enum LoginStep {
    Phone,
    /// `wrong` after a code that was not accepted.
    Code { wrong: bool },
    /// Two-step verification. `hint` is the user's own reminder and may be empty.
    Password { hint: String, wrong: bool },
}

/// Answer to asking for a profile picture.
#[derive(Clone, Debug, PartialEq)]
pub enum Avatar {
    /// No picture, or hidden from us.
    None,
    /// Still the one with the tag we sent along.
    Unchanged,
    /// Small preview picture, as JPEG bytes.
    New { tag: String, jpeg: Vec<u8> },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Raw QR payload to render; replaces any earlier one.
    Qr(String),
    Connected { own_jid: String },
    Disconnected,
    /// Session is gone; a new QR scan is needed. Local chats stay.
    LoggedOut,
    /// Live message: raises unread when not from us.
    Message(Message),
    /// Old messages from the phone: never raises unread or notifies.
    History(Vec<Message>),
    ChatName { chat: ChatId, name: String },
    ChatUnread { chat: ChatId, unread: u32 },
    Delivery { chat: ChatId, ids: Vec<String>, delivery: Delivery },
    /// `emoji: None` takes the sender's reaction back. The newest timestamp wins.
    Reaction {
        target: MessageKey,
        sender: String,
        sender_name: Option<String>,
        from_me: bool,
        emoji: Option<String>,
        timestamp: i64,
    },
    Edited { target: MessageKey, body: String, timestamp: i64 },
    Deleted { target: MessageKey },
    ChatMuted { chat: ChatId, until: Option<i64> },
    /// One person's chat was known under two addresses. Everything of `from` now belongs to `to`,
    /// and the address `from` becomes `to` wherever it names a sender, in every chat.
    ChatMoved { from: ChatId, to: ChatId },
    /// A message sent from here got its final id from the server.
    Renumbered { target: MessageKey, id: String },
    /// Telegram only: the login waits for this.
    Login(LoginStep),
    /// The profile picture of this person or group changed; a cached one is stale.
    AvatarChanged { jid: String },
}

/// Receives engine events. For `Message`,
/// `Reaction`, `Edited` and `Deleted`, the engine acknowledges to WhatsApp
/// only after this returns `Ok`, so implementations must persist first.
/// Called from engine threads; must not block on the UI.
pub trait EventSink: Send + Sync + 'static {
    fn handle(&self, account: &AccountId, event: Event) -> anyhow::Result<()>;
}
