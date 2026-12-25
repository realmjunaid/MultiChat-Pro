//! Pure functions from core types to what the window shows.

use app_core::{Chat, Delivery, Kind, Message, Quote, Reaction};
use chrono::{DateTime, Datelike, TimeZone};
use slint::{ComponentHandle, Image, ModelRc, Rgb8Pixel, SharedPixelBuffer, VecModel};

use crate::{AppWindow, ChatFilter, ChatRow, Clock, MessageRow, QuoteRow, ReactionRow, Tick};

/// Number of tints in `Theme.tint-bg`.
const TINTS: u32 = 8;
/// Longest preview handed to the list; the row cuts it to its width.
const PREVIEW_CHARS: usize = 160;

/// Text a quote hands to the window, which shows three lines of it.
const QUOTE_CHARS: usize = 300;

/// Connects the helpers the window calls to draw itself. Call once per window.
pub fn connect(ui: &AppWindow) {
    ui.on_initial(|name| initial(&name).into());
    ui.global::<Clock>().on_within(|timestamp, seconds| {
        chrono::Utc::now().timestamp() - i64::from(timestamp) < i64::from(seconds)
    });
}

fn local<Tz: TimeZone>(timestamp: i64, now: &DateTime<Tz>) -> Option<DateTime<Tz>> {
    now.timezone().timestamp_opt(timestamp, 0).single()
}

/// "10:42 AM"
pub fn clock<Tz: TimeZone>(timestamp: i64, now: &DateTime<Tz>) -> String {
    let Some(at) = local(timestamp, now) else { return String::new() };
    let at = at.naive_local();
    at.format("%-I:%M %p").to_string()
}

/// Date chip in a conversation: "Today", "Yesterday", "Monday", "12/5/2026".
pub fn date_label<Tz: TimeZone>(timestamp: i64, now: &DateTime<Tz>) -> String {
    let Some(at) = local(timestamp, now) else { return String::new() };
    let day = at.date_naive();
    match (now.date_naive() - day).num_days() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        2..=6 => day.format("%A").to_string(),
        _ => format!("{}/{}/{}", day.month(), day.day(), day.year()),
    }
}

/// Time column of the chat list: the clock for today, else the date label.
/// Empty for a chat without messages.
pub fn chat_time<Tz: TimeZone>(timestamp: i64, now: &DateTime<Tz>) -> String {
    if timestamp <= 0 {
        return String::new();
    }
    match date_label(timestamp, now).as_str() {
        "Today" => clock(timestamp, now),
        label => label.to_owned(),
    }
}

/// Stable colour for a chat or sender id.
pub fn tint(id: &str) -> i32 {
    let hash = id.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ u32::from(b));
    (hash % TINTS) as i32
}

/// Part of a JID before the device and server: "8801@s.whatsapp.net" gives "8801".
fn jid_user(jid: &str) -> &str {
    jid.split(['@', ':']).next().unwrap_or(jid)
}

/// The name, or something readable when it is blank.
pub fn display_name(name: &str, jid: &str) -> String {
    match (name.trim(), jid_user(jid)) {
        ("", "") => "Unknown".into(),
        // Only these JIDs are phone numbers.
        ("", user) if jid.ends_with("@s.whatsapp.net") => format!("+{user}"),
        ("", user) => user.into(),
        (name, _) => name.into(),
    }
}

/// First letter of an account name for its avatar. Keeps Bangla vowel signs with their letter.
pub fn initial(name: &str) -> String {
    let mut chars = name.trim().chars();
    let Some(first) = chars.next() else { return "?".into() };
    let mut out: String = first.to_uppercase().collect();
    out.extend(chars.take_while(|c| ('\u{981}'..='\u{983}').contains(c) || ('\u{9bc}'..='\u{9cc}').contains(c)));
    out
}

/// One line for the chat list.
pub fn preview(body: &str) -> String {
    body.split_whitespace().flat_map(|w| [" ", w]).skip(1).flat_map(str::chars).take(PREVIEW_CHARS).collect()
}

/// True for one to three emoji and nothing else, which are shown large.
pub fn is_jumbo(body: &str) -> bool {
    let mut count = 0;
    let mut joined = false;
    let mut half_flag = false;
    for c in body.trim().chars() {
        match c as u32 {
            0x200d => joined = true,
            0xfe0f | 0x1f3fb..=0x1f3ff if count > 0 => {}
            0x1f1e6..=0x1f1ff => {
                if !half_flag {
                    count += 1;
                }
                half_flag = !half_flag;
            }
            0x1f300..=0x1faff | 0x2600..=0x27bf | 0x2b00..=0x2bff | 0x2300..=0x23ff => {
                if !joined {
                    count += 1;
                }
                joined = false;
            }
            _ => return false,
        }
    }
    (1..=3).contains(&count)
}

/// Text to send, or `None` when there is nothing but space.
pub fn outgoing(text: &str) -> Option<&str> {
    let text = text.trim();
    (!text.is_empty()).then_some(text)
}

pub fn tick(message: &Message) -> Tick {
    if message.from_me && !message.deleted { delivery_tick(message.delivery) } else { Tick::None }
}

pub fn delivery_tick(delivery: Delivery) -> Tick {
    match delivery {
        Delivery::Failed => Tick::Failed,
        Delivery::Pending => Tick::Pending,
        Delivery::Sent => Tick::Sent,
        Delivery::Delivered => Tick::Delivered,
        Delivery::Read => Tick::Read,
    }
}

pub fn chat_row<Tz: TimeZone>(chat: &Chat, now: &DateTime<Tz>) -> ChatRow {
    ChatRow {
        id: chat.id.0.as_str().into(),
        name: display_name(&chat.name, &chat.id.0).into(),
        preview: if chat.last_deleted {
            deleted_text(chat.last_from_me).into()
        } else {
            preview(&chat.last_body).into()
        },
        time: chat_time(chat.last_timestamp, now).into(),
        unread: i32::try_from(chat.unread).unwrap_or(i32::MAX),
        is_group: chat.is_group,
        tint: tint(&chat.id.0),
        tick: if chat.last_from_me && !chat.last_deleted && chat.last_timestamp > 0 {
            delivery_tick(chat.last_delivery)
        } else {
            Tick::None
        },
        sender: match &chat.last_sender_name {
            Some(name) if chat.is_group && !chat.last_from_me && !name.trim().is_empty() => {
                format!("{}: ", preview(name)).into()
            }
            _ => Default::default(),
        },
        deleted: chat.last_deleted,
        muted: chat.muted_until.is_some_and(|until| until > now.timestamp()),
        avatar: Default::default(),
        fresh: false,
    }
}

pub fn deleted_text(from_me: bool) -> &'static str {
    if from_me { "You deleted this message" } else { "This message was deleted" }
}

fn quote_row(quote: &Quote) -> QuoteRow {
    QuoteRow {
        id: quote.id.as_str().into(),
        sender_jid: quote.sender.as_str().into(),
        name: if quote.from_me {
            "You".into()
        } else {
            display_name(quote.sender_name.as_deref().unwrap_or_default(), &quote.sender).into()
        },
        body: match quote.body.trim() {
            "" => "Message".into(),
            body => body.chars().take(QUOTE_CHARS).collect::<String>().into(),
        },
        tint: if quote.from_me { 0 } else { tint(&quote.sender) },
    }
}

fn reaction_row(reaction: &Reaction) -> ReactionRow {
    ReactionRow {
        name: if reaction.from_me {
            "You".into()
        } else {
            display_name(reaction.sender_name.as_deref().unwrap_or_default(), &reaction.sender).into()
        },
        emoji: reaction.emoji.as_str().into(),
        from_me: reaction.from_me,
    }
}

/// Up to three different emoji, the most used first.
fn reaction_summary(reactions: &[Reaction]) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for reaction in reactions {
        match counts.iter_mut().find(|(emoji, _)| *emoji == reaction.emoji) {
            Some((_, count)) => *count += 1,
            None => counts.push((&reaction.emoji, 1)),
        }
    }
    counts.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    counts.into_iter().take(3).map(|(emoji, _)| emoji).collect()
}

pub fn matches_filter(chat: &Chat, filter: ChatFilter) -> bool {
    match filter {
        ChatFilter::Unread => chat.unread > 0,
        ChatFilter::Groups => chat.is_group,
        _ => true,
    }
}

/// `previous` is the message just above, which decides the date chip, tail and sender name.
pub fn message_row<Tz: TimeZone>(
    previous: Option<&Message>,
    message: &Message,
    is_group: bool,
    now: &DateTime<Tz>,
) -> MessageRow {
    let date = date_label(message.timestamp, now);
    let new_day = previous.is_none_or(|p| date_label(p.timestamp, now) != date);
    let first = new_day
        || previous.is_none_or(|p| p.from_me != message.from_me || (!p.from_me && p.sender != message.sender));
    let sender = if is_group && first && !message.from_me {
        display_name(message.sender_name.as_deref().unwrap_or_default(), &message.sender)
    } else {
        String::new()
    };
    MessageRow {
        id: message.id.as_str().into(),
        body: if message.deleted { deleted_text(message.from_me).into() } else { message.body.as_str().into() },
        time: clock(message.timestamp, now).into(),
        from_me: message.from_me,
        tick: tick(message),
        sender: sender.into(),
        tint: tint(&message.sender),
        first,
        date: if new_day { date.into() } else { Default::default() },
        jumbo: !message.deleted && message.quote.is_none() && is_jumbo(&message.body),
        expanded: false,
        sender_jid: message.sender.as_str().into(),
        author: if message.from_me {
            "You".into()
        } else {
            display_name(message.sender_name.as_deref().unwrap_or_default(), &message.sender).into()
        },
        is_text: message.kind == Kind::Text,
        timestamp: i32::try_from(message.timestamp).unwrap_or(i32::MAX),
        edited: message.edited && !message.deleted,
        deleted: message.deleted,
        quote: message.quote.as_ref().filter(|_| !message.deleted).map(quote_row).unwrap_or_default(),
        reactions: if message.reactions.is_empty() {
            Default::default()
        } else {
            ModelRc::new(VecModel::from_iter(message.reactions.iter().map(reaction_row)))
        },
        reaction_summary: reaction_summary(&message.reactions).into(),
        own_reaction: message.reactions.iter().find(|r| r.from_me).map(|r| r.emoji.as_str().into()).unwrap_or_default(),
        avatar: Default::default(),
        fresh: false,
    }
}

/// QR code with one pixel per module and no margin; the window scales it and adds the margin.
pub fn qr_image(payload: &str) -> anyhow::Result<Image> {
    let code = qrcode::QrCode::with_error_correction_level(payload, qrcode::EcLevel::L)
        .map_err(|e| anyhow::anyhow!("QR code: {e}"))?;
    let width = code.width() as u32;
    let mut pixels = SharedPixelBuffer::<Rgb8Pixel>::new(width, width);
    for (pixel, color) in pixels.make_mut_slice().iter_mut().zip(code.into_colors()) {
        let value = if color == qrcode::Color::Dark { 0 } else { 255 };
        *pixel = Rgb8Pixel::new(value, value, value);
    }
    Ok(Image::from_rgb8(pixels))
}

#[cfg(test)]
mod tests {
    use super::*;
    use app_core::ChatId;
    use chrono::{FixedOffset, NaiveDate};

    fn dhaka(day: u32, hour: u32, minute: u32) -> DateTime<FixedOffset> {
        NaiveDate::from_ymd_opt(2026, 12, day)
            .unwrap()
            .and_hms_opt(hour, minute, 0)
            .unwrap()
            .and_local_timezone(FixedOffset::east_opt(6 * 3600).unwrap())
            .unwrap()
    }

    fn message(id: &str, sender: &str, from_me: bool, at: DateTime<FixedOffset>) -> Message {
        Message {
            id: id.into(),
            chat: ChatId("g@g.us".into()),
            sender: sender.into(),
            sender_name: None,
            from_me,
            timestamp: at.timestamp(),
            body: "hi".into(),
            delivery: Delivery::Sent,
            ..Default::default()
        }
    }

    #[test]
    fn times_use_the_local_day_not_elapsed_hours() {
        let now = dhaka(25, 0, 30);
        assert_eq!(chat_time(dhaka(25, 0, 5).timestamp(), &now), "12:05 AM");
        assert_eq!(chat_time(dhaka(24, 23, 59).timestamp(), &now), "Yesterday");
        assert_eq!(chat_time(dhaka(23, 12, 0).timestamp(), &now), "Wednesday");
        assert_eq!(chat_time(dhaka(19, 12, 0).timestamp(), &now), "Saturday");
        assert_eq!(chat_time(dhaka(18, 12, 0).timestamp(), &now), "12/18/2026");
        assert_eq!(chat_time(0, &now), "");
        assert_eq!(clock(dhaka(25, 13, 7).timestamp(), &now), "1:07 PM");
        assert_eq!(date_label(dhaka(25, 0, 5).timestamp(), &now), "Today");
        // A phone clock slightly ahead must not break the label.
        assert_eq!(date_label(dhaka(26, 1, 0).timestamp(), &now), "12/26/2026");
    }

    #[test]
    fn names_fall_back_to_the_jid() {
        assert_eq!(display_name("  ", "8801@s.whatsapp.net"), "+8801");
        assert_eq!(display_name("", "8801:7@s.whatsapp.net"), "+8801");
        assert_eq!(display_name("", "77@lid"), "77");
        assert_eq!(display_name("", ""), "Unknown");
        assert_eq!(display_name("রহিম", "x@y"), "রহিম");
    }

    #[test]
    fn initials_keep_bangla_vowel_signs() {
        assert_eq!(initial("কিরণ"), "কি");
        assert_eq!(initial(" work"), "W");
        assert_eq!(initial(""), "?");
    }

    #[test]
    fn preview_is_one_short_line() {
        assert_eq!(preview(" a\n\nb\tc "), "a b c");
        assert_eq!(preview(""), "");
        assert_eq!(preview(&"ক্ষ".repeat(1000)).chars().count(), PREVIEW_CHARS);
    }

    #[test]
    fn jumbo_only_for_a_few_emoji() {
        for yes in ["😀", "❤️", "👍🏽", "👨‍👩‍👧‍👦", "🇧🇩", "😀😀 😀".replace(' ', "").as_str()] {
            assert!(is_jumbo(yes), "{yes}");
        }
        for no in ["", "😀😀😀😀", "ok 👍", "123", "ভালো", "\u{fe0f}"] {
            assert!(!is_jumbo(no), "{no}");
        }
    }

    #[test]
    fn blank_text_is_not_sent() {
        assert_eq!(outgoing(" \n\t "), None);
        assert_eq!(outgoing(" hi\nyou \n"), Some("hi\nyou"));
    }

    #[test]
    fn incoming_messages_have_no_tick() {
        let now = dhaka(25, 12, 0);
        assert_eq!(tick(&message("1", "a@x", false, now)), Tick::None);
        assert_eq!(tick(&message("1", "a@x", true, now)), Tick::Sent);
    }

    #[test]
    fn chat_previews_show_ticks_names_deletions_and_mute() {
        let now = dhaka(25, 12, 0);
        let chat = Chat {
            id: ChatId("g@g.us".into()),
            is_group: true,
            last_body: "hi".into(),
            last_timestamp: now.timestamp(),
            last_sender_name: Some("Mim\n".into()),
            muted_until: Some(i64::MAX),
            ..Default::default()
        };
        let row = chat_row(&chat, &now);
        assert_eq!((row.sender.as_str(), row.tick, row.muted), ("Mim: ", Tick::None, true));
        let own = Chat { last_from_me: true, last_delivery: Delivery::Read, muted_until: Some(5), ..chat.clone() };
        let row = chat_row(&own, &now);
        assert_eq!((row.sender.as_str(), row.tick, row.muted), ("", Tick::Read, false));
        let deleted = Chat { last_deleted: true, last_body: String::new(), ..own };
        let row = chat_row(&deleted, &now);
        assert_eq!((row.preview.as_str(), row.tick, row.deleted), ("You deleted this message", Tick::None, true));
        assert_eq!(chat_row(&Chat { is_group: false, ..chat }, &now).sender, "");
    }

    #[test]
    fn telegram_groups_name_senders_and_channels_do_not() {
        let now = dhaka(25, 12, 0);
        let chat = |id: &str, is_group| Chat {
            id: ChatId(id.into()),
            is_group,
            last_sender_name: Some("Mim".into()),
            last_body: "hi".into(),
            last_timestamp: now.timestamp(),
            ..Default::default()
        };
        let (group, channel) = (chat("5@group.tg", true), chat("5@channel.tg", false));
        assert_eq!(chat_row(&group, &now).sender, "Mim: ");
        assert_eq!(chat_row(&channel, &now).sender, "");
        assert!(matches_filter(&group, ChatFilter::Groups) && !matches_filter(&channel, ChatFilter::Groups));
        let photo = Message { kind: Kind::Photo, ..message("1", "5@channel.tg", false, now) };
        let row = message_row(None, &photo, false, &now);
        assert_eq!((row.sender.as_str(), row.is_text), ("", false));
    }

    #[test]
    fn deleted_messages_show_no_quote_tick_or_edit() {
        let now = dhaka(25, 12, 0);
        let quote = Quote { body: " ".into(), sender: "7@s.whatsapp.net".into(), ..Default::default() };
        let mut m = Message { edited: true, quote: Some(quote), ..message("1", "a@x", true, now) };
        let row = message_row(None, &m, false, &now);
        assert_eq!((row.quote.name.as_str(), row.quote.body.as_str(), row.edited), ("+7", "Message", true));
        m.deleted = true;
        let row = message_row(None, &m, false, &now);
        assert_eq!((row.quote.name.as_str(), row.tick, row.edited), ("", Tick::None, false));
    }

    #[test]
    fn reactions_are_summed_up() {
        let r = |emoji: &str, from_me| Reaction { emoji: emoji.into(), from_me, ..Default::default() };
        let all = [r("👍", false), r("❤️", false), r("❤️", true), r("😂", false), r("😮", false)];
        assert_eq!(reaction_summary(&all), "❤️👍😂");
        let m = Message { reactions: all.into(), ..message("1", "a@x", true, dhaka(25, 1, 0)) };
        assert_eq!(message_row(None, &m, false, &dhaka(25, 12, 0)).own_reaction, "❤️");
    }

    #[test]
    fn runs_dates_and_group_names() {
        let now = dhaka(25, 12, 0);
        let a1 = message("1", "a@x", false, dhaka(24, 23, 58));
        let a2 = message("2", "a@x", false, dhaka(24, 23, 59));
        let a3 = message("3", "a@x", false, dhaka(25, 0, 1));
        let b = message("4", "b@x", false, dhaka(25, 0, 2));

        let row = message_row(None, &a1, true, &now);
        assert_eq!((row.date.as_str(), row.first, row.sender.as_str()), ("Yesterday", true, "a"));
        let row = message_row(Some(&a1), &a2, true, &now);
        assert_eq!((row.date.as_str(), row.first, row.sender.as_str()), ("", false, ""));
        // A new day starts a new run even with the same sender.
        let row = message_row(Some(&a2), &a3, true, &now);
        assert_eq!((row.date.as_str(), row.first, row.sender.as_str()), ("Today", true, "a"));
        let row = message_row(Some(&a3), &b, true, &now);
        assert_eq!((row.date.as_str(), row.first, row.sender.as_str()), ("", true, "b"));
        // One-to-one chats never show a name.
        assert_eq!(message_row(Some(&a3), &b, false, &now).sender, "");
    }

    #[test]
    fn qr_has_finder_pattern_and_rejects_too_much() {
        let image = qr_image("2@demo,payload").unwrap();
        let pixels = image.to_rgb8().unwrap();
        assert_eq!(pixels.width(), pixels.height());
        assert!(pixels.as_slice()[..7].iter().all(|p| p.r == 0));
        assert_eq!(pixels.as_slice()[7].r, 255);
        assert!(qr_image(&"x".repeat(5000)).is_err());
    }
}
