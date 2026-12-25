//! Shows the demo in a real window and uses it by itself, so its memory can be measured
//! from outside. Prints each phase when it is done; see NOTES.md.

use std::{cell::Cell, time::Duration};

use app_ui::{AppWindow, demo};
use slint::{ComponentHandle, LogicalPosition, Model, Timer, TimerMode, platform::WindowEvent};

fn main() -> anyhow::Result<()> {
    let ui = AppWindow::new()?;
    demo::attach(&ui)?;
    let (weak, tick) = (ui.as_weak(), Cell::new(0));
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(50), move || {
        let ui = weak.unwrap();
        let open = |i: usize| {
            if let Some(chat) = ui.get_chats().row_data(i) {
                ui.invoke_select_chat(chat.id);
            }
        };
        let t = tick.replace(tick.get() + 1);
        match t {
            60 => println!("started"),
            65 => open(0),
            120 => println!("chat open"),
            // Up through all 500 messages.
            121..=420 => ui.window().dispatch_event(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(800., 400.),
                delta_x: 0.,
                delta_y: 240.,
            }),
            440 => println!("scrolled, {} messages loaded", ui.get_messages().row_count()),
            // Through 100 chats, then dark mode and back.
            441..=540 => open(t - 441),
            541 | 561 => ui.set_dark(!ui.get_dark()),
            600 => println!("100 chats opened"),
            800 => println!("idle"),
            // Through all 200 chats, a screen every 3 seconds, so that pictures come.
            801..=2300 if t % 60 == 0 => ui.window().dispatch_event(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(250., 400.),
                delta_x: 0.,
                delta_y: -620.,
            }),
            2301 => println!("200 chats with pictures scrolled"),
            2500 => println!("idle again"),
            2530 => slint::quit_event_loop().unwrap(),
            _ => {}
        }
    });
    ui.run()?;
    Ok(())
}
