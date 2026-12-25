use grammers_tl_types::{Deserializable, Serializable};

use super::*;

pub(crate) const OWN: i64 = 10;

type Field<'a> = &'a dyn Fn(&mut Vec<u8>);

/// The smallest form of a type: no flags, then its required fields.
fn build<T: Deserializable>(flag_words: usize, fields: &[Field]) -> T {
    let mut bytes = vec![0; flag_words * 4];
    fields.iter().for_each(|field| field(&mut bytes));
    T::from_bytes(&bytes).unwrap()
}

fn put<T: Serializable>(value: T) -> impl Fn(&mut Vec<u8>) {
    move |bytes| bytes.extend(value.to_bytes())
}

pub(crate) fn user_peer(user_id: i64) -> enums::Peer {
    types::PeerUser { user_id }.into()
}

pub(crate) fn group_peer(chat_id: i64) -> enums::Peer {
    types::PeerChat { chat_id }.into()
}

pub(crate) fn channel_peer(channel_id: i64) -> enums::Peer {
    types::PeerChannel { channel_id }.into()
}

pub(crate) fn text(id: i32, peer: enums::Peer, body: &str) -> types::Message {
    build(2, &[&put(id), &put(peer), &put(1000 + id), &put(body.to_owned())])
}

pub(crate) fn user(id: i64, name: &str) -> types::User {
    let user: types::User = build(2, &[&put(id)]);
    types::User { is_self: id == OWN, access_hash: Some(id * 100), first_name: Some(name.into()), ..user }
}

pub(crate) fn channel(id: i64, title: &str, broadcast: bool) -> types::Channel {
    let photo = enums::ChatPhoto::Empty;
    let channel: types::Channel = build(2, &[&put(id), &put(title.to_owned()), &put(photo), &put(0i32)]);
    types::Channel { access_hash: Some(id * 100), broadcast, megagroup: !broadcast, ..channel }
}

pub(crate) fn group(id: i64, title: &str) -> types::Chat {
    let photo = enums::ChatPhoto::Empty;
    build(1, &[&put(id), &put(title.to_owned()), &put(photo), &put(2i32), &put(0i32), &put(1i32)])
}

pub(crate) fn settings(mute_until: Option<i32>) -> enums::PeerNotifySettings {
    let settings: types::PeerNotifySettings = build(1, &[]);
    types::PeerNotifySettings { mute_until, ..settings }.into()
}

pub(crate) fn emoji(emoticon: &str) -> enums::Reaction {
    types::ReactionEmoji { emoticon: emoticon.into() }.into()
}

/// (sender, emoji, date) of each reaction, all of them listed.
pub(crate) fn reaction_list(made: &[(i64, &str, i32)]) -> types::MessageReactions {
    let results = made.iter().map(|(sender, name, _)| {
        types::ReactionCount { chosen_order: (*sender == OWN).then_some(1), reaction: emoji(name), count: 1 }.into()
    });
    let recent = made.iter().map(|(sender, name, date)| {
        let my = *sender == OWN;
        let (peer_id, reaction) = (user_peer(*sender), emoji(name));
        types::MessagePeerReaction { big: false, unread: false, my, peer_id, date: *date, reaction }.into()
    });
    types::MessageReactions {
        min: false,
        can_see_list: true,
        reactions_as_tags: false,
        results: results.collect(),
        recent_reactions: Some(recent.collect()),
        top_reactors: None,
    }
}

pub(crate) fn answer_to(id: i32) -> types::MessageReplyHeader {
    let header: types::MessageReplyHeader = build(1, &[]);
    types::MessageReplyHeader { reply_to_msg_id: Some(id), ..header }
}

/// Channel 3 is a broadcast channel; messages up to 5 were read; everybody is called "N<key>".
fn mapped_with(raw: impl Into<enums::Message>, quoted: &HashMap<(Peer, i32), Quote>) -> Option<Message> {
    let view = View {
        own: OWN,
        is_broadcast: &|peer| peer == Peer::Channel(3),
        name: &|peer| Some(format!("N{}", peer.key())),
        read_to: &|_| 5,
        quoted,
    };
    message(&raw.into(), &view)
}

fn mapped(raw: impl Into<enums::Message>) -> Message {
    mapped_with(raw, &HashMap::new()).unwrap()
}

#[test]
fn addresses_and_keys_go_both_ways() {
    for (peer, broadcast, address) in [
        (Peer::User(1), false, "1@user.tg"),
        (Peer::Group(2), false, "2@group.tg"),
        (Peer::Channel(3), false, "3@group.tg"),
        (Peer::Channel(3), true, "3@channel.tg"),
    ] {
        assert_eq!(peer.address(broadcast), address);
        assert!(Peer::from_address(address).contains(&peer));
        assert_eq!(Peer::from_key(peer.key()), peer);
    }
    for wrong in ["", "1", "x@user.tg", "-1@group.tg", "0@user.tg", "1@s.whatsapp.net"] {
        assert_eq!(Peer::from_address(wrong), []);
    }
}

#[test]
fn incoming_message_in_a_direct_chat() {
    let expected = Message {
        id: "7".into(),
        chat: ChatId("1@user.tg".into()),
        sender: "1@user.tg".into(),
        sender_name: Some("N1".into()),
        timestamp: 1007,
        body: "hi".into(),
        delivery: Delivery::Delivered,
        ..Message::default()
    };
    assert_eq!(mapped(text(7, user_peer(1), "hi")), expected);
}

#[test]
fn own_messages_have_the_own_sender_and_the_read_mark() {
    let own = |id| mapped(types::Message { out: true, from_id: Some(user_peer(OWN)), ..text(id, group_peer(2), "x") });
    let (read, sent) = (own(5), own(6));
    assert_eq!((read.sender.as_str(), read.sender_name, read.from_me), ("10@user.tg", None, true));
    assert_eq!((read.delivery, sent.delivery), (Delivery::Read, Delivery::Sent));
    // The server does not mark notes to oneself as sent.
    let note = mapped(text(6, user_peer(OWN), "note"));
    assert!(note.from_me && note.sender == "10@user.tg" && note.chat.0 == "10@user.tg");
}

#[test]
fn groups_and_channels_name_the_right_sender() {
    let member = mapped(types::Message { from_id: Some(user_peer(1)), ..text(7, channel_peer(4), "x") });
    assert_eq!((member.chat.0.as_str(), member.sender.as_str()), ("4@group.tg", "1@user.tg"));
    let admin = mapped(text(7, channel_peer(4), "x"));
    assert_eq!((admin.sender.as_str(), admin.sender_name.as_deref()), ("4@group.tg", Some("N-1000000000004")));
    // A channel post is from the channel, also our own one.
    for out in [false, true] {
        let raw = types::Message { post: true, out, post_author: Some("Eve".into()), ..text(7, channel_peer(3), "x") };
        let post = mapped(raw);
        assert_eq!((post.sender.as_str(), post.sender_name.as_deref()), ("3@channel.tg", Some("Eve")));
        assert_eq!(post.from_me, out);
    }
}

#[test]
fn media_becomes_a_kind_and_a_placeholder() {
    let with = |media: enums::MessageMedia, caption: &str| {
        let shown = mapped(types::Message { media: Some(media), ..text(7, user_peer(1), caption) });
        (shown.kind, shown.body)
    };
    let file = |attributes: Vec<enums::DocumentAttribute>| {
        let document: types::Document = {
            let empty = String::new;
            build(1, &[&put(1i64), &put(1i64), &put(Vec::<u8>::new()), &put(1i32), &put(empty()), &put(1i64), &put(2i32), &put(attributes)])
        };
        let media: types::MessageMediaDocument = build(1, &[]);
        types::MessageMediaDocument { document: Some(document.into()), ..media }
    };
    let named = || types::DocumentAttributeFilename { file_name: "a.pdf".into() }.into();
    let photo: types::MessageMediaPhoto = build(1, &[]);
    assert_eq!(with(photo.clone().into(), ""), (Kind::Photo, "Photo".into()));
    assert_eq!(with(photo.into(), "sea"), (Kind::Photo, "Photo: sea".into()));
    assert_eq!(with(file(vec![named()]).into(), ""), (Kind::Document, "Document: a.pdf".into()));
    assert_eq!(with(file(vec![named()]).into(), "bill"), (Kind::Document, "Document: bill".into()));
    let animated = enums::DocumentAttribute::Animated;
    assert_eq!(with(file(vec![animated, named()]).into(), ""), (Kind::Video, "GIF".into()));
    let voice = types::MessageMediaDocument { voice: true, ..file(vec![]) };
    assert_eq!(with(voice.into(), ""), (Kind::Voice, "Voice message".into()));
    let round = types::MessageMediaDocument { round: true, video: true, ..file(vec![]) };
    assert_eq!(with(round.into(), ""), (Kind::Video, "Video message".into()));
    let dice = types::MessageMediaDice { value: 3, emoticon: "\u{1f3b2}".into(), game_outcome: None };
    assert_eq!(with(dice.into(), ""), (Kind::Other, "\u{1f3b2}".into()));
    assert_eq!(with(enums::MessageMedia::Unsupported, ""), (Kind::Other, "Unsupported message".into()));
}

#[test]
fn service_messages_show_only_what_matters() {
    let service = |action| types::MessageService {
        out: false,
        mentioned: false,
        media_unread: false,
        reactions_are_possible: false,
        silent: false,
        post: false,
        legacy: false,
        id: 7,
        from_id: Some(user_peer(1)),
        peer_id: group_peer(2),
        saved_peer_id: None,
        reply_to: None,
        date: 1,
        action,
        reactions: None,
        ttl_period: None,
    };
    let left = mapped(service(types::MessageActionChatDeleteUser { user_id: 1 }.into()));
    assert_eq!((left.kind, left.body.as_str(), left.sender.as_str()), (Kind::Other, "Left the group", "1@user.tg"));
    assert_eq!(mapped_with(service(enums::MessageAction::HistoryClear), &HashMap::new()), None);
    assert_eq!(mapped_with(text(7, user_peer(1), " "), &HashMap::new()), None);
}

#[test]
fn quotes_come_from_the_answered_message() {
    let original = Message { body: "a".repeat(2000), id: "3".into(), sender: "1@user.tg".into(), ..Message::default() };
    let quote = quote_of(&original).unwrap();
    assert_eq!(quote.body.len(), QUOTE_LENGTH);
    assert_eq!(quote_of(&Message { deleted: true, ..original }), None);

    let quoted = HashMap::from([((Peer::User(1), 3), quote.clone())]);
    let reply = |header: types::MessageReplyHeader| {
        mapped_with(types::Message { reply_to: Some(header.into()), ..text(7, user_peer(1), "x") }, &quoted).unwrap().quote
    };
    assert_eq!(reply(answer_to(3)), Some(quote));
    assert_eq!(reply(types::MessageReplyHeader { quote_text: Some("part".into()), ..answer_to(3) }).unwrap().body, "part");
    assert_eq!(reply(answer_to(4)), None);
    // The first message of a forum topic, and a message of another chat, are no answers here.
    assert_eq!(reply(types::MessageReplyHeader { forum_topic: true, ..answer_to(3) }), None);
    assert_eq!(reply(types::MessageReplyHeader { reply_to_peer_id: Some(user_peer(2)), ..answer_to(3) }), None);
}

#[test]
fn an_edit_that_the_server_hides_is_none() {
    let edited = types::Message { edit_date: Some(2000), ..text(7, user_peer(1), "x") };
    assert_eq!((edited_at(&edited), mapped(edited.clone()).edited), (Some(2000), true));
    let hidden = types::Message { edit_hide: true, ..edited };
    assert_eq!((edited_at(&hidden), mapped(hidden).edited), (None, false));
}

#[test]
fn reactions_tell_whether_somebody_can_be_missing() {
    let one = |sender, name: &str, date| Reacted { sender: Peer::User(sender), emoji: name.into(), date };
    let all = reactions(&reaction_list(&[(1, "A", 5), (OWN, "B", 6)]), OWN);
    let expected = vec![one(1, "A", Some(5)), one(OWN, "B", Some(6))];
    assert_eq!(all, Reactions { known: expected, complete: true, own_known: true });

    // Only counts, as in channels: ours is marked there.
    let counts = types::MessageReactions { recent_reactions: None, ..reaction_list(&[(1, "A", 5), (OWN, "B", 6)]) };
    let expected = Reactions { known: vec![one(OWN, "B", None)], complete: false, own_known: true };
    assert_eq!(reactions(&counts, OWN), expected);

    // The newest of several by one person.
    let two = reactions(&reaction_list(&[(1, "A", 5), (1, "B", 9), (1, "C", 7)]), OWN);
    assert_eq!(two.known, [one(1, "B", Some(9))]);

    let short = types::MessageReactions { min: true, ..reaction_list(&[(1, "A", 5)]) };
    let short = reactions(&short, OWN);
    assert!(!short.complete && !short.own_known);
    let tags = types::MessageReactions { reactions_as_tags: true, ..reaction_list(&[(OWN, "A", 5)]) };
    assert_eq!(reactions(&tags, OWN), Reactions::default());
}

#[test]
fn mute_follows_the_kind_of_chat_unless_set() {
    assert_eq!(mute(&settings(None)), None);
    assert_eq!(mute(&settings(Some(0))), Some(0));
    assert_eq!(mute(&settings(Some(i32::MAX))), Some(i64::MAX));
    assert_eq!(muted_until(None, Some(9)), Some(9));
    assert_eq!(muted_until(Some(0), Some(9)), None);
    assert_eq!(muted_until(None, None), None);
}

#[test]
fn people_are_split_by_how_much_is_known() {
    let short = types::User { min: true, ..user(2, "Bo") };
    let nameless = types::User { first_name: None, username: Some("nick".into()), ..user(4, "") };
    let moved = types::Chat { deactivated: true, ..group(5, "Old") };
    let users = [user(OWN, "Me").into(), user(1, "Ann").into(), short.into(), nameless.into()];
    let people = People::new(&users, &[moved.into(), channel(3, "News", true).into()]);
    let name = |peer| people.name(peer);
    assert_eq!(name(Peer::User(OWN)).as_deref(), Some("Saved Messages"));
    assert_eq!(name(Peer::User(2)).as_deref(), Some("Bo"));
    assert_eq!(name(Peer::User(4)).as_deref(), Some("nick"));
    assert_eq!(people.closed, [Peer::Group(5)]);
    assert!(!people.full.iter().any(|person| person.peer == Peer::User(2)));
    let news = people.full.iter().find(|person| person.peer == Peer::Channel(3)).unwrap();
    assert!(news.broadcast && news.hash == Some(300));
}
