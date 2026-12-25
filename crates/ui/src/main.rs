#![windows_subsystem = "windows"]

use std::{
    fs::{File, OpenOptions},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use app_core::{AccountId, ChatId};
use app_notify::Notifier;
use app_ui::{
    AppWindow, Tray, app, demo,
    desktop::{self, Summons},
    service,
};
use slint::ComponentHandle;

const FOLDER: &str = "Multichat";
/// How Windows tells the app's notifications from others.
const APP_ID: &str = "MultiChatPro";

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.iter().any(|a| a == "--demo") {
        let ui = AppWindow::new()?;
        ui.set_animations(desktop::animations());
        demo::attach(&ui)?;
        return Ok(ui.run()?);
    }
    let root = match args.iter().position(|a| a == "--data") {
        Some(i) => PathBuf::from(args.get(i + 1).context("--data needs a folder")?),
        None => PathBuf::from(std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?).join(FOLDER),
    };
    std::fs::create_dir_all(&root)?;
    let summons = Summons::new(&root);
    // Two processes on one session would knock each other off, so a second start shows the first and ends.
    let Ok(_lock) = OpenOptions::new().write(true).create(true).truncate(false).share_mode(0).open(root.join("lock"))
    else {
        summons.inspect(Summons::call);
        return Ok(());
    };
    start_log(&root)?;
    let result = run(root, summons);
    if result.is_err() {
        log::error!("the app ended with an error");
    }
    result
}

fn run(root: PathBuf, summons: Option<Summons>) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let ui = AppWindow::new()?;
    ui.set_animations(desktop::animations());
    let window = ui.as_weak();
    let notifier = Notifier::new(APP_ID, &ui.get_app_name(), move |account, chat| {
        let (account, chat) = (AccountId(account.into()), ChatId(chat.into()));
        let _ = window.upgrade_in_event_loop(move |ui| {
            show(&ui);
            app::go_to(&account, &chat);
        });
    });
    let shared = app::attach(
        &ui,
        app::Host {
            root,
            runtime: runtime.handle().clone(),
            // Fails only while the app is closing; the event is stored already.
            post: Box::new(|job| drop(slint::invoke_from_event_loop(job))),
            in_front: desktop::in_front,
            notify: Box::new(move |account, chat, text| match text {
                Some((title, body)) => notifier.show(&account.0, &chat.0, title, body),
                None => notifier.clear(&account.0, &chat.0),
            }),
            keys: service::built_in_keys(),
            online: true,
        },
    )?;
    // Closing the window only hides it; messages keep coming in until Quit.
    let tray = Tray::new()?;
    let window = ui.as_weak();
    tray.on_open(move || {
        window.upgrade().inspect(show);
    });
    tray.on_quit(|| drop(slint::quit_event_loop()));
    if let Some(summons) = summons {
        let window = ui.as_weak();
        std::thread::Builder::new().name("summons".into()).stack_size(64 * 1024).spawn(move || {
            while summons.wait() {
                let _ = window.upgrade_in_event_loop(|ui| show(&ui));
            }
        })?;
    }
    ui.show()?;
    slint::run_event_loop_until_quit()?;
    ui.hide()?;
    runtime.block_on(shared.stop());
    Ok(())
}

fn show(ui: &AppWindow) {
    // The setting may have changed while the app was in the tray.
    ui.set_animations(desktop::animations());
    if ui.show().is_err() {
        log::error!("the window could not be shown");
    }
    ui.window().set_minimized(false);
    desktop::bring_to_front(&ui.get_app_name());
}

/// Only our own crates: library logs might name people or numbers.
fn start_log(root: &Path) -> Result<()> {
    let file = File::create(root.join("log.txt"))?;
    env_logger::Builder::new()
        .filter_level(log::LevelFilter::Off)
        .filter_module("app_ui", log::LevelFilter::Info)
        .filter_module("app_engine", log::LevelFilter::Info)
        .filter_module("app_store", log::LevelFilter::Info)
        .filter_module("app_telegram", log::LevelFilter::Info)
        .filter_module("app_notify", log::LevelFilter::Info)
        .target(env_logger::Target::Pipe(Box::new(file)))
        .init();
    // The place only: a panic's text could hold message content.
    std::panic::set_hook(Box::new(|info| {
        if let Some(at) = info.location() {
            log::error!(target: "app_ui", "panic at {}:{}", at.file(), at.line());
        }
    }));
    Ok(())
}
