use std::sync::Arc;

use app_core::{ChatId, Delivery, Event, Kind};
use whatsapp_rust::Jid;
use whatsapp_rust::proto_helpers::MessageBuilderExt;
use whatsapp_rust::time::Timestamp;
use whatsapp_rust::types::events::InboundMessage;
use whatsapp_rust::types::message::{MessageInfo, MessageSource};
use whatsapp_rust::types::presence::ReceiptType;
use whatsapp_rust::waproto::protobuf::MessageField;
use whatsapp_rust::waproto::whatsapp as wa;
use whatsapp_rust::waproto::whatsapp::web_message_info::Status;

use super::*;

const OWN: &str = "8801000000001@s.whatsapp.net";
const PEER: &str = "8801000000002@s.whatsapp.net";
const OTHER: &str = "8801000000003@s.whatsapp.net";
const GROUP: &str = "120363000000000001@g.us";

fn jid(text: &str) -> Jid {
    text.parse().unwrap()
}

fn message(change: impl FnOnce(&mut wa::Message)) -> wa::Message {
    let mut message = wa::Message::default();
    change(&mut message);
    message
}

fn wrap(inner: wa::Message) -> MessageField<wa::message::FutureProofMessage> {
    let mut wrapper = wa::message::FutureProofMessage::default();
    wrapper.message = MessageField::some(inner);
    MessageField::some(wrapper)
}

fn inbound(chat: &str, sender: &str, from_me: bool, message: wa::Message) -> InboundMessage {
    let info = MessageInfo {
        id: "ID1".into(),
        source: MessageSource {
            chat: jid(chat),
            sender: jid(sender),
            is_from_me: from_me,
            is_group: chat.ends_with("@g.us"),
            ..Default::default()
        },
        push_name: "Rahim".into(),
        timestamp: Timestamp::from_secs(1_700_000_000).unwrap(),
        ..Default::default()
    };
    InboundMessage::builder().message(Arc::new(message)).info(Arc::new(info)).build()
}

fn map_live(m: &InboundMessage) -> Option<app_core::Message> {
    let (chat, sender, own) = (&m.info.source.chat, &m.info.source.sender, &jid(OWN));
    live(m, &Frame { chat, sender, own, named: named(&m.message, is_group(chat)) })
}

fn map_change(chat: &str, sender: &str, message: &wa::Message, admin: bool) -> Option<Event> {
    let (chat, sender, own) = (&jid(chat), &jid(sender), &jid(OWN));
    let frame = Frame { chat, sender, own, named: named(message, is_group(chat)) };
    change(message, &frame, Some("Rahim".into()), 50, admin)
}

fn key(id: &str, remote: &str, from_me: bool, participant: Option<&str>) -> wa::MessageKey {
    let mut key = wa::MessageKey::default();
    key.id = Some(id.into());
    key.remote_jid = Some(remote.into());
    key.from_me = Some(from_me);
    key.participant = participant.map(Into::into);
    key
}

fn protocol(kind: ProtocolType, key: wa::MessageKey, text: Option<&str>) -> wa::Message {
    message(|m| {
        let mut protocol = wa::message::ProtocolMessage::default();
        protocol.r#type = Some(kind);
        protocol.key = MessageField::some(key);
        protocol.timestamp_ms = Some(70_000);
        if let Some(text) = text {
            protocol.edited_message = MessageField::some(wa::Message::text(text));
        }
        m.protocol_message = MessageField::some(protocol);
    })
}

fn reaction(key: wa::MessageKey, emoji: &str) -> wa::Message {
    message(|m| {
        let mut reaction = wa::message::ReactionMessage::default();
        reaction.key = MessageField::some(key);
        reaction.text = Some(emoji.into());
        reaction.sender_timestamp_ms = Some(60_500);
        m.reaction_message = MessageField::some(reaction);
    })
}

fn reply(id: &str, author: &str, quoted: wa::Message) -> wa::Message {
    let mut context = wa::ContextInfo::default();
    context.stanza_id = Some(id.into());
    context.participant = Some(author.into());
    context.quoted_message = MessageField::some(quoted);
    wa::Message::text_with_context("answer", context)
}

fn target(chat: &str, sender: &str, id: &str) -> MessageKey {
    MessageKey { chat: ChatId(chat.into()), sender: sender.into(), id: id.into() }
}

#[test]
fn text_kinds() {
    assert_eq!(body(&wa::Message::text("আমার সোনার বাংলা")).unwrap(), "আমার সোনার বাংলা");
    let extended = message(|m| {
        let mut text = wa::message::ExtendedTextMessage::default();
        text.text = Some("link".into());
        m.extended_text_message = MessageField::some(text);
    });
    assert_eq!(body(&extended).unwrap(), "link");
}

#[test]
fn wrappers_are_opened() {
    let ephemeral = message(|m| m.ephemeral_message = wrap(wa::Message::text("gone soon")));
    let edited = message(|m| m.edited_message = wrap(wa::Message::text("new")));
    let nested = message(|m| m.ephemeral_message = wrap(edited.clone()));
    assert_eq!(body(&ephemeral).unwrap(), "gone soon");
    assert_eq!(body(&edited).unwrap(), "new");
    assert_eq!(body(&nested).unwrap(), "new");
}

#[test]
fn media_placeholders() {
    use wa::message::*;
    let photo = message(|m| m.image_message = MessageField::some(ImageMessage::default()));
    let video = message(|m| m.video_message = MessageField::some(VideoMessage::default()));
    let document = message(|m| m.document_message = MessageField::some(DocumentMessage::default()));
    let sticker = message(|m| m.sticker_message = MessageField::some(StickerMessage::default()));
    let voice = message(|m| {
        let mut audio = AudioMessage::default();
        audio.ptt = Some(true);
        m.audio_message = MessageField::some(audio);
    });
    let music = message(|m| m.audio_message = MessageField::some(AudioMessage::default()));
    let contact = message(|m| m.contact_message = MessageField::some(Default::default()));
    let kinds: Vec<_> = [&photo, &video, &voice, &music, &document, &sticker, &contact, &wa::Message::text("Photo")]
        .into_iter()
        .map(|m| {
            // The same live, written on the phone, and in history.
            let live = map_live(&inbound(PEER, PEER, false, m.clone())).unwrap().kind;
            assert_eq!(map_live(&inbound(PEER, OWN, true, m.clone())).unwrap().kind, live);
            let mut item = old("a", false, None, None);
            item.message.as_option_mut().unwrap().message = MessageField::some(m.clone());
            let mut conversation = wa::Conversation::default();
            conversation.messages = vec![item];
            assert_eq!(history(&conversation, &jid(PEER), &jid(OWN), Jid::clone).messages[0].kind, live);
            live
        })
        .collect();
    use Kind::*;
    assert_eq!(kinds, [Photo, Video, Voice, Audio, Document, Sticker, Other, Text]);
    let names: Vec<_> = [photo, video, voice, music, document, sticker].iter().map(|m| body(m).unwrap()).collect();
    assert_eq!(names, ["Photo", "Video", "Voice message", "Audio", "Document", "Sticker"]);
}

#[test]
fn captions_and_file_names_are_kept() {
    let photo = message(|m| {
        let mut image = wa::message::ImageMessage::default();
        image.caption = Some("Cox's Bazar".into());
        m.image_message = MessageField::some(image);
    });
    let file = message(|m| {
        let mut document = wa::message::DocumentMessage::default();
        document.file_name = Some("a.pdf".into());
        m.document_message = MessageField::some(document);
    });
    assert_eq!(body(&photo).unwrap(), "Photo: Cox's Bazar");
    assert_eq!(body(&file).unwrap(), "Document: a.pdf");
}

#[test]
fn nothing_to_show_gives_none() {
    let revoke = message(|m| {
        let mut protocol = wa::message::ProtocolMessage::default();
        protocol.r#type = Some(wa::message::protocol_message::Type::REVOKE);
        m.protocol_message = MessageField::some(protocol);
    });
    let keys = message(|m| m.sender_key_distribution_message = MessageField::some(Default::default()));
    let reaction = message(|m| m.reaction_message = MessageField::some(Default::default()));
    for silent in [wa::Message::default(), revoke, keys, reaction] {
        assert_eq!(body(&silent), None);
        assert_eq!(map_live(&inbound(PEER, PEER, false, silent)), None);
    }
}

#[test]
fn live_direct_message() {
    let mapped = map_live(&inbound(PEER, PEER, false, wa::Message::text("hi"))).unwrap();
    assert_eq!(mapped.id, "ID1");
    assert_eq!(mapped.chat, ChatId(PEER.into()));
    assert_eq!(mapped.sender, PEER);
    assert_eq!(mapped.sender_name.as_deref(), Some("Rahim"));
    assert_eq!(mapped.timestamp, 1_700_000_000);
    assert!(!mapped.from_me);
}

#[test]
fn live_group_message_keeps_its_sender() {
    let mapped = map_live(&inbound(GROUP, PEER, false, wa::Message::text("hi"))).unwrap();
    assert_eq!(mapped.chat, ChatId(GROUP.into()));
    assert_eq!(mapped.sender, PEER);
}

#[test]
fn message_from_the_phone_is_ours_and_already_sent() {
    let mapped = map_live(&inbound(PEER, OWN, true, wa::Message::text("hi"))).unwrap();
    assert!(mapped.from_me);
    assert_eq!(mapped.chat, ChatId(PEER.into()));
    assert_eq!(mapped.sender, OWN);
    assert_eq!(mapped.delivery, Delivery::Sent);
}

#[test]
fn status_and_channels_are_not_chats() {
    assert!(is_chat(&jid(PEER)) && is_chat(&jid(GROUP)) && is_chat(&jid("99@lid")));
    assert!(!is_chat(&jid("status@broadcast")) && !is_chat(&jid("120363000000000009@newsletter")));
}

fn old(id: &str, from_me: bool, participant: Option<&str>, status: Option<Status>) -> wa::HistorySyncMsg {
    let mut key = wa::MessageKey::default();
    key.id = Some(id.into());
    key.from_me = Some(from_me);
    key.participant = participant.map(Into::into);
    let mut info = wa::WebMessageInfo::default();
    info.key = MessageField::some(key);
    info.message = MessageField::some(wa::Message::text(id));
    info.message_timestamp = Some(100);
    info.push_name = Some("Karim".into());
    info.status = status;
    let mut item = wa::HistorySyncMsg::default();
    item.message = MessageField::some(info);
    item
}

#[test]
fn history_of_a_group() {
    let mut conversation = wa::Conversation::default();
    conversation.name = Some("Family".into());
    conversation.unread_count = Some(3);
    conversation.messages = vec![
        old("b", true, None, Some(Status::READ)),
        old("a", false, Some("77@lid"), None),
        wa::HistorySyncMsg::default(),
    ];
    let mapped = history(&conversation, &jid(GROUP), &jid(OWN), |sender| {
        if sender.is_lid() { jid(PEER) } else { sender.clone() }
    });
    assert_eq!(mapped.name.as_deref(), Some("Family"));
    assert_eq!(mapped.unread, 3);
    let [first, second] = mapped.messages.as_slice() else { panic!("two messages expected") };
    assert_eq!((first.sender.as_str(), first.from_me, first.timestamp), (PEER, false, 100));
    assert_eq!(first.sender_name.as_deref(), Some("Karim"));
    assert_eq!((second.sender.as_str(), second.from_me, second.delivery), (OWN, true, Delivery::Read));
}

#[test]
fn history_of_a_direct_chat_marked_unread() {
    let mut conversation = wa::Conversation::default();
    conversation.name = Some(" ".into());
    conversation.marked_as_unread = Some(true);
    conversation.messages = vec![old("a", false, None, None)];
    let mapped = history(&conversation, &jid(PEER), &jid(OWN), Jid::clone);
    assert_eq!((mapped.name, mapped.unread), (None, 1));
    assert_eq!(mapped.messages[0].sender, PEER);
}

/// The store re-sends whatever is Pending, so old messages must never look pending.
#[test]
fn history_never_gives_pending() {
    for (status, expected) in [
        (None, Delivery::Sent),
        (Some(Status::ERROR), Delivery::Failed),
        (Some(Status::PENDING), Delivery::Sent),
        (Some(Status::SERVER_ACK), Delivery::Sent),
        (Some(Status::DELIVERY_ACK), Delivery::Delivered),
        (Some(Status::PLAYED), Delivery::Read),
    ] {
        assert_eq!(history_delivery(status), expected);
    }
}

#[test]
fn receipts() {
    let peer = |kind| receipt(&kind, false, false);
    assert_eq!(peer(ReceiptType::Sent), Some(Receipt::Delivery(Delivery::Sent)));
    assert_eq!(peer(ReceiptType::Delivered), Some(Receipt::Delivery(Delivery::Delivered)));
    assert_eq!(peer(ReceiptType::Inactive), Some(Receipt::Delivery(Delivery::Delivered)));
    assert_eq!(peer(ReceiptType::Read), Some(Receipt::Delivery(Delivery::Read)));
    assert_eq!(peer(ReceiptType::Played), Some(Receipt::Delivery(Delivery::Read)));
    assert_eq!(peer(ReceiptType::Retry), None);
    // Our own devices: a read clears unread, a delivery says nothing about the peer.
    assert_eq!(receipt(&ReceiptType::ReadSelf, true, false), Some(Receipt::ReadByUs));
    assert_eq!(receipt(&ReceiptType::ReadSelf, true, true), Some(Receipt::ReadByUs));
    assert_eq!(receipt(&ReceiptType::Delivered, true, false), None);
    // One group member's receipt does not speak for the whole group.
    assert_eq!(receipt(&ReceiptType::Read, false, true), None);
}

/// The phone lists the newest message first; the store keeps the order for equal seconds.
#[test]
fn history_is_oldest_first() {
    let at = |id, time| {
        let mut item = old(id, false, None, None);
        item.message.as_option_mut().unwrap().message_timestamp = Some(time);
        item
    };
    let mut conversation = wa::Conversation::default();
    conversation.messages = vec![at("d", 101), at("c", 100), at("b", 100), at("e", 102), at("a", 99)];
    let mapped = history(&conversation, &jid(PEER), &jid(OWN), Jid::clone);
    let ids: Vec<_> = mapped.messages.iter().map(|message| message.id.as_str()).collect();
    assert_eq!(ids, ["a", "b", "c", "d", "e"]);
}

/// The key in a reaction is written from the side of the person who reacts.
#[test]
fn reactions_name_the_author_of_their_message() {
    let author = |chat, sender, key| match map_change(chat, sender, &reaction(key, "x"), false) {
        Some(Event::Reaction { target, .. }) => target.sender,
        other => panic!("{other:?}"),
    };
    // The peer reacts to ours, then to their own; then we do both on the phone.
    assert_eq!(author(PEER, PEER, key("M", OWN, false, None)), OWN);
    assert_eq!(author(PEER, PEER, key("M", OWN, true, None)), PEER);
    assert_eq!(author(PEER, OWN, key("M", PEER, false, None)), PEER);
    assert_eq!(author(PEER, OWN, key("M", PEER, true, None)), OWN);
    assert_eq!(author(GROUP, PEER, key("M", GROUP, false, Some(OWN))), OWN);
    assert_eq!(author(GROUP, PEER, key("M", GROUP, false, Some(OTHER))), OTHER);
    assert_eq!(author(GROUP, PEER, key("M", GROUP, true, Some(PEER))), PEER);
}

#[test]
fn a_reaction_and_its_removal() {
    let given = |emoji: &str| map_change(PEER, PEER, &reaction(key("M", OWN, false, None), emoji), false).unwrap();
    let expected = |emoji: Option<&str>| Event::Reaction {
        target: target(PEER, OWN, "M"),
        sender: PEER.into(),
        sender_name: Some("Rahim".into()),
        from_me: false,
        emoji: emoji.map(Into::into),
        timestamp: 60_500,
    };
    assert_eq!(given("❤"), expected(Some("❤")));
    assert_eq!(given(""), expected(None));
    // Without an author in a group, or for a status, there is no message to put it on.
    assert_eq!(map_change(GROUP, PEER, &reaction(key("M", GROUP, false, None), "x"), false), None);
    let status = key("M", "status@broadcast", false, Some(OWN));
    assert_eq!(map_change(PEER, PEER, &reaction(status, "x"), false), None);
}

#[test]
fn an_edit_is_a_change_and_not_a_message() {
    let edit = protocol(ProtocolType::MESSAGE_EDIT, key("M", OWN, true, None), Some("fixed"));
    let changed = map_change(PEER, PEER, &edit, false).unwrap();
    assert_eq!(changed, Event::Edited { target: target(PEER, PEER, "M"), body: "fixed".into(), timestamp: 70_000 });
    assert_eq!(map_live(&inbound(PEER, PEER, false, edit)), None);
}

#[test]
fn only_the_author_edits_and_only_an_admin_deletes_for_others() {
    let foreign = |kind, admin| {
        let change = protocol(kind, key("M", GROUP, false, Some(OTHER)), Some("fake"));
        map_change(GROUP, PEER, &change, admin)
    };
    assert_eq!(foreign(ProtocolType::MESSAGE_EDIT, false), None);
    assert_eq!(foreign(ProtocolType::MESSAGE_EDIT, true), None);
    assert_eq!(foreign(ProtocolType::REVOKE, false), None);
    assert_eq!(foreign(ProtocolType::REVOKE, true), Some(Event::Deleted { target: target(GROUP, OTHER, "M") }));

    // Claims that a message of someone else is their own: it can only ever hit their own.
    let claim = protocol(ProtocolType::REVOKE, key("M", GROUP, true, Some(OTHER)), None);
    assert_eq!(map_change(GROUP, PEER, &claim, false), Some(Event::Deleted { target: target(GROUP, PEER, "M") }));

    // Nobody is an admin in a direct chat.
    let ours = protocol(ProtocolType::REVOKE, key("M", OWN, false, None), None);
    assert_eq!(map_change(PEER, PEER, &ours, true), None);
    let own = protocol(ProtocolType::REVOKE, key("M", PEER, true, None), None);
    assert_eq!(map_change(PEER, OWN, &own, false), Some(Event::Deleted { target: target(PEER, OWN, "M") }));
}

#[test]
fn replies_carry_their_quote() {
    let mapped = map_live(&inbound(GROUP, PEER, false, reply("Q", OWN, wa::Message::text("asked")))).unwrap();
    assert_eq!(mapped.body, "answer");
    let quote = mapped.quote.unwrap();
    assert_eq!((quote.id.as_str(), quote.sender.as_str(), quote.from_me), ("Q", OWN, true));
    assert_eq!(quote.body, "asked");

    let photo = message(|m| m.image_message = MessageField::some(Default::default()));
    let quote = map_live(&inbound(PEER, PEER, false, reply("Q", PEER, photo))).unwrap().quote.unwrap();
    assert_eq!((quote.body.as_str(), quote.from_me), ("Photo", false));

    let long = wa::Message::text("আ".repeat(QUOTE_LENGTH + 5));
    let quote = map_live(&inbound(PEER, PEER, false, reply("Q", PEER, long))).unwrap().quote.unwrap();
    assert_eq!(quote.body.chars().count(), QUOTE_LENGTH);

    let empty = map_live(&inbound(PEER, PEER, false, reply("Q", PEER, wa::Message::default()))).unwrap();
    assert_eq!(empty.quote.unwrap().body, "", "the original may be gone");
    let forwarded = wa::Message::text_with_context("news", wa::ContextInfo::default());
    assert_eq!(map_live(&inbound(PEER, PEER, false, forwarded)).unwrap().quote, None);
}

#[test]
fn quoting_a_message() {
    let mut message = app_core::Message {
        id: "Q".into(),
        sender: PEER.into(),
        sender_name: Some("Rahim".into()),
        body: "x".repeat(QUOTE_LENGTH + 1),
        ..Default::default()
    };
    let quote = quote_of(&message).unwrap();
    assert_eq!((quote.id.as_str(), quote.sender.as_str(), quote.sender_name.as_deref()), ("Q", PEER, Some("Rahim")));
    assert_eq!(quote.body.len(), QUOTE_LENGTH);
    message.deleted = true;
    assert_eq!(quote_of(&message), None);
}

#[test]
fn history_changes_follow_the_messages() {
    let mut wrapped = old("edited", false, Some(PEER), None);
    let inner = protocol(ProtocolType::MESSAGE_EDIT, key("edited", GROUP, true, None), Some("new text"));
    wrapped.message.as_option_mut().unwrap().message = MessageField::some(message(|m| m.edited_message = wrap(inner)));

    let mut deleted = old("deleted", false, Some(PEER), None);
    let info = deleted.message.as_option_mut().unwrap();
    info.message = MessageField::none();
    info.message_stub_type = Some(wa::web_message_info::StubType::REVOKE);

    let mut liked = old("liked", true, None, None);
    let by = |from_me, participant, emoji: &str| {
        let mut reaction = wa::Reaction::default();
        reaction.key = MessageField::some(key("R", GROUP, from_me, participant));
        reaction.text = Some(emoji.into());
        reaction.sender_timestamp_ms = Some(90_000);
        reaction
    };
    liked.message.as_option_mut().unwrap().reactions =
        vec![by(true, None, "a"), by(false, Some("77@lid"), "b"), by(false, None, "nobody")];

    let mut answer = old("answer", false, Some(PEER), None);
    answer.message.as_option_mut().unwrap().message =
        MessageField::some(reply("liked", "77@lid", wa::Message::text("asked")));

    let mut conversation = wa::Conversation::default();
    conversation.messages = vec![answer, liked, deleted, wrapped];
    let mapped = history(&conversation, &jid(GROUP), &jid(OWN), |sender| {
        if sender.is_lid() { jid(OTHER) } else { sender.clone() }
    });

    let shown: Vec<_> =
        mapped.messages.iter().map(|m| (m.id.as_str(), m.body.as_str(), m.edited, m.deleted)).collect();
    assert_eq!(
        shown,
        [
            ("edited", "new text", true, false),
            ("deleted", "", false, true),
            ("liked", "liked", false, false),
            ("answer", "answer", false, false),
        ]
    );
    assert_eq!(mapped.messages[3].quote.as_ref().unwrap().sender, OTHER);
    let like = |sender: &str, emoji: &str| Event::Reaction {
        target: target(GROUP, OWN, "liked"),
        sender: sender.into(),
        sender_name: None,
        from_me: sender == OWN,
        emoji: Some(emoji.into()),
        timestamp: 90_000,
    };
    assert_eq!(
        mapped.changes,
        [
            Event::Edited { target: target(GROUP, PEER, "edited"), body: "new text".into(), timestamp: 70_000 },
            Event::Deleted { target: target(GROUP, PEER, "deleted") },
            like(OWN, "a"),
            like(OTHER, "b"),
        ]
    );
}

#[test]
fn mute_times() {
    let action = |muted, end| {
        let mut action = wa::sync_action_value::MuteAction::default();
        action.muted = Some(muted);
        action.mute_end_timestamp = end;
        muted_until(&action)
    };
    assert_eq!(action(true, Some(1_789_834_000_000)), Some(1_789_834_000));
    assert_eq!(action(true, Some(-1)), Some(i64::MAX));
    assert_eq!(action(true, None), Some(i64::MAX));
    assert_eq!(action(false, Some(1_789_834_000_000)), None);

    let conversation = |end| {
        let mut conversation = wa::Conversation::default();
        conversation.mute_end_time = end;
        history(&conversation, &jid(PEER), &jid(OWN), Jid::clone).muted
    };
    assert_eq!(conversation(None), None);
    assert_eq!(conversation(Some(0)), Some(None));
    assert_eq!(conversation(Some(1_789_834_000)), Some(Some(1_789_834_000)));
    assert_eq!(conversation(Some(1_789_834_000_000)), Some(Some(1_789_834_000)));
    assert_eq!(conversation(Some(u64::MAX)), Some(Some(i64::MAX)));
}

/// The store keeps the newest change by this number, so every source must give the same unit.
#[test]
fn changes_are_timed_in_milliseconds() {
    let time = |event| match event {
        Some(Event::Reaction { timestamp, .. } | Event::Edited { timestamp, .. }) => timestamp,
        other => panic!("{other:?}"),
    };
    let own = || key("M", OWN, true, None);
    let edit = || protocol(ProtocolType::MESSAGE_EDIT, own(), Some("new"));
    // `map_change` receives the message at second 50.
    assert_eq!(time(map_change(PEER, PEER, &reaction(own(), "x"), false)), 60_500);
    assert_eq!(time(map_change(PEER, PEER, &edit(), false)), 70_000);
    let (mut untimed, mut untimed_edit) = (reaction(own(), "x"), edit());
    untimed.reaction_message.as_option_mut().unwrap().sender_timestamp_ms = None;
    untimed_edit.protocol_message.as_option_mut().unwrap().timestamp_ms = None;
    assert_eq!(time(map_change(PEER, PEER, &untimed, false)), 50_000);
    assert_eq!(time(map_change(PEER, PEER, &untimed_edit, false)), 50_000);

    // History, from message second 100: without own times, both a reaction and an edited text.
    let mut item = old("M", false, None, None);
    let info = item.message.as_option_mut().unwrap();
    info.message = MessageField::some(message(|m| m.edited_message = wrap(wa::Message::text("new"))));
    let mut like = wa::Reaction::default();
    like.key = MessageField::some(key("R", PEER, true, None));
    like.text = Some("x".into());
    info.reactions = vec![like];
    let mut conversation = wa::Conversation::default();
    conversation.messages = vec![item];
    let changes = history(&conversation, &jid(PEER), &jid(OWN), Jid::clone).changes;
    assert_eq!(changes.into_iter().map(|change| time(Some(change))).collect::<Vec<_>>(), [100_000, 100_000]);

    // What we send ourselves is timed like what the others receive.
    assert_eq!(changed_at(&edit()), Some(70_000));
    assert_eq!(changed_at(&reaction(own(), "x")), Some(60_500));
}
