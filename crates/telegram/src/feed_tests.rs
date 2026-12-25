use super::*;
use crate::map::tests::{channel_peer, text, user_peer};

fn state(pts: i32, channels: &[(i64, i32)]) -> UpdatesState {
    let channels = channels.iter().map(|(id, pts)| ChannelState { id: *id, pts: *pts }).collect();
    UpdatesState { pts, qts: 1, date: 1, seq: 1, channels }
}

fn short(update: impl Into<enums::Update>) -> UpdatesLike {
    UpdatesLike::Updates(types::UpdateShort { update: update.into(), date: 0 }.into())
}

fn message(id: i32, pts: i32) -> UpdatesLike {
    short(types::UpdateNewMessage { message: text(id, user_peer(1), "x").into(), pts, pts_count: 1 })
}

fn post(id: i32, channel: i64, pts: i32) -> UpdatesLike {
    short(types::UpdateNewChannelMessage { message: text(id, channel_peer(channel), "x").into(), pts, pts_count: 1 })
}

/// A feed with nothing missing.
fn caught_up(pts: i32, channels: &[(i64, i32)]) -> Feed {
    let mut feed = Feed::new(state(pts, channels));
    let nothing = types::updates::DifferenceEmpty { date: 2, seq: 1 };
    feed.apply_difference(nothing.into(), Instant::now());
    feed
}

#[test]
fn a_start_asks_for_the_account_but_for_no_channel() {
    let mut feed = Feed::new(state(5, &[(3, 30)]));
    assert_eq!(feed.difference().unwrap().pts, 5);
    let now = Instant::now();
    feed.apply_difference(types::updates::DifferenceEmpty { date: 2, seq: 1 }.into(), now);
    assert!(feed.difference().is_none() && feed.channel_difference(now).is_none());
}

#[test]
fn a_message_is_taken_once_and_a_gap_is_asked_for() {
    let mut feed = caught_up(5, &[]);
    let now = Instant::now();
    assert_eq!(feed.take(message(1, 6), |_| true, now).updates.len(), 1);
    assert_eq!(feed.take(message(1, 6), |_| true, now).updates.len(), 0);
    assert_eq!(feed.unsaved().pts, 6);
    // Number 7 is missing.
    assert_eq!(feed.take(message(3, 8), |_| true, now).updates.len(), 0);
    assert!(feed.deadline() < now + Duration::from_secs(1));
    assert_eq!(feed.unsaved().pts, 6);
}

#[test]
fn a_saved_channel_state_finds_what_is_missing() {
    let mut feed = caught_up(5, &[(3, 30)]);
    let now = Instant::now();
    assert_eq!(feed.take(post(1, 3, 31), |_| true, now).updates.len(), 1);
    assert_eq!(feed.unsaved().channels, [ChannelState { id: 3, pts: 31 }]);
    feed.saved();
    assert_eq!(feed.unsaved().channels, []);
    // The server's newest state must not replace ours.
    feed.take(short(types::UpdateChannelTooLong { channel_id: 3, pts: Some(50) }), |_| true, now);
    let (id, request) = feed.channel_difference(now).unwrap();
    assert_eq!((id, request.pts, request.limit), (3, 31, CHANNEL_LIMIT));

    let missed = types::updates::ChannelDifference {
        r#final: true,
        pts: 50,
        timeout: None,
        new_messages: vec![text(9, channel_peer(3), "x").into()],
        other_updates: vec![types::UpdateReadChannelOutbox { channel_id: 3, max_id: 9 }.into()],
        chats: vec![],
        users: vec![],
    };
    let batch = feed.apply_channel_difference(3, missed.into());
    assert!(batch.late && matches!(batch.updates[..], [enums::Update::NewChannelMessage(_), enums::Update::ReadChannelOutbox(_)]));
    assert_eq!(feed.unsaved().channels, [ChannelState { id: 3, pts: 50 }]);
    assert!(feed.channel_difference(now).is_none());
}

#[test]
fn news_of_an_unknown_channel_are_reported_as_such() {
    let mut feed = caught_up(5, &[]);
    let now = Instant::now();
    let batch = feed.take(short(types::UpdateChannelTooLong { channel_id: 3, pts: Some(50) }), |_| true, now);
    assert_eq!(batch.unknown, [3]);
}

#[test]
fn a_quiet_channel_is_not_asked_for() {
    let mut feed = caught_up(5, &[(3, 30)]);
    let now = Instant::now();
    feed.take(short(types::UpdateChannelTooLong { channel_id: 3, pts: None }), |_| true, now);
    assert!(feed.channel_difference(now + FRESH).is_none());
    // Its state is not lost: the next update still shows the gap.
    feed.take(post(1, 3, 40), |_| true, now);
    assert_eq!(feed.unsaved().channels, []);
}

#[test]
fn a_newer_state_in_the_chat_list_asks_for_the_difference() {
    let mut feed = caught_up(5, &[(3, 30)]);
    let now = Instant::now();
    feed.learn(3, 30, now);
    feed.learn(4, 7, now);
    assert!(feed.channel_difference(now).is_none());
    feed.learn(3, 35, now);
    assert_eq!(feed.channel_difference(now).unwrap().1.pts, 30);
}

#[test]
fn a_channel_with_too_much_missed_keeps_its_newest_messages() {
    let mut feed = caught_up(5, &[(3, 30)]);
    let now = Instant::now();
    feed.take(short(types::UpdateChannelTooLong { channel_id: 3, pts: None }), |_| true, now);
    feed.channel_difference(now).unwrap();
    let dialog = types::Dialog {
        pinned: false,
        unread_mark: false,
        view_forum_as_messages: false,
        peer: channel_peer(3),
        top_message: 90,
        read_inbox_max_id: 0,
        read_outbox_max_id: 0,
        unread_count: 4,
        unread_mentions_count: 0,
        unread_reactions_count: 0,
        unread_poll_votes_count: 0,
        notify_settings: crate::map::tests::settings(None),
        pts: Some(900),
        draft: None,
        folder_id: None,
        ttl_period: None,
    };
    let newest = types::updates::ChannelDifferenceTooLong {
        r#final: true,
        timeout: None,
        dialog: dialog.into(),
        messages: vec![text(90, channel_peer(3), "x").into()],
        chats: vec![],
        users: vec![],
    };
    let batch = feed.apply_channel_difference(3, newest.into());
    assert_eq!(batch.skipped.unwrap().messages.len(), 1);
    assert_eq!(feed.unsaved().channels, [ChannelState { id: 3, pts: 900 }]);
}

#[test]
fn a_short_message_from_a_stranger_is_asked_for() {
    let mut feed = caught_up(5, &[]);
    let update = types::UpdateShortMessage {
        out: false,
        mentioned: false,
        media_unread: false,
        silent: false,
        id: 1,
        user_id: 1,
        message: "x".into(),
        pts: 6,
        pts_count: 1,
        date: 1,
        fwd_from: None,
        via_bot_id: None,
        reply_to: None,
        entities: None,
        ttl_period: None,
    };
    let batch = feed.take(UpdatesLike::Updates(update.into()), |_| false, Instant::now());
    assert!(batch.updates.is_empty() && feed.difference().is_some());
}
