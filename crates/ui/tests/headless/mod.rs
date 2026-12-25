//! Runs the real window and the real software renderer without a screen.
#![allow(dead_code)] // Shared by the UI tests and the screenshot example.

use std::{cell::{Cell, RefCell}, rc::Rc, time::{Duration, Instant}};

use app_ui::{AppWindow, demo};
use slint::{
    ComponentHandle, LogicalPosition, PhysicalSize, PlatformError, SharedString,
    platform::{
        Clipboard, Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
        update_timers_and_animations,
    },
};

struct Headless {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
    stopped: Rc<Cell<Option<Duration>>>,
    clipboard: Rc<RefCell<String>>,
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.stopped.get().unwrap_or_else(|| self.start.elapsed())
    }
    fn set_clipboard_text(&self, text: &str, _: Clipboard) {
        self.clipboard.replace(text.to_owned());
    }
}

pub struct App {
    pub ui: AppWindow,
    pub clipboard: Rc<RefCell<String>>,
    /// Set it to look at one moment of an animation.
    pub stopped: Rc<Cell<Option<Duration>>>,
    start: Instant,
}

impl App {
    pub fn demo(width: u32, height: u32) -> Self {
        Self::with(width, height, |ui| demo::attach(ui).unwrap())
    }

    pub fn with(width: u32, height: u32, attach: impl FnOnce(&AppWindow)) -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        window.set_size(PhysicalSize::new(width, height));
        let clipboard = Rc::<RefCell<String>>::default();
        let (stopped, start) = (Rc::<Cell<Option<Duration>>>::default(), Instant::now());
        slint::platform::set_platform(Box::new(Headless {
            window,
            start,
            stopped: stopped.clone(),
            clipboard: clipboard.clone(),
        }))
        .expect("one window per thread");
        let ui = AppWindow::new().unwrap();
        attach(&ui);
        // Pictures are compared, so nothing may move unless a test asks for it.
        ui.set_animations(false);
        ui.show().unwrap();
        ui.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
        let app = Self { ui, clipboard, stopped, start };
        app.settle();
        app
    }

    /// Stops the clock of the window, or moves the stopped clock on.
    pub fn advance(&self, by: Duration) {
        let now = self.stopped.get().unwrap_or_else(|| self.start.elapsed());
        self.stopped.set(Some(now + by));
        self.settle();
    }

    /// Lets timers, change handlers and layout finish.
    pub fn settle(&self) {
        for _ in 0..4 {
            std::thread::sleep(Duration::from_millis(5));
            update_timers_and_animations();
            self.ui.window().take_snapshot().unwrap();
        }
    }

    pub fn snapshot(&self) -> slint::SharedPixelBuffer<slint::Rgba8Pixel> {
        self.settle();
        self.ui.window().take_snapshot().unwrap()
    }

    pub fn key(&self, text: impl Into<SharedString>) {
        let text = text.into();
        self.ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        self.ui.window().dispatch_event(WindowEvent::KeyReleased { text });
        self.settle();
    }

    pub fn with_modifier(&self, modifier: Key, text: impl Into<SharedString>) {
        self.ui.window().dispatch_event(WindowEvent::KeyPressed { text: modifier.into() });
        self.key(text);
        self.ui.window().dispatch_event(WindowEvent::KeyReleased { text: modifier.into() });
    }

    pub fn click(&self, x: f32, y: f32, button: PointerEventButton) {
        let position = LogicalPosition::new(x, y);
        let window = self.ui.window();
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        self.settle();
    }

    pub fn wheel(&self, x: f32, y: f32, delta_y: f32) {
        let position = LogicalPosition::new(x, y);
        self.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y });
        self.settle();
    }
}
