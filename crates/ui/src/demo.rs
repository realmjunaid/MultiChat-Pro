//! Sample data under `--demo`. Nothing here touches the network or the disk.

use std::{
    cell::RefCell,
    collections::HashMap,
    path::PathBuf,
    rc::{Rc, Weak},
    time::Duration,
};

use app_core::{Avatar, Chat, ChatId, Delivery, Message, Quote, Reaction};
use chrono::{DateTime, Local};
use slint::{ComponentHandle, Image, ModelRc, Timer, VecModel};

use crate::{
    AccountRow, AppWindow, Connection, Service, TelegramStep,
    avatars::{Avatars, decode, sample},
    timeline::Timeline,
    view,
};

const PAGE: usize = 50;
const ME: &str = "8801999999999@s.whatsapp.net";

struct Account {
    name: &'static str,
    service: Service,
    connection: Connection,
    picture: Image,
    /// While logged out of Telegram.
    step: TelegramStep,
    error: &'static str,
    chats: Vec<Chat>,
    messages: HashMap<String, Vec<Message>>,
}

struct State {
    accounts: Vec<Account>,
    current: usize,
    avatars: Avatars,
    open: Option<String>,
    timeline: Option<Timeline>,
    drafts: HashMap<(usize, String), String>,
    next_id: u32,
    /// Telegram's API keys were entered.
    has_keys: bool,
}

const NAMES: [&str; 14] = [
    "Rahim Uddin", "আম্মু", "Nusrat Jahan", "Office", "বিশ্ববিদ্যালয় বন্ধুরা", "Tanvir", "Family ❤️",
    "Sadia Islam", "ক্রিকেট টিম 🏏", "Arif Hossain", "Landlord", "ডাঃ রফিকুল ইসলাম", "Mim", "Dhaka Riders",
];
const LINES: [&str; 14] = [
    "Kemon acho?",
    "ভালো আছি, তুমি কেমন আছো?",
    "The meeting moved to 4 PM. Can you still make it?",
    "হ্যাঁ, আসছি 👍",
    "শুভ জন্মদিন! 🎂🎉 অনেক অনেক শুভেচ্ছা",
    "Ok",
    "কৃষ্ণচূড়া, জ্যোৎস্না, বিদ্যুৎ, শ্রদ্ধা, স্ত্রী, উজ্জ্বল, লক্ষ্মী, দ্বন্দ্ব, রাষ্ট্র, ঞ্জ ঙ্ক্ষ",
    "Sent you the file yesterday, please check when you get time.\nNo hurry.",
    "😂😂",
    "পরীক্ষার ফলাফল প্রকাশিত হয়েছে, ওয়েবসাইটে গিয়ে দেখে নাও।",
    "Where are you?",
    "On my way, 10 minutes 🚗",
    "ধন্যবাদ ❤️",
    "👨‍👩‍👧‍👦 👍🏽 🇧🇩 flags, families and skin tones",
];

fn quote(m: &Message) -> Option<Quote> {
    Some(Quote {
        id: m.id.clone(),
        sender: m.sender.clone(),
        sender_name: m.sender_name.clone(),
        from_me: m.from_me,
        body: m.body.clone(),
    })
}

fn conversation(chat: &ChatId, is_group: bool, count: usize, end: i64) -> Vec<Message> {
    let channel = chat.0.ends_with("@channel.tg");
    let mut messages: Vec<Message> = (0..count)
        .map(|i| {
            // Two or three in a row from one side, as people write.
            let turn = i / 3;
            let from_me = turn % 2 == 1 && !channel;
            let speaker = if is_group { turn % 5 } else { 0 };
            let body = match i {
                _ if i + 4 == count && count >= PAGE => {
                    "এটি একটি দীর্ঘ বার্তা। This is a long message with অক্ষর and words. ".repeat(60).chars().take(3000).collect()
                }
                _ => LINES[(i * 5 + turn) % LINES.len()].to_owned(),
            };
            Message {
                id: format!("{}-{i}", chat.0),
                chat: chat.clone(),
                sender: if from_me { ME.into() } else if channel { chat.0.clone() } else { format!("88017000000{speaker}@s.whatsapp.net") },
                // One group member has no known name.
                sender_name: (speaker != 4).then(|| NAMES[speaker * 2 + 1].to_owned()),
                from_me,
                timestamp: end - (count - 1 - i) as i64 * 1_500,
                body,
                delivery: match count - i {
                    1..=2 => Delivery::Sent,
                    3..=5 if !chat.0.ends_with(".tg") => Delivery::Delivered,
                    _ => Delivery::Read,
                },
                ..Default::default()
            }
        })
        .collect();
    let reaction = |emoji: &str, name: &str, from_me| Reaction {
        sender: if from_me { ME.into() } else { format!("{name}@lid") },
        sender_name: Some(name.into()),
        from_me,
        emoji: emoji.into(),
    };
    for i in 0..count {
        match i % 9 {
            1 => {
                messages[i].reactions = if is_group {
                    vec![reaction("❤️", "আম্মু", false), reaction("👍", "", true), reaction("❤️", "Tanvir", false)]
                } else {
                    vec![reaction("👍", "", true)]
                }
            }
            3 => messages[i].edited = true,
            4 => messages[i].quote = quote(&messages[i - 3]),
            // Every other one answers the very long message.
            6 => messages[i].quote = quote(&messages[if i > 480 { count - 4 } else { i - 2 }]),
            7 => (messages[i].body, messages[i].deleted) = (String::new(), true),
            _ => {}
        }
    }
    messages
}

fn account(name: &'static str, service: Service, connection: Connection, chats: usize, now: i64) -> Account {
    let mut account = Account {
        name,
        service,
        connection,
        // An account without chats has no picture.
        picture: (chats > 0).then(|| decode(&sample(name.len() as u32))).flatten().unwrap_or_default(),
        step: TelegramStep::ApiKeys,
        error: "",
        chats: Vec::new(),
        messages: HashMap::new(),
    };
    for i in 0..chats {
        let is_group = [3, 4, 6, 8, 13].contains(&(i % NAMES.len()));
        let server = match (service, is_group) {
            (Service::WhatsApp, true) => "g.us",
            (Service::WhatsApp, false) => "s.whatsapp.net",
            (Service::Telegram, true) => "group.tg",
            (Service::Telegram, false) if i == 1 => "channel.tg",
            (Service::Telegram, false) => "user.tg",
        };
        let id = ChatId(format!("88018{i:08}@{server}"));
        let name = match i {
            5 => "A very long name that goes on and on, মোহাম্মদ আব্দুল্লাহ আল মামুন চৌধুরী (University, second year)".into(),
            7 => String::new(),
            _ if i < NAMES.len() => NAMES[i].into(),
            _ => format!("{} {}", NAMES[i % NAMES.len()], i / NAMES.len() + 1),
        };
        let end = now - (i * i) as i64 * 700 - 60;
        let count = match i {
            0 => 500,
            2 => 2,
            // Ends with a deleted message.
            3 => 8,
            // Ends with our own.
            _ if i % 3 == 2 => 6,
            _ => 9,
        };
        let messages = conversation(&id, is_group, count, end);
        let last = messages.last().expect("every demo chat has messages");
        account.chats.push(Chat {
            id: id.clone(),
            name,
            is_group,
            last_body: last.body.clone(),
            last_timestamp: end,
            unread: match i {
                1 => 3,
                4 => 128,
                6 => 1,
                _ => 0,
            },
            last_from_me: last.from_me,
            last_delivery: last.delivery,
            last_sender_name: last.sender_name.clone(),
            last_deleted: last.deleted,
            muted_until: [4, 9].contains(&i).then_some(i64::MAX),
        });
        account.messages.insert(id.0, messages);
    }
    account
}

impl State {
    fn new(now: i64, avatars: Avatars) -> Self {
        Self {
            accounts: vec![
                account("Personal", Service::WhatsApp, Connection::Connected, 200, now),
                account("Work", Service::WhatsApp, Connection::Offline, 12, now - 5_000),
                account("নতুন", Service::WhatsApp, Connection::LoggedOut, 0, now),
                account("Tuli", Service::Telegram, Connection::Connected, 12, now - 900),
            ],
            current: 0,
            avatars,
            open: None,
            timeline: None,
            drafts: HashMap::new(),
            next_id: 0,
            has_keys: false,
        }
    }

    fn chat(&mut self, id: &str) -> Option<&mut Chat> {
        self.accounts[self.current].chats.iter_mut().find(|c| c.id.0 == id)
    }

    fn show_accounts(&self, ui: &AppWindow) {
        let rows: Vec<_> = self
            .accounts
            .iter()
            .enumerate()
            .map(|(i, a)| AccountRow {
                id: format!("d{i}").into(),
                name: a.name.into(),
                unread: a.chats.iter().map(|c| c.unread as i32).sum(),
                connection: a.connection,
                service: a.service,
                picture: a.picture.clone(),
            })
            .collect();
        ui.set_accounts(ModelRc::new(VecModel::from(rows)));
        ui.set_selected_account(self.current as i32);
        let account = &self.accounts[self.current];
        ui.set_connection(account.connection);
        ui.set_telegram_step(account.step);
        ui.set_telegram_error(account.error.into());
        ui.set_telegram_hint("pet's name".into());
    }

    fn show_chats(&self, ui: &AppWindow, now: &DateTime<Local>) {
        let account = &self.accounts[self.current];
        let query = ui.get_query().to_lowercase();
        let filter = ui.get_filter();
        let mut chats: Vec<_> = account
            .chats
            .iter()
            .filter(|c| view::matches_filter(c, filter))
            .filter(|c| {
                query.is_empty()
                    || c.name.to_lowercase().contains(&query)
                    || account.messages[&c.id.0].iter().any(|m| m.body.to_lowercase().contains(&query))
            })
            .collect();
        chats.sort_by_key(|c| std::cmp::Reverse(c.last_timestamp));
        let rows: Vec<_> = chats.into_iter().map(|c| view::chat_row(c, now)).collect();
        ui.set_chats(self.avatars.chats(rows));
    }

    /// Opens a chat, or closes the open one when `id` is empty.
    fn open(&mut self, ui: &AppWindow, id: &str, now: &DateTime<Local>) {
        if let Some(old) = self.open.take() {
            self.drafts.insert((self.current, old), ui.get_draft().into());
        }
        ui.set_draft(self.drafts.remove(&(self.current, id.to_owned())).unwrap_or_default().into());
        ui.set_emoji_open(false);
        let Some(chat) = self.chat(id) else {
            self.timeline = None;
            ui.set_messages(Default::default());
            ui.set_selected_chat("".into());
            return;
        };
        chat.unread = 0;
        let chat = chat.clone();
        let row = view::chat_row(&chat, now);
        let messages = &self.accounts[self.current].messages[id];
        let timeline = Timeline::new(&messages[messages.len().saturating_sub(PAGE)..], chat.is_group, now).with_avatars(&self.avatars);
        ui.set_chat_name(row.name);
        ui.set_chat_subtitle(if chat.is_group { "আম্মু, Office, Tanvir, Sadia Islam, You".into() } else { "".into() });
        ui.set_chat_is_group(chat.is_group);
        ui.set_chat_tint(row.tint);
        ui.set_chat_read_only(id.ends_with("@channel.tg"));
        ui.set_messages(timeline.model());
        ui.set_selected_chat(id.into());
        self.avatars.show_header(ui, id);
        self.timeline = Some(timeline);
        self.open = Some(id.to_owned());
        ui.invoke_chat_opened();
    }

    fn load_older(&mut self, ui: &AppWindow, now: &DateTime<Local>) {
        let (Some(id), Some(timeline)) = (&self.open, &mut self.timeline) else { return };
        let Some((_, oldest)) = timeline.oldest() else { return };
        let all = &self.accounts[self.current].messages[id];
        let end = all.iter().position(|m| m.id == oldest).unwrap_or(0);
        let added = timeline.prepend(&all[end.saturating_sub(PAGE)..end], now);
        ui.invoke_older_added(added);
    }

    /// Returns the new message's id when the account is online.
    fn send(&mut self, ui: &AppWindow, text: &str, reply_to: Option<(&str, &str)>, now: &DateTime<Local>) -> Option<String> {
        let text = view::outgoing(text)?;
        let open = self.open.clone()?;
        self.next_id += 1;
        let quote = reply_to.and_then(|(id, sender)| self.message(id, sender)).and_then(|m| quote(m));
        let message = Message {
            id: format!("sent-{}", self.next_id),
            chat: ChatId(open.clone()),
            sender: ME.into(),
            sender_name: None,
            from_me: true,
            timestamp: now.timestamp(),
            body: text.to_owned(),
            delivery: Delivery::Pending,
            quote,
            ..Default::default()
        };
        self.timeline.as_mut()?.push(&message, now);
        let chat = self.chat(&open)?;
        chat.last_body = message.body.clone();
        chat.last_timestamp = message.timestamp;
        (chat.last_from_me, chat.last_delivery, chat.last_deleted) = (true, message.delivery, false);
        let id = message.id.clone();
        self.accounts[self.current].messages.get_mut(&open)?.push(message);
        ui.invoke_message_added(true);
        (self.accounts[self.current].connection == Connection::Connected).then_some(id)
    }

    fn message(&mut self, id: &str, sender: &str) -> Option<&mut Message> {
        let messages = self.accounts[self.current].messages.get_mut(self.open.as_ref()?)?;
        messages.iter_mut().find(|m| m.id == id && m.sender == sender)
    }

    /// Changes a message of the open chat. Like the real app, only with a connection.
    fn change(
        &mut self,
        ui: &AppWindow,
        id: &str,
        sender: &str,
        now: &DateTime<Local>,
        change: impl FnOnce(&mut Message),
    ) -> bool {
        if self.accounts[self.current].connection != Connection::Connected {
            ui.invoke_show_notice("No connection. Try again when you are online.".into());
            return false;
        }
        let Some(message) = self.message(id, sender) else { return false };
        change(message);
        let message = message.clone();
        if let Some(timeline) = &self.timeline {
            timeline.update(&message, now);
        }
        ui.invoke_message_added(false);
        let open = message.chat.0.clone();
        let is_last = self.accounts[self.current].messages[&open].last().is_some_and(|m| m.id == message.id);
        if is_last && let Some(chat) = self.chat(&open) {
            (chat.last_body, chat.last_deleted) = (message.body, message.deleted);
            self.show_chats(ui, now);
        }
        true
    }

    fn deliver(&mut self, id: &str, delivery: Delivery) {
        for m in self.accounts.iter_mut().flat_map(|a| a.messages.values_mut()).flatten() {
            if m.id == id {
                m.delivery = delivery;
            }
        }
        for account in &mut self.accounts {
            for chat in &mut account.chats {
                if account.messages[&chat.id.0].last().is_some_and(|m| m.id == id) {
                    chat.last_delivery = delivery;
                }
            }
        }
        if let Some(timeline) = &self.timeline {
            timeline.set_delivery(&[id.to_owned()], delivery);
        }
    }
}

/// Pictures made by code; every fourth person has none.
fn avatars(state: Weak<RefCell<State>>) -> Avatars {
    Avatars::new(PathBuf::new(), move |jid, _| {
        let (state, jid) = (state.clone(), jid.to_owned());
        Timer::single_shot(Duration::from_millis(30), move || {
            let Some(avatars) = state.upgrade().map(|s| s.borrow().avatars.clone()) else { return };
            let seed: u32 = jid.bytes().filter(u8::is_ascii_digit).fold(0, |n, b| (n * 10 + u32::from(b - b'0')) % 9973);
            let answer = if seed % 4 == 3 {
                Avatar::None
            } else {
                Avatar::New { tag: String::new(), jpeg: sample(seed) }
            };
            avatars.answer(&jid, Ok(answer));
        });
    })
}

/// Fills the window with sample data and answers its callbacks.
pub fn attach(ui: &AppWindow) -> anyhow::Result<()> {
    let state = Rc::new_cyclic(|weak| {
        RefCell::new(State::new(Local::now().timestamp(), avatars(weak.clone())))
    });
    ui.set_version(env!("CARGO_PKG_VERSION").into());
    ui.set_qr(view::qr_image(&format!("2@demo-only-not-a-login,{}", "0123456789abcdef".repeat(12)))?);
    view::connect(ui);
    {
        let state = state.borrow();
        state.show_accounts(ui);
        state.show_chats(ui, &Local::now());
    }

    // Every callback gets the window and the state; none runs inside another.
    let with = {
        let (weak, state) = (ui.as_weak(), state.clone());
        move |f: &dyn Fn(&AppWindow, &mut State, &DateTime<Local>)| {
            if let Some(ui) = weak.upgrade() {
                f(&ui, &mut state.borrow_mut(), &Local::now());
            }
        }
    };
    let (w, own) = (with.clone(), Rc::downgrade(&state));
    ui.on_select_account(move |i| {
        w(&|ui, state, now| {
            let i = i as usize;
            if i >= state.accounts.len() || i == state.current {
                return;
            }
            state.open(ui, "", now);
            state.current = i;
            state.avatars = avatars(own.clone());
            ui.set_query("".into());
            ui.set_filter(crate::ChatFilter::All);
            state.show_accounts(ui);
            state.show_chats(ui, now);
        })
    });
    let w = with.clone();
    ui.on_add_account(move || {
        w(&|ui, state, now| {
            state.open(ui, "", now);
            let at = state.accounts.iter().take_while(|a| a.service == Service::WhatsApp).count();
            state.accounts.insert(at, account("New account", Service::WhatsApp, Connection::LoggedOut, 0, 0));
            state.current = at;
            state.show_accounts(ui);
            state.show_chats(ui, now);
        })
    });
    let w = with.clone();
    ui.on_add_telegram_account(move || {
        w(&|ui, state, now| {
            state.open(ui, "", now);
            let mut new = account("New Telegram", Service::Telegram, Connection::LoggedOut, 0, 0);
            new.step = if state.has_keys { TelegramStep::Qr } else { TelegramStep::ApiKeys };
            state.accounts.push(new);
            state.current = state.accounts.len() - 1;
            state.show_accounts(ui);
            state.show_chats(ui, now);
        })
    });
    // A pretend login: the code 0 is wrong, anything else is right.
    let w = with.clone();
    let login = Rc::new(move |step: TelegramStep, error: &'static str| {
        let w = w.clone();
        Timer::single_shot(Duration::from_millis(300), move || {
            w(&|ui, state, _| {
                let current = state.current;
                let account = &mut state.accounts[current];
                (account.step, account.error) = (step, error);
                state.has_keys = true;
                let account = &mut state.accounts[current];
                if step == TelegramStep::Busy {
                    account.connection = Connection::Connected;
                }
                state.show_accounts(ui);
            })
        });
    });
    let l = login.clone();
    ui.on_submit_api_keys(move |_, _| l(TelegramStep::Qr, ""));
    let l = login.clone();
    ui.on_use_phone(move || l(TelegramStep::Phone, ""));
    let l = login.clone();
    ui.on_use_qr(move || l(TelegramStep::Qr, ""));
    let l = login.clone();
    ui.on_submit_phone(move |_| l(TelegramStep::Code, ""));
    let l = login.clone();
    ui.on_submit_code(move |code| match code.as_str() {
        "0" => l(TelegramStep::Code, "That code is not right. Check it and try again."),
        _ => l(TelegramStep::Password, ""),
    });
    ui.on_submit_password(move |_| login(TelegramStep::Busy, ""));
    let w = with.clone();
    ui.on_select_chat(move |id| {
        w(&|ui, state, now| {
            state.open(ui, &id, now);
            state.show_accounts(ui);
            state.show_chats(ui, now);
        })
    });
    let w = with.clone();
    ui.on_search(move |_| w(&|ui, state, now| state.show_chats(ui, now)));
    let w = with.clone();
    ui.on_filter_changed(move |_| w(&|ui, state, now| state.show_chats(ui, now)));
    let w = with.clone();
    ui.on_load_older(move || w(&|ui, state, now| state.load_older(ui, now)));
    let w = with.clone();
    ui.on_react(move |id, sender, emoji| {
        w(&|ui, state, now| {
            state.change(ui, &id, &sender, now, |m| {
                m.reactions.retain(|r| !r.from_me);
                if !emoji.is_empty() {
                    let (sender, emoji) = (ME.into(), emoji.to_string());
                    m.reactions.push(Reaction { sender, sender_name: None, from_me: true, emoji });
                }
            });
        })
    });
    let w = with.clone();
    ui.on_edit_message(move |id, sender, text| {
        w(&|ui, state, now| {
            let Some(new) = view::outgoing(&text) else { return };
            let saved = state.change(ui, &id, &sender, now, |m| (m.body, m.edited) = (new.to_owned(), true));
            if !saved && let Some(row) = state.timeline.as_ref().and_then(|t| t.row(&id, &sender)) {
                ui.invoke_start_edit(row, text.clone());
            }
        })
    });
    let w = with.clone();
    ui.on_delete_message(move |id, sender| {
        w(&|ui, state, now| {
            state.change(ui, &id, &sender, now, |m| {
                *m = Message {
                    id: m.id.clone(),
                    chat: m.chat.clone(),
                    sender: m.sender.clone(),
                    sender_name: m.sender_name.clone(),
                    from_me: m.from_me,
                    timestamp: m.timestamp,
                    deleted: true,
                    ..Default::default()
                };
            });
        })
    });
    let w = with.clone();
    ui.on_quote_clicked(move |id, sender| {
        w(&|ui, state, _| {
            if let Some(row) = state.timeline.as_ref().and_then(|t| t.find_quoted(&id, &sender)) {
                ui.invoke_show_message(row as i32);
            }
        })
    });
    let send = Rc::new(move |text: &str, reply_to: Option<(&str, &str)>| {
        with(&|ui, state, now| {
            let sent = state.send(ui, text, reply_to, now);
            state.show_chats(ui, now);
            let Some(id) = sent else { return };
            for (after, delivery) in [(400, Delivery::Sent), (1_000, Delivery::Delivered), (2_200, Delivery::Read)] {
                let (id, with) = (id.clone(), with.clone());
                Timer::single_shot(Duration::from_millis(after), move || {
                    with(&|ui, state, now| {
                        state.deliver(&id, delivery);
                        state.show_chats(ui, now);
                    });
                });
            }
        })
    });
    let s = send.clone();
    ui.on_send(move |text| s(&text, None));
    ui.on_send_reply(move |text, id, sender| send(&text, Some((&id, &sender))));
    Ok(())
}
