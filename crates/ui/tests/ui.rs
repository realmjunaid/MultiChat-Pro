//! Drives the real window with keys, clicks and the wheel.

mod headless;

use std::{cell::RefCell, collections::BTreeSet, rc::Rc, time::Duration};

use app_ui::{ChatRow, MessageRow, Service, TelegramStep, Tick};
use headless::App;
use slint::{
    ComponentHandle, Model, ModelNotify, ModelRc, ModelTracker,
    platform::{Key, PointerEventButton},
};

fn open(app: &App, row: usize) {
    let id = app.ui.get_chats().row_data(row).unwrap().id;
    app.ui.invoke_select_chat(id);
    app.settle();
}

fn last(app: &App) -> MessageRow {
    let rows = app.ui.get_messages();
    rows.row_data(rows.row_count() - 1).unwrap()
}

#[test]
fn enter_sends_and_shift_enter_adds_a_line() {
    let app = App::demo(1200, 760);
    open(&app, 0);
    let before = app.ui.get_messages().row_count();

    app.key(Key::Return);
    app.key(" ");
    app.key(Key::Return);
    assert_eq!(app.ui.get_messages().row_count(), before, "blank text must not be sent");

    for c in ["ক", "্", "ষ"] {
        app.key(c);
    }
    app.with_modifier(Key::Shift, Key::Return);
    app.key("b");
    assert_eq!(app.ui.get_messages().row_count(), before);
    app.key(Key::Return);
    assert_eq!(last(&app).body, "ক্ষ\nb");
    assert_eq!(app.ui.get_draft(), "");
    assert!(app.ui.get_at_newest());
}

#[test]
fn ctrl_digit_switches_account_even_while_typing() {
    let app = App::demo(1200, 760);
    open(&app, 0);
    app.key("x");
    app.with_modifier(Key::Control, "2");
    assert_eq!(app.ui.get_selected_account(), 1);
    assert_eq!(app.ui.get_selected_chat(), "");
    app.with_modifier(Key::Control, "9");
    assert_eq!(app.ui.get_selected_account(), 1, "there is no ninth account");
    app.with_modifier(Key::Control, "1");
    open(&app, 0);
    assert_eq!(app.ui.get_draft(), "x");
    // A plain digit is text.
    app.key("2");
    assert_eq!(app.ui.get_draft(), "x2");
}

#[test]
fn drafts_stay_with_their_chat() {
    let app = App::demo(1200, 760);
    open(&app, 0);
    app.key("a");
    open(&app, 1);
    assert_eq!(app.ui.get_draft(), "");
    open(&app, 0);
    assert_eq!(app.ui.get_draft(), "a");
}

#[test]
fn offline_messages_wait() {
    let app = App::demo(1200, 760);
    app.ui.invoke_select_account(1);
    open(&app, 0);
    app.key("a");
    app.key(Key::Return);
    std::thread::sleep(std::time::Duration::from_millis(500));
    app.settle();
    assert_eq!(last(&app).tick, Tick::Pending);
}

/// The conversation without its scroll bar.
fn conversation(app: &App) -> Vec<[u8; 4]> {
    let image = app.snapshot();
    let width = image.width() as usize;
    let bytes = image.as_bytes();
    (80..660)
        .flat_map(|y| (470..1180).map(move |x| (y * width + x) * 4))
        .map(|i| [bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]])
        .collect()
}

#[test]
fn opens_at_the_newest_and_older_pages_keep_the_place() {
    let app = App::demo(1200, 760);
    open(&app, 0);
    assert!(app.ui.get_at_newest());
    assert_eq!(app.ui.get_messages().row_count(), 50);

    app.wheel(800., 400., 900.);
    assert!(!app.ui.get_at_newest());
    let rows = app.ui.get_messages().row_count();
    let before = conversation(&app);
    app.ui.invoke_load_older();
    let after = conversation(&app);
    assert_eq!(app.ui.get_messages().row_count(), rows + 50);
    assert!(before == after, "the view moved when older messages were added");
}

#[test]
fn every_message_can_be_reached_from_the_top() {
    let app = App::demo(1200, 760);
    open(&app, 0);
    for _ in 0..30 {
        app.wheel(800., 400., 1_000_000.);
    }
    let rows = app.ui.get_messages();
    assert_eq!(rows.row_count(), 500);
    let ids: BTreeSet<_> = rows.iter().map(|r| r.id).collect();
    assert_eq!(ids.len(), 500);
}

#[test]
fn right_click_copies_the_message() {
    let app = App::demo(1200, 760);
    open(&app, 2); // Two messages, both from the other side, just above the input.
    let expected = last(&app).body.to_string();
    app.click(500., 655., PointerEventButton::Right);
    app.key(Key::DownArrow);
    app.key(Key::DownArrow);
    app.key(Key::Return);
    assert_eq!(*app.clipboard.borrow(), expected);
}

/// Right-clicks the newest message, which must be our own and short, and takes an entry of its menu.
fn menu(app: &App, entry: usize) {
    app.click(1110., 675., PointerEventButton::Right);
    for _ in 0..entry {
        app.key(Key::DownArrow);
    }
    app.key(Key::Return);
}

fn send(app: &App, text: &str) {
    app.key(text);
    app.key(Key::Return);
    // Until it is sent there is nothing to edit or delete.
    std::thread::sleep(std::time::Duration::from_millis(420));
    app.settle();
}

fn count(app: &App) -> usize {
    app.ui.get_messages().row_count()
}

#[test]
fn reply_quotes_the_message_and_esc_cancels_it() {
    let app = App::demo(1200, 760);
    open(&app, 0);
    send(&app, "first");
    menu(&app, 1);
    assert!(app.ui.get_replying());
    app.key("x");
    app.key(Key::Escape);
    assert!(!app.ui.get_replying());
    assert_eq!(app.ui.get_draft(), "x", "Esc cancels the reply, not the text");
    assert_ne!(app.ui.get_selected_chat(), "");

    menu(&app, 1);
    app.key("y");
    app.key(Key::Return);
    let row = last(&app);
    assert_eq!((row.body.as_str(), row.quote.name.as_str(), row.quote.body.as_str()), ("xy", "You", "first"));
    assert!(!app.ui.get_replying());
    send(&app, "z");
    assert_eq!(last(&app).quote.name, "", "only one message answers");
}

#[test]
fn the_newest_message_stays_in_view_above_a_reply_or_an_edit() {
    let app = App::demo(1200, 760);
    open(&app, 0);
    send(&app, "first");
    assert!(app.ui.get_chats().row_data(0).unwrap().tick as i32 >= Tick::Sent as i32);
    menu(&app, 1);
    assert!(app.ui.get_replying() && app.ui.get_at_newest());
    app.key(Key::Escape);
    assert!(app.ui.get_at_newest());
    menu(&app, 3);
    assert!(app.ui.get_editing() && app.ui.get_at_newest());
}

#[test]
fn a_reply_does_not_follow_into_another_chat() {
    let app = App::demo(1200, 760);
    open(&app, 0);
    send(&app, "first");
    menu(&app, 1);
    open(&app, 1);
    assert!(!app.ui.get_replying());
    send(&app, "b");
    assert_eq!(last(&app).quote.name, "");
}

#[test]
fn edit_changes_the_message_and_keeps_the_draft() {
    let app = App::demo(1200, 760);
    open(&app, 0);
    send(&app, "first");
    app.key("draft");
    let rows = count(&app);
    menu(&app, 3);
    assert!(app.ui.get_editing());
    app.key("!");
    app.key(Key::Return);
    let row = last(&app);
    assert_eq!((row.body.as_str(), row.edited), ("first!", true));
    assert_eq!((app.ui.get_editing(), app.ui.get_draft().as_str(), count(&app)), (false, "draft", rows));

    menu(&app, 3);
    app.key("?");
    app.key(Key::Escape);
    assert!(!app.ui.get_editing());
    assert_eq!(last(&app).body, "first!");
    assert_eq!(app.ui.get_draft(), "draft");
}

#[test]
fn a_failed_edit_gives_the_text_back() {
    let app = App::demo(1200, 760);
    open(&app, 0);
    app.ui.on_edit_message({
        let ui = slint::ComponentHandle::as_weak(&app.ui);
        move |_, _, text| {
            let ui = ui.unwrap();
            let row = ui.get_messages().iter().last().unwrap();
            ui.invoke_start_edit(row, text);
            ui.invoke_show_notice("No connection".into());
        }
    });
    send(&app, "first");
    menu(&app, 3);
    app.key("!");
    app.key(Key::Return);
    assert!(app.ui.get_editing());
    assert_eq!(app.ui.get_notice(), "No connection");
    let edited = Rc::<RefCell<String>>::default();
    let log = edited.clone();
    app.ui.on_edit_message(move |_, _, text| log.replace(text.into()).clear());
    app.key("!");
    app.key(Key::Return);
    assert_eq!(*edited.borrow(), "first!!");
}

#[test]
fn delete_needs_a_confirmation() {
    let app = App::demo(1200, 760);
    open(&app, 0);
    send(&app, "first");
    menu(&app, 4);
    assert!(!last(&app).deleted);
    app.key(Key::Return); // Cancel has the focus.
    assert!(!last(&app).deleted);
    menu(&app, 4);
    app.key(Key::Escape);
    assert!(!last(&app).deleted);
    menu(&app, 4);
    app.key(Key::Tab);
    app.key(Key::Return);
    let row = last(&app);
    assert_eq!((row.deleted, row.body.as_str()), (true, "You deleted this message"));
    assert!(app.ui.get_chats().row_data(0).unwrap().deleted);
    // Nothing can be done with a deleted message.
    menu(&app, 1);
    assert!(!app.ui.get_replying());
}

#[test]
fn only_own_recent_messages_can_be_changed() {
    let app = App::demo(1200, 760);
    let calls = Rc::<RefCell<usize>>::default();
    let c = calls.clone();
    app.ui.on_edit_message(move |_, _, _| *c.borrow_mut() += 1);
    open(&app, 2); // The other side's.
    app.click(500., 655., PointerEventButton::Right);
    // Two entries, so the third step is the first entry again.
    for _ in 0..3 {
        app.key(Key::DownArrow);
    }
    app.key(Key::Return);
    assert!(app.ui.get_replying());
    assert!(!app.ui.get_editing());
    assert_eq!(*calls.borrow(), 0);
}

#[test]
fn react_and_take_it_back() {
    let app = App::demo(1200, 760);
    open(&app, 0);
    send(&app, "first");
    let bar = |app: &App| {
        app.click(1110., 675., PointerEventButton::Right);
        // The bar is above the menu, at the right edge: 306 px wide, 12 px from it.
        app.click(1200. - 12. - 306. + 6. + 42. + 20., 760. - 190. - 56. + 25., PointerEventButton::Left);
    };
    bar(&app);
    assert_eq!(last(&app).own_reaction, "❤️");
    assert!(app.ui.get_at_newest());
    app.click(1165., 400., PointerEventButton::Left);
    // The pill moved the bubble up, its text is now at another place.
    app.click(1110., 655., PointerEventButton::Right);
    app.key(Key::Escape);
    assert_ne!(app.ui.get_selected_chat(), "", "Esc only closes the menu");
    let row = last(&app);
    app.ui.invoke_react(row.id, row.sender_jid, "".into());
    app.settle();
    assert_eq!(last(&app).own_reaction, "");
}

#[test]
fn a_quote_leads_to_its_message() {
    let app = App::demo(1200, 760);
    open(&app, 0);
    app.wheel(800., 400., 1500.);
    let rows = app.ui.get_messages();
    let first = rows.row_data(rows.row_count() - 1).unwrap();
    assert!(!app.ui.get_at_newest());
    app.ui.invoke_quote_clicked(first.id, first.sender_jid);
    app.settle();
    assert!(app.ui.get_at_newest());
    app.ui.invoke_quote_clicked("unknown".into(), "a@x".into());
    app.settle();
}

#[test]
fn pictures_are_asked_for_only_on_screen() {
    let app = App::with(1200, 760, |ui| app_ui::demo::attach(ui).unwrap());
    let rows: Vec<_> = app.ui.get_chats().iter().collect();
    let asked = Rc::<RefCell<Vec<String>>>::default();
    let log = asked.clone();
    let avatars = app_ui::avatars::Avatars::new(Default::default(), move |jid, _| log.borrow_mut().push(jid.into()));
    app.ui.set_chats(avatars.chats(rows.clone()));
    app.settle();
    app.wheel(250., 400., -5000.);
    for _ in 0..14 {
        std::thread::sleep(std::time::Duration::from_millis(320));
        app.settle();
        let jid = asked.borrow().last().cloned();
        if let Some(jid) = jid {
            avatars.answer(&jid, Ok(app_core::Avatar::None));
        }
    }
    let asked = asked.borrow();
    assert!((8..=16).contains(&asked.len()), "{} asked", asked.len());
    for jid in asked.iter() {
        let place = rows.iter().position(|r| r.id == *jid).unwrap();
        // The first screen may have asked before the scrolling.
        assert!(place < 11 || (65..85).contains(&place), "row {place} was never shown for long");
    }
}

fn wait(app: &App) {
    std::thread::sleep(std::time::Duration::from_millis(320));
    app.settle();
}

/// The "+" below three WhatsApp accounts, and the one below the line and one Telegram account.
const WHATSAPP_PLUS: f32 = 242.;
const TELEGRAM_PLUS: f32 = 482.;

#[test]
fn telegram_login_by_keyboard_leaves_no_secret_behind() {
    let app = App::demo(1200, 760);
    let accounts = app.ui.get_accounts().row_count();
    let seen = Rc::<RefCell<Vec<String>>>::default();
    app.click(32., TELEGRAM_PLUS, PointerEventButton::Left);
    assert_eq!(app.ui.get_accounts().row_count(), accounts + 1);
    let row = app.ui.get_accounts().row_data(accounts).unwrap();
    assert_eq!((row.service, app.ui.get_telegram_step()), (Service::Telegram, TelegramStep::ApiKeys));

    let log = seen.clone();
    app.ui.on_submit_api_keys(move |id, hash| log.borrow_mut().extend([id.into(), hash.into()]));
    app.key(Key::Return); // Nothing typed yet.
    app.key("1");
    app.key(Key::Return); // To the second field.
    assert!(seen.borrow().is_empty());
    app.key("h");
    app.key(Key::Return);
    assert_eq!(*seen.borrow(), ["1", "h"]);
    assert_eq!(app.ui.get_telegram_step(), TelegramStep::Qr);
    app.key(Key::Return);
    assert_eq!(seen.borrow().len(), 2, "submitted once");

    // The fields are empty when the step comes back with an error.
    app.ui.set_telegram_error("Wrong keys".into());
    app.ui.set_telegram_step(TelegramStep::ApiKeys);
    app.settle();
    app.key(Key::Return);
    app.key("2");
    app.key(Key::Return);
    app.key("g");
    app.key(Key::Return);
    assert_eq!(seen.borrow()[2..], ["2", "g"]);

    app.ui.set_telegram_step(TelegramStep::Phone);
    app.settle();
    for (text, step) in [("+", TelegramStep::Code), ("0", TelegramStep::Code), ("5", TelegramStep::Password)] {
        app.key(text);
        app.key(Key::Return);
        wait(&app);
        assert_eq!(app.ui.get_telegram_step(), step);
        assert_eq!(app.ui.get_telegram_error().is_empty(), text != "0");
    }
    app.key("p");
    app.key(Key::Return);
    wait(&app);
    assert_eq!(app.ui.get_connection(), app_ui::Connection::Connected);
}

#[test]
fn what_is_typed_for_one_telegram_account_does_not_stay_for_another() {
    let app = App::demo(1200, 760);
    app.ui.invoke_add_telegram_account();
    app.ui.invoke_add_telegram_account();
    app.settle();
    app.key("1");
    app.ui.invoke_select_account(4);
    app.settle();
    let seen = Rc::<RefCell<Vec<String>>>::default();
    let log = seen.clone();
    app.ui.on_submit_api_keys(move |id, hash| log.borrow_mut().extend([id.into(), hash.into()]));
    app.key("2");
    app.key(Key::Return);
    app.key("h");
    app.key(Key::Return);
    assert_eq!(*seen.borrow(), ["2", "h"]);
}

#[test]
fn after_the_keys_telegram_shows_a_code_and_the_phone_is_a_fallback() {
    let app = App::demo(1200, 760);
    app.ui.invoke_add_telegram_account();
    app.settle();
    for key in ["1", "\n", "h", "\n"] {
        app.key(key);
    }
    assert_eq!(app.ui.get_telegram_step(), TelegramStep::Qr);
    wait(&app);
    // The link under the code.
    app.click(830., 598., PointerEventButton::Left);
    wait(&app);
    assert_eq!(app.ui.get_telegram_step(), TelegramStep::Phone);
    app.ui.set_telegram_step(TelegramStep::Qr);
    app.settle();
    // The keys are known now, and the shortcuts work without a form.
    app.ui.invoke_add_telegram_account();
    app.settle();
    assert_eq!(app.ui.get_telegram_step(), TelegramStep::Qr);
    app.with_modifier(Key::Control, "1");
    assert_eq!(app.ui.get_selected_account(), 0);
}

#[test]
fn leaving_a_login_form_gives_the_keys_back() {
    let app = App::demo(1200, 760);
    app.ui.invoke_add_telegram_account();
    app.settle();
    app.with_modifier(Key::Control, "1");
    assert_eq!(app.ui.get_selected_account(), 0);
    app.with_modifier(Key::Control, "2");
    assert_eq!(app.ui.get_selected_account(), 1);
}

#[test]
fn the_login_form_has_the_focus_when_a_chat_was_open() {
    let app = App::demo(1200, 760);
    open(&app, 0);
    app.ui.invoke_add_telegram_account();
    app.settle();
    let seen = Rc::<RefCell<Vec<String>>>::default();
    let log = seen.clone();
    app.ui.on_submit_api_keys(move |id, hash| log.borrow_mut().extend([id.into(), hash.into()]));
    for key in ["1", "\n", "h", "\n"] {
        app.key(key);
    }
    assert_eq!(*seen.borrow(), ["1", "h"]);
}

#[test]
fn each_service_has_its_own_part_of_the_rail() {
    let app = App::demo(1200, 760);
    let accounts = app.ui.get_accounts().row_count();
    app.click(32., 434., PointerEventButton::Left); // The Telegram account, first below the line.
    assert_eq!(app.ui.get_selected_account(), 3);
    for logo in [30., 384.] {
        app.click(32., logo, PointerEventButton::Left);
    }
    assert_eq!(app.ui.get_selected_account(), 3, "the logos are headings, not accounts");
    app.click(32., WHATSAPP_PLUS, PointerEventButton::Left);
    assert_eq!(app.ui.get_accounts().row_count(), accounts + 1);
    assert_eq!(app.ui.get_selected_account(), 3, "in front of the Telegram account");
    assert_eq!(app.ui.get_accounts().row_data(3).unwrap().service, Service::WhatsApp);
    assert_eq!(app.ui.get_accounts().row_data(4).unwrap().service, Service::Telegram);

    // Many accounts scroll inside their half; the "+" stays above the line.
    for _ in 0..5 {
        app.ui.invoke_add_account();
    }
    app.settle();
    app.click(32., 333., PointerEventButton::Left);
    assert_eq!(app.ui.get_accounts().row_count(), accounts + 7);
    app.click(32., 434., PointerEventButton::Left);
    assert_eq!(app.ui.get_selected_account() as usize, accounts + 6);
}

#[test]
fn the_settings_button_leads_to_light_and_dark() {
    let app = App::demo(1200, 760);
    app.ui.set_dark(false);
    let chosen = Rc::<RefCell<Vec<bool>>>::default();
    let log = chosen.clone();
    app.ui.on_dark_chosen(move |dark| log.borrow_mut().push(dark));
    app.click(32., 730., PointerEventButton::Left);
    assert!(app.ui.get_settings_open());
    // The chips stand at the right of the dialog's first row.
    let mut y = 200.;
    while !app.ui.get_dark() && y < 400. {
        app.click(740., y, PointerEventButton::Left);
        y += 12.;
    }
    assert!(app.ui.get_dark() && app.ui.get_settings_open());
    assert_eq!(*chosen.borrow(), [true]);
    app.key(Key::Escape);
    assert!(!app.ui.get_settings_open());
}

#[test]
fn a_read_only_chat_takes_no_text() {
    let app = App::demo(1200, 760);
    app.ui.invoke_select_account(3);
    open(&app, 0);
    app.key("x");
    open(&app, 1); // The channel.
    assert!(app.ui.get_chat_read_only());
    let rows = count(&app);
    app.key("y");
    app.key(Key::Return);
    assert_eq!((count(&app), app.ui.get_draft().as_str()), (rows, ""));
    let row = last(&app);
    app.ui.invoke_start_reply(row);
    assert!(!app.ui.get_replying());
    app.key(Key::Escape);
    assert_eq!(app.ui.get_selected_chat(), "", "shortcuts still work");
    open(&app, 0);
    app.key("z");
    assert_eq!(app.ui.get_draft(), "xz");
}

#[test]
fn a_reply_follows_a_renumbered_message() {
    let app = App::demo(1200, 760);
    open(&app, 0);
    send(&app, "first");
    menu(&app, 1);
    let row = last(&app);
    app.ui.invoke_message_renumbered(row.id, row.sender_jid, "77".into());
    let id = Rc::<RefCell<String>>::default();
    let log = id.clone();
    app.ui.on_send_reply(move |_, to, _| *log.borrow_mut() = to.into());
    app.key("a");
    app.key(Key::Return);
    assert_eq!(*id.borrow(), "77");
}

struct Counting {
    row: ChatRow,
    asked: Rc<RefCell<BTreeSet<usize>>>,
    notify: ModelNotify,
}

impl Model for Counting {
    type Data = ChatRow;
    fn row_count(&self) -> usize {
        10_000
    }
    fn row_data(&self, row: usize) -> Option<ChatRow> {
        self.asked.borrow_mut().insert(row);
        Some(self.row.clone())
    }
    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

#[test]
fn a_live_message_moves_in_and_an_opened_chat_does_not() {
    let app = App::demo(1200, 760);
    app.ui.set_animations(true);
    open(&app, 1);
    app.advance(Duration::ZERO);
    app.advance(Duration::from_secs(1));
    assert!(!app.ui.window().has_active_animations());

    open(&app, 0);
    let opened = conversation(&app);
    app.advance(Duration::from_secs(1));
    assert!(opened == conversation(&app), "a chat is complete at once");

    app.ui.invoke_send("Hello".into());
    app.settle();
    let first = conversation(&app);
    app.advance(Duration::from_secs(1));
    let done = conversation(&app);
    assert!(first != done, "a new message moves in");
    assert!(!app.ui.window().has_active_animations(), "nothing runs when idle");

    app.ui.set_animations(false);
    app.settle();
    app.ui.set_settings_open(true);
    app.settle();
    // Only the dialog: behind it the caret blinks.
    let dialog = || -> Vec<_> {
        let picture = app.snapshot();
        (250..500).flat_map(|y| picture.as_slice()[y * 1200 + 450..y * 1200 + 750].to_vec()).collect()
    };
    let first = dialog();
    app.advance(Duration::from_secs(1));
    assert!(first == dialog(), "off means off");
}

#[test]
fn a_changed_row_starts_no_animation() {
    let app = App::demo(1200, 760);
    app.ui.set_animations(true);
    open(&app, 0);
    app.advance(Duration::ZERO);
    app.advance(Duration::from_secs(1));
    let chats = Rc::new(slint::VecModel::from_iter(app.ui.get_chats().iter()));
    let messages = Rc::new(slint::VecModel::from_iter(app.ui.get_messages().iter()));
    app.ui.set_chats(chats.clone().into());
    app.ui.set_messages(messages.clone().into());
    app.settle();
    app.advance(Duration::from_secs(1));
    assert!(!app.ui.window().has_active_animations());
    for row in 0..chats.row_count() {
        let mut chat = chats.row_data(row).unwrap();
        chat.preview = "x".into();
        chats.set_row_data(row, chat);
    }
    for row in 0..messages.row_count() {
        let mut message = messages.row_data(row).unwrap();
        message.tick = Tick::Read;
        messages.set_row_data(row, message);
    }
    app.settle();
    assert!(!app.ui.window().has_active_animations(), "a tick or a picture must cost one frame only");
}

#[test]
fn only_visible_rows_are_built() {
    let app = App::demo(1200, 760);
    let asked = Rc::<RefCell<BTreeSet<usize>>>::default();
    let row = app.ui.get_chats().row_data(0).unwrap();
    app.ui.set_chats(ModelRc::new(Counting { row, asked: asked.clone(), notify: Default::default() }));
    app.settle();
    let count = asked.borrow().len();
    assert!((5..20).contains(&count), "{count} rows were built");
}
