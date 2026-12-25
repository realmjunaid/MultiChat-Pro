//! Renders the demo without a screen and writes PNGs to the given folder.

#[path = "../tests/headless/mod.rs"]
mod headless;

use std::{fs::File, path::Path};

use app_ui::{ChatFilter, TelegramStep};
use headless::App;
use slint::{ComponentHandle, Model, platform::{Key, PointerEventButton}};

fn save(app: &App, folder: &Path, name: &str) -> anyhow::Result<()> {
    let pixels = app.snapshot();
    let file = File::create(folder.join(name).with_extension("png"))?;
    let mut png = png::Encoder::new(file, pixels.width(), pixels.height());
    png.set_color(png::ColorType::Rgba);
    png.set_depth(png::BitDepth::Eight);
    png.write_header()?.write_image_data(pixels.as_bytes())?;
    Ok(())
}

fn main() -> anyhow::Result<()> {
    let folder = std::env::args().nth(1).expect("usage: screenshots <folder>");
    let folder = Path::new(&folder);
    std::fs::create_dir_all(folder)?;
    let app = App::demo(1200, 760);
    let ui = &app.ui;
    let chat = |i: usize| ui.get_chats().row_data(i).unwrap().id;

    save(&app, folder, "empty-light")?;
    for (dark, theme) in [(false, "light"), (true, "dark")] {
        ui.set_dark(dark);
        ui.invoke_select_account(0);
        ui.invoke_select_chat(chat(0));
        app.wheel(800., 400., 330.);
        save(&app, folder, &format!("chat-{theme}"))?;
        ui.invoke_select_chat(chat(4));
        // One picture comes about every third of a second.
        for _ in 0..16 {
            std::thread::sleep(std::time::Duration::from_millis(340));
            app.settle();
        }
        save(&app, folder, &format!("group-{theme}"))?;
        ui.invoke_select_chat(chat(0));
        ui.set_draft("Reply me".into());
        app.key(Key::Return);
        std::thread::sleep(std::time::Duration::from_millis(450));
        app.click(1110., 675., PointerEventButton::Right);
        save(&app, folder, &format!("menu-{theme}"))?;
        app.key(Key::DownArrow);
        app.key(Key::Return);
        ui.set_draft("An answer".into());
        save(&app, folder, &format!("reply-{theme}"))?;
        app.key(Key::Escape);
        ui.set_draft("".into());
        app.click(1110., 675., PointerEventButton::Right);
        for _ in 0..3 {
            app.key(Key::DownArrow);
        }
        app.key(Key::Return);
        ui.invoke_show_notice("No connection. Try again when you are online.".into());
        save(&app, folder, &format!("edit-notice-{theme}"))?;
        app.key(Key::Escape);
        app.click(1110., 675., PointerEventButton::Right);
        app.key(Key::UpArrow);
        app.key(Key::Return);
        save(&app, folder, &format!("delete-{theme}"))?;
        app.key(Key::Escape);
        let row = ui.get_messages().row_count() as i32 - 9;
        ui.invoke_show_message(row);
        std::thread::sleep(std::time::Duration::from_millis(350));
        save(&app, folder, &format!("highlight-{theme}"))?;
        ui.invoke_select_account(2);
        save(&app, folder, &format!("qr-{theme}"))?;
    }
    ui.set_dark(false);
    ui.invoke_select_account(0);
    ui.invoke_select_chat(chat(0));
    save(&app, folder, "long-message")?;
    ui.invoke_select_chat(chat(5));
    ui.set_draft("প্রথম লাইন: জ্যোৎস্না রাতে\nsecond line 🎉 with enough text to wrap ".repeat(3).into());
    save(&app, folder, "long-name")?;
    ui.set_draft("".into());
    ui.invoke_select_chat(chat(7));
    ui.set_emoji_open(true);
    save(&app, folder, "empty-name-emoji-panel")?;
    ui.set_emoji_open(false);
    ui.invoke_select_chat(chat(2));
    app.click(600., 630., PointerEventButton::Right);
    save(&app, folder, "short-chat-menu")?;
    app.click(1000., 200., PointerEventButton::Left);
    ui.set_filter(ChatFilter::Unread);
    ui.invoke_filter_changed(ChatFilter::Unread);
    ui.set_about_open(true);
    save(&app, folder, "about")?;
    ui.set_about_open(false);
    ui.invoke_select_account(1);
    save(&app, folder, "offline")?;
    ui.invoke_select_account(0);
    ui.window().set_size(slint::PhysicalSize::new(760, 480));
    for (dark, theme) in [(false, "light"), (true, "dark")] {
        ui.set_dark(dark);
        save(&app, folder, &format!("smallest-{theme}"))?;
        ui.window().set_size(slint::PhysicalSize::new(1200, 760));
        ui.invoke_select_account(3);
        ui.invoke_select_chat(chat(1));
        // "+" moves down with every account.
        let plus = 30. + 56. * ui.get_accounts().row_count() as f32;
        app.click(32., plus, PointerEventButton::Left);
        save(&app, folder, &format!("telegram-channel-{theme}"))?;
        app.key(Key::Escape);
        ui.invoke_select_chat("".into());
        ui.invoke_add_telegram_account();
        for (step, name) in [
            (TelegramStep::Qr, "qr"),
            (TelegramStep::ApiKeys, "keys"),
            (TelegramStep::Phone, "phone"),
            (TelegramStep::Code, "code"),
            (TelegramStep::Password, "password"),
            (TelegramStep::Busy, "busy"),
        ] {
            ui.set_telegram_step(step);
            let error = if step == TelegramStep::Code { "That code is not right. Check it and try again." } else { "" };
            ui.set_telegram_error(error.into());
            app.settle();
            app.key("12345");
            save(&app, folder, &format!("telegram-{name}-{theme}"))?;
        }
        ui.window().set_size(slint::PhysicalSize::new(760, 480));
        ui.set_telegram_step(TelegramStep::ApiKeys);
        save(&app, folder, &format!("telegram-smallest-{theme}"))?;
        ui.set_telegram_step(TelegramStep::Qr);
        save(&app, folder, &format!("telegram-qr-smallest-{theme}"))?;
        ui.invoke_select_account(2);
        save(&app, folder, &format!("qr-smallest-{theme}"))?;
        ui.invoke_select_account(0);
    }
    // No code: waiting for one, and after they ran out.
    ui.window().set_size(slint::PhysicalSize::new(1200, 760));
    ui.invoke_select_account(4);
    ui.set_qr(Default::default());
    ui.set_telegram_step(TelegramStep::Qr);
    save(&app, folder, "telegram-qr-waiting")?;
    ui.set_telegram_error("The code ran out.".into());
    save(&app, folder, "telegram-qr-expired")?;
    Ok(())
}
