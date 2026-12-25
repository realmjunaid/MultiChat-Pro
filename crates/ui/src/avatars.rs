//! Profile pictures of one account: asked for one at a time and only for rows on screen,
//! kept on disk, and a few of them decoded in memory. Lives on the UI thread.

use std::{
    cell::RefCell,
    collections::HashMap,
    fs::File,
    io::Cursor,
    path::PathBuf,
    rc::{Rc, Weak},
    time::{Duration, Instant, SystemTime},
};

use anyhow::Result;
use app_core::Avatar;
use slint::{Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode};

use crate::{AppWindow, ChatRow, rows::Rows};

/// Side of a decoded picture: twice the chat list's 49 px.
const SIZE: u32 = 98;
/// Decoded pictures kept in memory, about 38 kB each.
const KEEP: usize = 100;
const FRESH: Duration = Duration::from_secs(7 * 24 * 3600);
const RETRY: Duration = Duration::from_secs(10 * 60);
/// A request without an answer counts as failed after this.
const LOST: Duration = Duration::from_secs(60);
/// Rows must stay on screen this long, so scrolling past does not ask.
const PAUSE: Duration = Duration::from_millis(300);
/// More rows than any screen shows; older wishes are off screen.
const WANTED: usize = 64;
const MAX_JPEG: usize = 1 << 20;
/// Keeps the hex file name under the limit of the file system.
const MAX_JID: usize = 100;

/// Something that shows pictures. It reads the new one with `Avatars::get`, if it is on screen.
pub trait Listener {
    fn picture_changed(&self, jid: &str);
}

type Fetch = Box<dyn Fn(&str, Option<&str>)>;

#[derive(Clone)]
pub struct Avatars(Rc<Inner>);

struct Inner {
    /// Empty keeps nothing on disk.
    folder: PathBuf,
    fetch: Fetch,
    timer: Timer,
    // Never borrowed while listeners or `fetch` run.
    state: RefCell<State>,
}

#[derive(Default)]
struct State {
    cache: HashMap<String, Entry>,
    uses: u64,
    /// Newest last.
    wanted: Vec<String>,
    /// The JID whose rows are being told to read again, and whether one did.
    probe: Option<(String, bool)>,
    asked: Option<Asked>,
    failed: HashMap<String, Instant>,
    listeners: Vec<Weak<dyn Listener>>,
    header: Option<(slint::Weak<AppWindow>, String)>,
    chats: Option<Rc<Rows<ChatRow>>>,
}

struct Asked {
    jid: String,
    since: Instant,
    /// The picture changed after we asked, so the answer may be old already.
    outdated: bool,
}

#[derive(Default)]
struct Entry {
    picture: Option<Image>,
    tag: String,
    checked: Option<SystemTime>,
    used: u64,
}

impl Avatars {
    /// `fetch` gets a JID and the tag of the stored picture. It must return at once and lead to one
    /// call of `answer` on the UI thread. An empty `folder` keeps nothing on disk.
    pub fn new(folder: PathBuf, fetch: impl Fn(&str, Option<&str>) + 'static) -> Self {
        Self(Rc::new(Inner { folder, fetch: Box::new(fetch), timer: Timer::default(), state: RefCell::default() }))
    }

    /// The picture, or an empty image while there is none. Call it only for what is on screen.
    pub fn get(&self, jid: &str) -> Image {
        if jid.is_empty() || jid.len() > MAX_JID {
            return Image::default();
        }
        let mut state = self.0.state.borrow_mut();
        self.load(&mut state, jid);
        state.uses += 1;
        let uses = state.uses;
        let entry = state.cache.get_mut(jid).expect("just loaded");
        entry.used = uses;
        let picture = entry.picture.clone().unwrap_or_default();
        let fresh = entry.checked.and_then(|at| at.elapsed().ok()).is_some_and(|age| age < FRESH);
        if !fresh && state.may_ask(jid) {
            match &mut state.probe {
                Some((probe, seen)) if probe == jid => *seen = true,
                _ => {
                    state.wanted.retain(|j| j != jid);
                    if state.wanted.len() == WANTED {
                        state.wanted.remove(0);
                    }
                    state.wanted.push(jid.to_owned());
                    drop(state);
                    self.schedule();
                }
            }
        }
        picture
    }

    /// The result of a request made through `fetch`.
    pub fn answer(&self, jid: &str, result: Result<Avatar>) {
        let changed = {
            let mut state = self.0.state.borrow_mut();
            let asked = state.asked.take_if(|a| a.jid == jid);
            if jid.is_empty() || jid.len() > MAX_JID {
                return;
            }
            self.load(&mut state, jid);
            let entry = state.cache.get_mut(jid).expect("just loaded");
            let outcome = match result {
                Ok(Avatar::Unchanged) if entry.picture.is_some() => Some(false),
                Ok(Avatar::None) => {
                    let had = entry.picture.take().is_some();
                    entry.tag.clear();
                    self.save(jid, "", &[]);
                    Some(had)
                }
                Ok(Avatar::New { tag, jpeg }) => decode(&jpeg).map(|picture| {
                    self.save(jid, &tag, &jpeg);
                    entry.picture = Some(picture);
                    entry.tag = tag;
                    true
                }),
                _ => None,
            };
            if outcome.is_some() {
                entry.checked = Some(SystemTime::now());
                if asked.is_some_and(|a| a.outdated) {
                    entry.checked = None;
                }
                self.mark(jid, entry.checked);
            } else {
                state.failed.retain(|_, at| at.elapsed() < RETRY);
                state.failed.insert(jid.to_owned(), Instant::now());
            }
            outcome.unwrap_or(false)
        };
        if changed {
            self.tell(jid);
        }
        self.schedule();
    }

    /// The picture changed on the server. The old one stays until the new one is there.
    pub fn stale(&self, jid: &str) {
        if jid.is_empty() || jid.len() > MAX_JID {
            return;
        }
        {
            let mut state = self.0.state.borrow_mut();
            state.failed.remove(jid);
            if let Some(asked) = state.asked.as_mut().filter(|a| a.jid == jid) {
                asked.outdated = true;
            }
            if let Some(entry) = state.cache.get_mut(jid) {
                entry.checked = None;
            }
            self.mark(jid, None);
        }
        self.tell(jid);
    }

    /// The account is connected: what failed before may work now. Asks again for what is on screen.
    pub fn retry(&self) {
        let failed = std::mem::take(&mut self.0.state.borrow_mut().failed);
        for jid in failed.keys() {
            self.tell(jid);
        }
    }

    /// Model for `AppWindow::set_chats` that looks pictures up as rows come on screen.
    /// It is the same model every time, so a refresh redraws only the rows that changed.
    pub fn chats(&self, rows: Vec<ChatRow>) -> ModelRc<ChatRow> {
        let kept = self.0.state.borrow().chats.clone();
        if let Some(kept) = kept {
            let before: HashMap<_, _> = kept.items().iter().map(|r| (r.id.clone(), r.unread)).collect();
            for row in rows.iter().filter(|r| before.get(&r.id).is_some_and(|unread| r.unread > *unread)) {
                kept.mark_fresh(row);
            }
            kept.replace(rows);
            return kept.into();
        }
        let rows = Rc::new(Rows::new(rows));
        rows.set_avatars(self.clone());
        self.listen(&rows);
        self.0.state.borrow_mut().chats = Some(rows.clone());
        rows.into()
    }

    /// Keeps `chat-avatar`, the picture in the conversation header, showing this JID.
    pub fn show_header(&self, ui: &AppWindow, jid: &str) {
        self.0.state.borrow_mut().header = Some((slint::ComponentHandle::as_weak(ui), jid.to_owned()));
        ui.set_chat_avatar(self.get(jid));
    }

    pub(crate) fn listen<L: Listener + 'static>(&self, listener: &Rc<L>) {
        let listener: Rc<dyn Listener> = listener.clone();
        let mut state = self.0.state.borrow_mut();
        state.listeners.retain(|l| l.strong_count() > 0);
        state.listeners.push(Rc::downgrade(&listener));
    }

    /// Lets everything that shows this picture read it again.
    fn tell(&self, jid: &str) {
        let (listeners, header) = {
            let state = self.0.state.borrow();
            (state.listeners.clone(), state.header.clone())
        };
        for listener in listeners.iter().filter_map(Weak::upgrade) {
            listener.picture_changed(jid);
        }
        if let Some((ui, shown)) = header
            && shown == jid
            && let Some(ui) = ui.upgrade()
            && !ui.get_selected_chat().is_empty()
        {
            ui.set_chat_avatar(self.get(jid));
        }
    }

    fn schedule(&self) {
        let mut state = self.0.state.borrow_mut();
        if let Some(lost) = state.asked.take_if(|a| a.since.elapsed() > LOST) {
            state.failed.insert(lost.jid, Instant::now());
        }
        if state.asked.is_none() && !state.wanted.is_empty() && !self.0.timer.running() {
            let weak = Rc::downgrade(&self.0);
            self.0.timer.start(TimerMode::SingleShot, PAUSE, move || {
                if let Some(inner) = weak.upgrade() {
                    Avatars(inner).ask_next();
                }
            });
        }
    }

    /// Asks for the newest wish that is still on screen and forgets those that are not.
    pub(crate) fn ask_next(&self) {
        loop {
            let jid = {
                let mut state = self.0.state.borrow_mut();
                if state.asked.is_some() {
                    return;
                }
                let Some(jid) = state.wanted.pop() else { return };
                state.probe = Some((jid.clone(), false));
                jid
            };
            // Rows on screen call `get` during this.
            self.tell(&jid);
            let tag = {
                let mut state = self.0.state.borrow_mut();
                if !state.probe.take().is_some_and(|(_, seen)| seen) {
                    continue;
                }
                state.asked = Some(Asked { jid: jid.clone(), since: Instant::now(), outdated: false });
                state.cache.get(&jid).filter(|e| e.picture.is_some()).map(|e| e.tag.clone())
            };
            return (self.0.fetch)(&jid, tag.as_deref());
        }
    }

    /// Puts the entry in the cache, from disk if it is there, and drops the least recently used.
    fn load(&self, state: &mut State, jid: &str) {
        if state.cache.contains_key(jid) {
            return;
        }
        if state.cache.len() >= KEEP
            && let Some(oldest) = state.cache.iter().min_by_key(|(_, e)| e.used).map(|(j, _)| j.clone())
        {
            state.cache.remove(&oldest);
        }
        state.uses += 1;
        let entry = Entry { used: state.uses, ..self.read(jid).unwrap_or_default() };
        state.cache.insert(jid.to_owned(), entry);
    }

    /// Hex, so no JID can name another file or folder.
    fn path(&self, jid: &str) -> Option<PathBuf> {
        let name: String = jid.bytes().map(|b| format!("{b:02x}")).collect();
        (!self.0.folder.as_os_str().is_empty()).then(|| self.0.folder.join(name))
    }

    /// A file is one line with the tag, then the JPEG; no JPEG means there is no picture.
    /// Its modification time is when it was last checked.
    fn read(&self, jid: &str) -> Option<Entry> {
        let path = self.path(jid)?;
        let data = std::fs::read(&path).ok()?;
        let end = data.iter().position(|b| *b == b'\n')?;
        let jpeg = &data[end + 1..];
        let picture = if jpeg.is_empty() { None } else { Some(decode(jpeg)?) };
        Some(Entry {
            picture,
            tag: String::from_utf8(data[..end].to_vec()).ok()?,
            checked: path.metadata().and_then(|m| m.modified()).ok(),
            used: 0,
        })
    }

    fn save(&self, jid: &str, tag: &str, jpeg: &[u8]) {
        let Some(path) = self.path(jid) else { return };
        let tag = if tag.contains('\n') { "" } else { tag };
        let partial = path.with_extension("part");
        let saved = std::fs::create_dir_all(&self.0.folder)
            .and_then(|()| std::fs::write(&partial, [tag.as_bytes(), b"\n", jpeg].concat()))
            .and_then(|()| std::fs::rename(&partial, &path));
        if saved.is_err() {
            log::warn!("a profile picture could not be saved");
        }
    }

    fn mark(&self, jid: &str, checked: Option<SystemTime>) {
        let old = SystemTime::UNIX_EPOCH + FRESH;
        if let Some(path) = self.path(jid)
            && let Ok(file) = File::options().write(true).open(path)
        {
            let _ = file.set_modified(checked.unwrap_or(old));
        }
    }
}

impl State {
    fn may_ask(&self, jid: &str) -> bool {
        self.asked.as_ref().is_none_or(|a| a.jid != jid)
            && self.failed.get(jid).is_none_or(|at| at.elapsed() >= RETRY)
    }
}

/// Scales the picture and cuts it round, since the software renderer cannot clip to a circle.
pub(crate) fn decode(jpeg: &[u8]) -> Option<Image> {
    if jpeg.len() > MAX_JPEG {
        return None;
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(jpeg), image::ImageFormat::Jpeg);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    reader.limits(limits);
    let mut picture =
        reader.decode().ok()?.resize_to_fill(SIZE, SIZE, image::imageops::FilterType::Triangle).into_rgba8();
    let middle = SIZE as f32 / 2.;
    for (x, y, pixel) in picture.enumerate_pixels_mut() {
        let distance = (x as f32 + 0.5 - middle).hypot(y as f32 + 0.5 - middle);
        pixel.0[3] = ((middle - distance + 0.5).clamp(0., 1.) * 255.) as u8;
    }
    Some(Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&picture, SIZE, SIZE)))
}

/// A picture made by code, for the demo and tests.
pub(crate) fn sample(seed: u32) -> Vec<u8> {
    let color = |n: u32| [40 + (n * 67 % 190) as u8, 40 + (n * 113 % 190) as u8, 40 + (n * 151 % 190) as u8];
    let (back, front) = (color(seed + 1), color(seed * 7 + 5));
    let (cx, cy) = (30 + seed * 13 % 40, 30 + seed * 29 % 40);
    let picture = image::RgbImage::from_fn(96, 96, |x, y| {
        let ring = (x.abs_diff(cx).pow(2) + y.abs_diff(cy).pow(2)).isqrt() / (6 + seed % 9);
        image::Rgb(if ring.is_multiple_of(2) { back } else { front })
    });
    let mut jpeg = Vec::new();
    picture
        .write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 80))
        .expect("writing to memory");
    jpeg
}

#[cfg(test)]
mod tests {
    use super::*;

    type Asks = Rc<RefCell<Vec<(String, Option<String>)>>>;

    /// Stands for the rows on screen.
    struct Screen(Avatars, RefCell<Vec<String>>);

    impl Listener for Screen {
        fn picture_changed(&self, jid: &str) {
            if self.1.borrow().iter().any(|j| j == jid) {
                self.0.get(jid);
            }
        }
    }

    impl Screen {
        fn show(&self, jids: &[&str]) {
            self.1.replace(jids.iter().map(|j| j.to_string()).collect());
            for jid in jids {
                self.0.get(jid);
            }
        }
    }

    fn setup(folder: &std::path::Path) -> (Avatars, Rc<Screen>, Asks) {
        let asks = Asks::default();
        let log = asks.clone();
        let avatars = Avatars::new(folder.to_owned(), move |jid, tag| {
            log.borrow_mut().push((jid.into(), tag.map(Into::into)));
        });
        let screen = Rc::new(Screen(avatars.clone(), RefCell::default()));
        avatars.listen(&screen);
        (avatars, screen, asks)
    }

    fn new(tag: &str) -> Result<Avatar> {
        Ok(Avatar::New { tag: tag.into(), jpeg: sample(3) })
    }

    fn shown(avatars: &Avatars, jid: &str) -> bool {
        avatars.get(jid).size().width > 0
    }

    fn age(folder: &std::path::Path, days: u64) {
        for file in std::fs::read_dir(folder).unwrap() {
            let file = File::options().write(true).open(file.unwrap().path()).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(days * 24 * 3600)).unwrap();
        }
    }

    #[test]
    fn asks_one_at_a_time_and_only_for_rows_still_on_screen() {
        let folder = tempfile::tempdir().unwrap();
        let (avatars, screen, asks) = setup(folder.path());
        for i in 0..200 {
            screen.show(&[&format!("{i}@x")]);
        }
        screen.show(&["198@x", "199@x"]);
        avatars.ask_next();
        avatars.ask_next();
        assert_eq!(*asks.borrow(), [("199@x".into(), None)], "one request at a time");
        avatars.answer("199@x", new("t"));
        for _ in 0..5 {
            avatars.ask_next();
        }
        avatars.answer("198@x", Ok(Avatar::None));
        avatars.ask_next();
        assert_eq!(asks.borrow().len(), 2, "rows scrolled past are never asked for");
        assert!(shown(&avatars, "199@x"));
        assert!(!shown(&avatars, "198@x"));
    }

    #[test]
    fn disk_answers_for_a_week_and_then_the_tag_is_checked() {
        let folder = tempfile::tempdir().unwrap();
        let (avatars, screen, _) = setup(folder.path());
        screen.show(&["a@x", "none@x"]);
        avatars.answer("a@x", new("t1"));
        avatars.answer("none@x", Ok(Avatar::None));

        let (avatars, screen, asks) = setup(folder.path());
        screen.show(&["a@x", "none@x"]);
        avatars.ask_next();
        assert!(shown(&avatars, "a@x"));
        assert!(asks.borrow().is_empty(), "\"none\" is remembered too");

        age(folder.path(), 8);
        let (avatars, screen, asks) = setup(folder.path());
        screen.show(&["none@x", "a@x"]);
        assert!(shown(&avatars, "a@x"), "the old picture shows meanwhile");
        avatars.ask_next();
        avatars.answer("a@x", Ok(Avatar::Unchanged));
        avatars.ask_next();
        assert_eq!(*asks.borrow(), [("a@x".into(), Some("t1".into())), ("none@x".into(), None)]);

        // The unchanged one is fresh again, on disk too.
        let (avatars, screen, asks) = setup(folder.path());
        screen.show(&["a@x"]);
        avatars.ask_next();
        assert!(asks.borrow().is_empty());
    }

    #[test]
    fn errors_wait_ten_minutes() {
        let folder = tempfile::tempdir().unwrap();
        let (avatars, screen, asks) = setup(folder.path());
        screen.show(&["a@x"]);
        avatars.ask_next();
        avatars.answer("a@x", Err(anyhow::anyhow!("offline")));
        screen.show(&["a@x"]);
        avatars.ask_next();
        assert_eq!(asks.borrow().len(), 1);
        let earlier = Instant::now().checked_sub(RETRY).unwrap();
        avatars.0.state.borrow_mut().failed.insert("a@x".into(), earlier);
        screen.show(&["a@x"]);
        avatars.ask_next();
        assert_eq!(asks.borrow().len(), 2);
    }

    #[test]
    fn a_new_connection_asks_again_for_what_failed_on_screen() {
        let folder = tempfile::tempdir().unwrap();
        let (avatars, screen, asks) = setup(folder.path());
        for jid in ["gone@x", "a@x"] {
            screen.show(&[jid]);
            avatars.ask_next();
            avatars.answer(jid, Err(anyhow::anyhow!("offline")));
        }
        assert_eq!(asks.take().len(), 2);
        avatars.retry();
        for _ in 0..3 {
            avatars.ask_next();
        }
        assert_eq!(asks.take(), [("a@x".into(), None)]);
    }

    #[test]
    fn a_lost_answer_does_not_block_the_others() {
        let folder = tempfile::tempdir().unwrap();
        let (avatars, screen, asks) = setup(folder.path());
        screen.show(&["b@x", "a@x"]);
        avatars.ask_next();
        avatars.0.state.borrow_mut().asked.as_mut().unwrap().since = Instant::now().checked_sub(LOST * 2).unwrap();
        screen.show(&["b@x", "a@x"]);
        avatars.ask_next();
        let asked: Vec<_> = asks.borrow().iter().map(|a| a.0.clone()).collect();
        assert_eq!(asked, ["a@x", "b@x"]);
    }

    #[test]
    fn a_changed_picture_is_asked_for_again_even_during_a_request() {
        let folder = tempfile::tempdir().unwrap();
        let (avatars, screen, asks) = setup(folder.path());
        screen.show(&["a@x"]);
        avatars.ask_next();
        avatars.stale("a@x");
        avatars.answer("a@x", new("old"));
        assert!(shown(&avatars, "a@x"));
        avatars.ask_next();
        avatars.answer("a@x", new("new"));
        avatars.ask_next();
        assert_eq!(*asks.borrow(), [("a@x".into(), None), ("a@x".into(), Some("old".into()))]);
        // Off screen it only becomes old.
        screen.show(&[]);
        avatars.stale("a@x");
        avatars.ask_next();
        assert_eq!(asks.borrow().len(), 2);
    }

    #[test]
    fn bad_files_answers_and_jids_are_harmless() {
        let folder = tempfile::tempdir().unwrap();
        let inside = folder.path().join("avatars");
        let (avatars, screen, asks) = setup(&inside);
        let long = "9".repeat(500);
        let odd = ["../../evil", "a/b\\c:d*?", "CON", "", long.as_str(), "নাম@x"];
        screen.show(&odd);
        for jid in odd {
            avatars.answer(jid, new("t\nx"));
            avatars.stale(jid);
        }
        assert!(shown(&avatars, "../../evil"));
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1, "nothing outside the folder");
        assert_eq!(std::fs::read_dir(&inside).unwrap().count(), 4);

        for file in std::fs::read_dir(&inside).unwrap() {
            std::fs::write(file.unwrap().path(), b"tag\n\xff\xd8\xffbroken").unwrap();
        }
        let (avatars, screen, _) = setup(&inside);
        screen.show(&["CON"]);
        assert!(!shown(&avatars, "CON"));
        avatars.answer("CON", Ok(Avatar::New { tag: "t".into(), jpeg: vec![0; 50] }));
        avatars.answer("CON", Ok(Avatar::Unchanged));
        assert!(!shown(&avatars, "CON"));
        assert!(asks.borrow().is_empty());
    }

    #[test]
    fn keeps_a_hundred_decoded_and_drops_the_least_used() {
        let folder = tempfile::tempdir().unwrap();
        let (avatars, _, _) = setup(folder.path());
        for i in 0..150 {
            avatars.answer(&format!("{i}@x"), new("t"));
            avatars.get("0@x");
        }
        let state = avatars.0.state.borrow();
        assert_eq!(state.cache.len(), KEEP);
        assert!(state.cache.contains_key("0@x"));
        assert!(!state.cache.contains_key("1@x"));
    }

    #[test]
    fn pictures_are_round() {
        let pixels = decode(&sample(1)).unwrap().to_rgba8().unwrap();
        assert_eq!((pixels.width(), pixels.height()), (SIZE, SIZE));
        assert_eq!(pixels.as_slice()[0].a, 0);
        assert_eq!(pixels.as_slice()[(SIZE * SIZE / 2 + SIZE / 2) as usize].a, 255);
    }
}
