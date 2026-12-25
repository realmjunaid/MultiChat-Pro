//! Joins engine, stores and window. Engine events are stored first, then shown.

use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, PoisonError, RwLock},
    time::Duration,
};

use anyhow::{Context, Result};
use app_core::{AccountId, Chat, ChatId, Event, EventSink, Kind, Message, MessageKey};
use app_engine::Engine;
use app_store::Store;
use chrono::Local;
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel, Weak};
use tokio::runtime::Handle;

use crate::{AccountRow, AppWindow, ChatFilter, Connection, alerts, avatars::Avatars, timeline::Timeline, view};

const PAGE: u32 = 50;
/// Pause between chat list reloads while many events arrive, as in the first history sync.
const REFRESH_PAUSE: Duration = Duration::from_millis(100);

type Job = Box<dyn FnOnce() + Send>;
/// Shows title and text for a chat, or with `None` takes its notification away.
type Notify = Box<dyn Fn(&AccountId, &ChatId, Option<(&str, &str)>) + Send + Sync>;

/// What differs between the real app and tests.
pub struct Host {
    pub root: PathBuf,
    pub runtime: Handle,
    /// Runs a job on the UI thread.
    pub post: Box<dyn Fn(Job) + Send + Sync>,
    /// True while the user has the window in front. Only then are messages marked as read.
    pub in_front: fn() -> bool,
    pub notify: Notify,
    /// False leaves the engine out: nothing connects.
    pub online: bool,
}

/// The part engine threads may touch.
pub struct Shared {
    host: Host,
    stores: RwLock<HashMap<AccountId, Arc<Store>>>,
    engine: OnceLock<Engine>,
}

struct Account {
    id: AccountId,
    connection: Connection,
    qr: Option<String>,
    unread: u32,
    /// The QR codes ran out; get new ones once the user looks at this account.
    qr_expired: bool,
}

struct Open {
    chat: Chat,
    timeline: Timeline,
    newest: i64,
    unread: bool,
}

struct State {
    ui: Weak<AppWindow>,
    shared: Arc<Shared>,
    accounts: Vec<Account>,
    current: usize,
    /// Chats of the current account that match the query, before the filter.
    chats: Vec<Chat>,
    open: Option<Open>,
    /// Pictures of the current account only, to keep few in memory.
    avatars: Avatars,
    /// Counts account switches, so that late pictures do not reach another account's list.
    visit: u32,
    drafts: HashMap<(AccountId, ChatId), String>,
    refreshing: bool,
    refresh_again: bool,
    _tick: Timer,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with_state(f: impl FnOnce(&mut State, &AppWindow)) {
    STATE.with_borrow_mut(|state| {
        if let Some(state) = state
            && let Some(ui) = state.ui.upgrade()
        {
            f(state, &ui);
        }
    });
}

impl EventSink for Shared {
    fn handle(&self, account: &AccountId, event: Event) -> Result<()> {
        let fresh = self.store(account).context("unknown account")?.apply(&event)?;
        let event = match event {
            // The window only needs to know which chats changed.
            Event::History(mut messages) => {
                messages.dedup_by(|a, b| a.chat == b.chat);
                Event::History(messages)
            }
            event => event,
        };
        let account = account.clone();
        self.post(move |state, ui| state.on_event(ui, &account, event, fresh));
        Ok(())
    }
}

impl Shared {
    fn store(&self, id: &AccountId) -> Option<Arc<Store>> {
        self.stores.read().unwrap_or_else(PoisonError::into_inner).get(id).cloned()
    }

    fn open_store(&self, id: &AccountId) -> Result<()> {
        let store = Store::open(&self.host.root.join("accounts").join(&id.0).join("chats.db"))?;
        self.stores.write().unwrap_or_else(PoisonError::into_inner).insert(id.clone(), Arc::new(store));
        Ok(())
    }

    fn post(&self, f: impl FnOnce(&mut State, &AppWindow) + Send + 'static) {
        (self.host.post)(Box::new(move || with_state(f)));
    }

    /// Shows a notification if the message, as stored now, deserves one.
    fn alert(&self, account: &AccountId, key: &MessageKey) -> Result<()> {
        let Some(store) = self.store(account) else { return Ok(()) };
        if let (Some(chat), Some(message)) = (store.chat(&key.chat)?, store.message(key)?)
            && let Some((title, body)) = alerts::alert(&chat, &message, Local::now().timestamp())
        {
            (self.host.notify)(account, &key.chat, Some((&title, &body)));
        }
        Ok(())
    }

    /// Closes every connection cleanly. Call after the window is gone.
    pub async fn stop(&self) {
        let Some(engine) = self.engine.get() else { return };
        let ids: Vec<_> = self.stores.read().unwrap_or_else(PoisonError::into_inner).keys().cloned().collect();
        let stops: Vec<_> = ids
            .into_iter()
            .map(|id| {
                let engine = engine.clone();
                tokio::spawn(async move { engine.stop(&id).await })
            })
            .collect();
        for stop in stops {
            let _ = stop.await;
        }
    }
}

/// Account folders are "a1", "a2" and so on, in the order they were added.
fn number(id: &AccountId) -> u32 {
    id.0[1..].parse().unwrap_or(0)
}

fn find_accounts(root: &Path) -> Result<Vec<AccountId>> {
    let folder = root.join("accounts");
    std::fs::create_dir_all(&folder)?;
    let mut ids = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name.strip_prefix('a').is_some_and(|n| n.parse::<u32>().is_ok_and(|n| n > 0)) {
            ids.push(AccountId(name));
        }
    }
    ids.sort_by_key(number);
    Ok(ids)
}

/// Pictures of one account. `visit` tells its answers from those for an earlier visit.
fn avatars(shared: &Arc<Shared>, id: &AccountId, visit: u32) -> Avatars {
    let folder = shared.host.root.join("accounts").join(&id.0).join("avatars");
    let (shared, id) = (shared.clone(), id.clone());
    // Called from a timer, possibly while `State` is borrowed, so it uses none of it.
    Avatars::new(folder, move |jid, known| {
        let (id, jid, known) = (id.clone(), jid.to_owned(), known.map(str::to_owned));
        let task = shared.clone();
        shared.host.runtime.spawn(async move {
            let result = match task.engine.get() {
                Some(engine) => engine.avatar(&id, &jid, known.as_deref()).await,
                None => Err(anyhow::anyhow!("not connected")),
            };
            task.post(move |state, _| {
                if state.visit == visit {
                    state.avatars.answer(&jid, result);
                }
            });
        });
    })
}

/// Gives quotes the name of who wrote them, where the message itself did not bring one.
fn name_quotes(store: &Store, messages: &mut [Message]) {
    for message in messages {
        let Some(quote) = message.quote.as_mut().filter(|q| !q.from_me && q.sender_name.is_none()) else { continue };
        let key = MessageKey { chat: message.chat.clone(), sender: quote.sender.clone(), id: quote.id.clone() };
        quote.sender_name = store
            .message(&key)
            .ok()
            .flatten()
            .and_then(|m| m.sender_name)
            .or_else(|| store.name(&ChatId(quote.sender.clone())).ok().flatten());
    }
}

/// A page of messages, ready to be shown.
fn page(store: &Store, chat: &ChatId, before: Option<(i64, String)>) -> Result<Vec<Message>> {
    let mut messages = store.messages(chat, before, PAGE)?;
    name_quotes(store, &mut messages);
    Ok(messages)
}

/// Opens a chat of any account, as after a click on a notification. UI thread only.
pub fn go_to(account: &AccountId, chat: &ChatId) {
    with_state(|state, ui| {
        if let Some(index) = state.accounts.iter().position(|a| a.id == *account) {
            state.select_account(ui, index);
            if state.open.as_ref().is_none_or(|open| open.chat.id != *chat) {
                state.open(ui, &chat.0);
            }
        }
    });
}

/// Opens every account under the root and answers the window's callbacks.
pub fn attach(ui: &AppWindow, host: Host) -> Result<Arc<Shared>> {
    let mut ids = find_accounts(&host.root)?;
    let first_run = ids.is_empty();
    if first_run {
        ids.push(AccountId("a1".into()));
    }
    let (online, runtime, root) = (host.online, host.runtime.clone(), host.root.clone());
    let shared = Arc::new(Shared { host, stores: RwLock::default(), engine: OnceLock::new() });
    for id in &ids {
        shared.open_store(id)?;
    }
    if online {
        let _ = shared.engine.set(Engine::new(runtime, root, shared.clone()));
    }

    let connection = if first_run { Connection::LoggedOut } else { Connection::Connecting };
    let tick = Timer::default();
    tick.start(TimerMode::Repeated, Duration::from_secs(1), || with_state(State::on_tick));
    let avatars = avatars(&shared, &ids[0], 0);
    STATE.replace(Some(State {
        ui: ui.as_weak(),
        shared: shared.clone(),
        accounts: ids.into_iter().map(|id| Account::new(id, connection)).collect(),
        current: 0,
        chats: Vec::new(),
        open: None,
        avatars,
        visit: 0,
        drafts: HashMap::new(),
        refreshing: false,
        refresh_again: false,
        _tick: tick,
    }));

    ui.set_version(env!("CARGO_PKG_VERSION").into());
    view::connect(ui);
    ui.on_select_account(|i| with_state(|s, ui| s.select_account(ui, i as usize)));
    ui.on_add_account(|| with_state(State::add_account));
    ui.on_select_chat(|id| with_state(|s, ui| s.open(ui, &id)));
    ui.on_send(|text| with_state(|s, _| s.send(&text, None)));
    ui.on_send_reply(|text, id, sender| with_state(|s, _| s.send(&text, s.stored(&id, &sender))));
    ui.on_react(|id, sender, emoji| with_state(|s, ui| s.react(ui, &id, &sender, &emoji)));
    ui.on_edit_message(|id, sender, text| with_state(|s, ui| s.edit(ui, &id, &sender, &text)));
    ui.on_delete_message(|id, sender| with_state(|s, ui| s.delete(ui, &id, &sender)));
    ui.on_quote_clicked(|id, sender| {
        with_state(|s, ui| {
            if let Some(row) = s.open.as_ref().and_then(|open| open.timeline.find_quoted(&id, &sender)) {
                ui.invoke_show_message(row as i32);
            }
        });
    });
    ui.on_search(|_| with_state(|s, ui| s.refresh(ui)));
    ui.on_filter_changed(|_| with_state(|s, ui| s.show_chats(ui)));
    ui.on_load_older(|| with_state(State::load_older));

    with_state(|state, ui| {
        for i in 0..state.accounts.len() {
            state.start(i);
        }
        state.show_accounts(ui);
        state.refresh(ui);
    });
    Ok(shared)
}

impl Account {
    fn new(id: AccountId, connection: Connection) -> Self {
        Self { id, connection, qr: None, unread: 0, qr_expired: false }
    }
}

impl State {
    fn store(&self) -> Option<Arc<Store>> {
        self.shared.store(&self.accounts[self.current].id)
    }

    /// Runs engine work in the background. Without an engine it does nothing.
    fn engine<F>(&self, work: impl FnOnce(Engine, Arc<Shared>) -> F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        if let Some(engine) = self.shared.engine.get() {
            self.shared.host.runtime.spawn(work(engine.clone(), self.shared.clone()));
        }
    }

    fn start(&mut self, index: usize) {
        self.accounts[index].qr_expired = false;
        let id = self.accounts[index].id.clone();
        self.engine(async move |engine, shared| {
            if engine.start(&id).await.is_err() {
                log::error!("account did not start");
                shared.post(move |state, ui| {
                    if let Some(account) = state.accounts.iter_mut().find(|a| a.id == id) {
                        account.connection = Connection::Offline;
                        state.show_accounts(ui);
                    }
                });
            }
        });
    }

    fn on_tick(&mut self, ui: &AppWindow) {
        if !(self.shared.host.in_front)() {
            return;
        }
        if self.accounts[self.current].qr_expired {
            self.start(self.current);
        }
        self.read_open(ui);
    }

    fn on_event(&mut self, ui: &AppWindow, id: &AccountId, event: Event, fresh: bool) {
        let Some(index) = self.accounts.iter().position(|a| a.id == *id) else { return };
        let is_current = index == self.current;
        let account = &mut self.accounts[index];
        let state = match event {
            Event::Qr(_) => "QR ready",
            Event::Connected { .. } => "connected",
            Event::Disconnected => "disconnected",
            Event::LoggedOut => "logged out",
            _ => "",
        };
        if !state.is_empty() {
            log::info!("account {}: {state}", number(id));
        }
        match &event {
            Event::Qr(code) => {
                account.connection = Connection::LoggedOut;
                account.qr = Some(code.clone());
                account.qr_expired = false;
            }
            Event::Connected { .. } => {
                account.connection = Connection::Connected;
                account.qr = None;
                account.qr_expired = false;
                let id = id.clone();
                self.engine(async move |engine, shared| {
                    let Some(store) = shared.store(&id) else { return };
                    let sent = match store.pending() {
                        Ok(pending) => engine.resend(&id, pending).await,
                        Err(e) => Err(e),
                    };
                    if sent.is_err() {
                        log::error!("waiting messages were not sent");
                    }
                    let settled = match store.lid_addresses() {
                        Ok(chats) if chats.is_empty() => Ok(()),
                        Ok(chats) => engine.settle_addresses(&id, chats).await,
                        Err(e) => Err(e),
                    };
                    if settled.is_err() {
                        log::warn!("addresses were not settled");
                    }
                });
            }
            Event::Disconnected if account.connection == Connection::LoggedOut => {
                account.qr_expired = account.qr.take().is_some();
            }
            Event::Disconnected => account.connection = Connection::Offline,
            Event::LoggedOut => {
                account.connection = Connection::LoggedOut;
                account.qr = None;
                if is_current {
                    self.open(ui, "");
                }
                self.start(index);
            }
            Event::AvatarChanged { jid } => {
                if is_current {
                    self.avatars.stale(jid);
                }
                return;
            }
            _ => {
                match &event {
                    Event::Message(m) if fresh && !(is_current && self.is_seen(&m.chat)) => {
                        let (shared, id, key) = (self.shared.clone(), id.clone(), m.key());
                        self.shared.host.runtime.spawn_blocking(move || {
                            if shared.alert(&id, &key).is_err() {
                                log::error!("a message could not be read for its notification");
                            }
                        });
                    }
                    // Read on the phone.
                    Event::ChatUnread { chat, unread: 0 } => (self.shared.host.notify)(id, chat, None),
                    Event::ChatMoved { from, to } => self.move_chat(ui, id, from, to),
                    _ => {}
                }
                if is_current {
                    self.update_open(ui, &event);
                }
                return self.refresh(ui);
            }
        }
        self.show_accounts(ui);
    }

    /// Whether the user has this chat of the current account before their eyes.
    fn is_seen(&self, chat: &ChatId) -> bool {
        self.open.as_ref().is_some_and(|open| open.chat.id == *chat) && (self.shared.host.in_front)()
    }

    /// The store joined two addresses of one person; what the window holds follows.
    fn move_chat(&mut self, ui: &AppWindow, account: &AccountId, from: &ChatId, to: &ChatId) {
        if let Some(draft) = self.drafts.remove(&(account.clone(), from.clone())) {
            self.drafts.entry((account.clone(), to.clone())).or_insert(draft);
        }
        if self.accounts[self.current].id != *account || self.open.as_ref().is_none_or(|o| o.chat.id != *from) {
            return;
        }
        let draft = ui.get_draft();
        self.open(ui, &to.0);
        if !draft.is_empty() {
            ui.set_draft(draft);
        }
        self.drafts.remove(&(account.clone(), from.clone()));
    }

    /// Brings the open conversation up to date with an event of the current account.
    fn update_open(&mut self, ui: &AppWindow, event: &Event) {
        let store = self.store();
        let (Some(open), Some(store)) = (&mut self.open, store) else { return };
        match event {
            Event::Message(m) if m.chat == open.chat.id => {
                open.unread |= !m.from_me;
                if m.timestamp < open.newest {
                    self.reload_open(ui);
                } else {
                    open.newest = m.timestamp;
                    // The stored one has reactions and edits that arrived before it.
                    let mut stored = [store.message(&m.key()).ok().flatten().unwrap_or_else(|| m.clone())];
                    name_quotes(&store, &mut stored);
                    if open.timeline.push(&stored[0], &Local::now()) {
                        ui.invoke_message_added(m.from_me);
                    }
                }
                self.read_open(ui);
            }
            Event::History(messages) if messages.iter().any(|m| m.chat == open.chat.id) => {
                if ui.get_at_newest() {
                    self.reload_open(ui);
                }
            }
            Event::Delivery { chat, ids, delivery } if *chat == open.chat.id => {
                open.timeline.set_delivery(ids, *delivery);
            }
            Event::Reaction { target, .. } | Event::Edited { target, .. } | Event::Deleted { target }
                if target.chat == open.chat.id =>
            {
                if let Ok(Some(message)) = store.message(target) {
                    let mut stored = [message];
                    name_quotes(&store, &mut stored);
                    if open.timeline.update(&stored[0], &Local::now()) {
                        ui.invoke_message_added(false);
                    }
                }
            }
            _ => {}
        }
    }

    fn reload_open(&mut self, ui: &AppWindow) {
        let store = self.store();
        let (Some(open), Some(store)) = (&mut self.open, store) else { return };
        match page(&store, &open.chat.id, None) {
            Ok(messages) => {
                open.newest = messages.last().map_or(0, |m| m.timestamp);
                open.timeline =
                    Timeline::new(&messages, open.chat.is_group, &Local::now()).with_avatars(&self.avatars);
                ui.set_messages(open.timeline.model());
                ui.invoke_message_added(true);
            }
            Err(_) => log::error!("messages could not be read"),
        }
    }

    /// Sends read receipts, but only for what the user can see now.
    fn read_open(&mut self, ui: &AppWindow) {
        let Some(open) = &mut self.open else { return };
        if !open.unread || !ui.get_at_newest() || !(self.shared.host.in_front)() {
            return;
        }
        open.unread = false;
        let chat = open.chat.id.clone();
        let (id, shared) = (self.accounts[self.current].id.clone(), self.shared.clone());
        (shared.host.notify)(&id, &chat, None);
        self.shared.host.runtime.spawn(async move {
            let Some(store) = shared.store(&id) else { return };
            let read = {
                let chat = chat.clone();
                // Waits for a running history import, so never on the UI thread.
                tokio::task::spawn_blocking(move || {
                    let unread = store.unread_messages(&chat)?;
                    store.mark_read(&chat)?;
                    anyhow::Ok(unread)
                })
                .await
            };
            shared.post(|state, ui| state.refresh(ui));
            match read {
                Ok(Ok(unread)) if !unread.is_empty() => {
                    if let Some(engine) = shared.engine.get()
                        && engine.mark_read(&id, &chat, unread).await.is_err()
                    {
                        log::warn!("read receipts were not sent");
                    }
                }
                Ok(Ok(_)) => {}
                _ => log::error!("chat could not be marked as read"),
            }
        });
    }

    fn show_accounts(&self, ui: &AppWindow) {
        let rows: Vec<_> = self
            .accounts
            .iter()
            .map(|a| AccountRow {
                id: a.id.0.as_str().into(),
                name: number(&a.id).to_string().into(),
                unread: a.unread as i32,
                connection: a.connection,
                service: crate::Service::WhatsApp,
            })
            .collect();
        ui.set_accounts(ModelRc::new(VecModel::from(rows)));
        ui.set_selected_account(self.current as i32);
        let account = &self.accounts[self.current];
        ui.set_connection(account.connection);
        let qr = account.qr.as_deref().and_then(|code| view::qr_image(code).ok());
        ui.set_qr(qr.unwrap_or_default());
    }

    fn show_chats(&self, ui: &AppWindow) {
        let (now, filter) = (Local::now(), ui.get_filter());
        let rows: Vec<_> =
            self.chats.iter().filter(|c| view::matches_filter(c, filter)).map(|c| view::chat_row(c, &now)).collect();
        ui.set_chats(self.avatars.chats(rows));
    }

    /// Reloads the chat list and unread counts off the UI thread, one load at a time.
    fn refresh(&mut self, ui: &AppWindow) {
        if std::mem::replace(&mut self.refreshing, true) {
            self.refresh_again = true;
            return;
        }
        self.refresh_again = false;
        let (id, query) = (self.accounts[self.current].id.clone(), ui.get_query().to_string());
        let shared = self.shared.clone();
        self.shared.host.runtime.spawn_blocking(move || {
            let chats = match shared.store(&id) {
                Some(store) if query.trim().is_empty() => store.chats(),
                Some(store) => store.search_chats(&query),
                None => Ok(Vec::new()),
            };
            let stores = shared.stores.read().unwrap_or_else(PoisonError::into_inner).clone();
            let unread: HashMap<_, _> =
                stores.into_iter().filter_map(|(id, store)| Some((id, store.total_unread().ok()?))).collect();
            shared.post(move |state, ui| state.refreshed(ui, &id, &query, chats, &unread));
        });
    }

    fn refreshed(
        &mut self,
        ui: &AppWindow,
        id: &AccountId,
        query: &str,
        chats: Result<Vec<Chat>>,
        unread: &HashMap<AccountId, u32>,
    ) {
        self.refreshing = false;
        for account in &mut self.accounts {
            account.unread = unread.get(&account.id).copied().unwrap_or(account.unread);
        }
        self.show_accounts(ui);
        if self.accounts[self.current].id != *id || ui.get_query() != query {
            return self.refresh(ui);
        }
        match chats {
            Ok(chats) => self.chats = chats,
            Err(_) => log::error!("chats could not be read"),
        }
        self.show_chats(ui);
        if let Some(open) = &mut self.open
            && let Some(chat) = self.chats.iter().find(|c| c.id == open.chat.id)
        {
            open.chat = chat.clone();
            ui.set_chat_name(view::chat_row(chat, &Local::now()).name);
        }
        if self.refresh_again {
            // Stays "refreshing" during the pause, so events in between add no further loads.
            self.refreshing = true;
            Timer::single_shot(REFRESH_PAUSE, || {
                with_state(|state, ui| {
                    state.refreshing = false;
                    state.refresh(ui);
                });
            });
        }
    }

    fn select_account(&mut self, ui: &AppWindow, index: usize) {
        if index >= self.accounts.len() {
            return;
        }
        if index != self.current {
            self.open(ui, "");
            self.current = index;
            self.visit += 1;
            self.avatars = avatars(&self.shared, &self.accounts[index].id, self.visit);
            // Another account's chats must not be clickable while this one's load.
            self.chats.clear();
            ui.set_query("".into());
            ui.set_filter(ChatFilter::All);
            self.show_accounts(ui);
            self.show_chats(ui);
            self.refresh(ui);
        }
        // The user's way to reconnect. Does nothing on a running account.
        if self.accounts[index].connection == Connection::Offline || self.accounts[index].qr_expired {
            self.start(index);
        }
    }

    fn add_account(&mut self, ui: &AppWindow) {
        // One unused account at a time is enough.
        let unused = self.accounts.iter().position(|a| {
            a.connection == Connection::LoggedOut
                && self.shared.store(&a.id).is_some_and(|s| s.chats().is_ok_and(|c| c.is_empty()))
        });
        let index = match unused {
            Some(index) => index,
            None => {
                let next = self.accounts.iter().map(|a| number(&a.id)).max().unwrap_or(0) + 1;
                let id = AccountId(format!("a{next}"));
                if self.shared.open_store(&id).is_err() {
                    log::error!("account could not be created");
                    return;
                }
                self.accounts.push(Account::new(id, Connection::LoggedOut));
                self.start(self.accounts.len() - 1);
                self.accounts.len() - 1
            }
        };
        self.select_account(ui, index);
    }

    /// Opens a chat, or closes the open one when `id` is empty.
    fn open(&mut self, ui: &AppWindow, id: &str) {
        let account = self.accounts[self.current].id.clone();
        if let Some(old) = self.open.take() {
            self.drafts.insert((account.clone(), old.chat.id), ui.get_draft().into());
        }
        let key = (account, ChatId(id.to_owned()));
        ui.set_draft(self.drafts.remove(&key).unwrap_or_default().into());
        ui.set_emoji_open(false);

        // From the store, not from the list: a search may hide the chat of a clicked notification.
        let store = self.store().filter(|_| !id.is_empty());
        let chat = store.as_ref().and_then(|store| store.chat(&key.1).ok().flatten());
        let messages = match (&chat, &store) {
            (Some(chat), Some(store)) => page(store, &chat.id, None),
            _ => Ok(Vec::new()),
        };
        let (Some(chat), Ok(messages)) = (chat, messages) else {
            ui.set_messages(Default::default());
            ui.set_selected_chat("".into());
            return;
        };
        let now = Local::now();
        let row = view::chat_row(&chat, &now);
        let timeline = Timeline::new(&messages, chat.is_group, &now).with_avatars(&self.avatars);
        ui.set_chat_name(row.name);
        ui.set_chat_subtitle("".into());
        ui.set_chat_is_group(chat.is_group);
        ui.set_chat_tint(row.tint);
        ui.set_messages(timeline.model());
        ui.set_selected_chat(id.into());
        self.avatars.show_header(ui, id);
        let newest = messages.last().map_or(0, |m| m.timestamp);
        self.open = Some(Open { unread: chat.unread > 0, chat, timeline, newest });
        ui.invoke_chat_opened();
        self.read_open(ui);
    }

    fn load_older(&mut self, ui: &AppWindow) {
        let store = self.store();
        let (Some(open), Some(store)) = (&mut self.open, store) else { return };
        let Some(oldest) = open.timeline.oldest() else { return };
        match page(&store, &open.chat.id, Some(oldest)) {
            Ok(older) => {
                let added = open.timeline.prepend(&older, &Local::now());
                ui.invoke_older_added(added);
            }
            Err(_) => log::error!("older messages could not be read"),
        }
    }

    /// A message of the open chat as the store has it.
    fn stored(&self, id: &str, sender: &str) -> Option<Message> {
        let chat = self.open.as_ref()?.chat.id.clone();
        let found = self.store()?.message(&MessageKey { chat, sender: sender.to_owned(), id: id.to_owned() });
        found.inspect_err(|_| log::error!("a message could not be read")).ok().flatten()
    }

    /// The message appears when the engine reports it as stored.
    fn send(&self, text: &str, reply_to: Option<Message>) {
        let (Some(open), Some(text)) = (&self.open, view::outgoing(text)) else { return };
        let (account, chat, text) = (self.accounts[self.current].id.clone(), open.chat.id.clone(), text.to_owned());
        self.engine(async move |engine, shared| {
            if engine.send_text(&account, &chat, &text, reply_to.as_ref()).await.is_err() {
                log::error!("message was not accepted for sending");
                shared.post(move |state, ui| state.give_back(ui, account, chat, text, reply_to));
            }
        });
    }

    fn is_open(&self, account: &AccountId, chat: &ChatId) -> bool {
        self.accounts[self.current].id == *account && self.open.as_ref().is_some_and(|o| o.chat.id == *chat)
    }

    /// Returns unsent text to the input of its chat, unless something new was typed there.
    fn give_back(
        &mut self,
        ui: &AppWindow,
        account: AccountId,
        chat: ChatId,
        text: String,
        reply_to: Option<Message>,
    ) {
        ui.invoke_show_notice("Message not sent. Try again.".into());
        if !self.is_open(&account, &chat) {
            let draft = self.drafts.entry((account, chat)).or_default();
            if draft.is_empty() {
                *draft = text;
            }
        } else if ui.get_draft().is_empty() {
            ui.set_draft(text.into());
            if let Some(row) = reply_to.and_then(|m| self.open.as_ref()?.timeline.row(&m.id, &m.sender)) {
                ui.invoke_start_reply(row);
            }
        }
    }

    fn react(&self, ui: &AppWindow, id: &str, sender: &str, emoji: &str) {
        let Some(message) = self.stored(id, sender) else { return };
        let emoji = Some(emoji.to_owned()).filter(|e| !e.is_empty());
        self.change(ui, "Reaction not sent. Check your connection.", |_, _| {}, async move |engine, account| {
            engine.react(&account, &message, emoji.as_deref()).await
        });
    }

    fn edit(&self, ui: &AppWindow, id: &str, sender: &str, text: &str) {
        let (Some(message), Some(text)) = (self.stored(id, sender), view::outgoing(text)) else { return };
        if message.kind != Kind::Text {
            return ui.invoke_show_notice("Only text messages can be edited.".into());
        }
        if message.body == text {
            return;
        }
        let (key, new) = (message.key(), text.to_owned());
        let back = new.clone();
        let reopen = move |state: &mut State, ui: &AppWindow| {
            // Not over something the user began meanwhile.
            if let Some(open) = state.open.as_ref().filter(|o| o.chat.id == key.chat)
                && ui.get_draft().is_empty()
                && let Some(row) = open.timeline.row(&key.id, &key.sender)
            {
                ui.invoke_start_edit(row, back.into());
            }
        };
        self.change(ui, "Message not edited. Check your connection.", reopen, async move |engine, account| {
            engine.edit(&account, &message, &new).await
        });
    }

    fn delete(&self, ui: &AppWindow, id: &str, sender: &str) {
        let Some(message) = self.stored(id, sender) else { return };
        self.change(ui, "Message not deleted. Check your connection.", |_, _| {}, async move |engine, account| {
            engine.delete(&account, &message).await
        });
    }

    /// Runs a change of a message, which may take 20 seconds. The window follows the engine's event;
    /// after a failure it shows `notice`, and `undo` runs if the account is still the current one.
    fn change<F>(
        &self,
        ui: &AppWindow,
        notice: &'static str,
        undo: impl FnOnce(&mut State, &AppWindow) + Send + 'static,
        work: impl FnOnce(Engine, AccountId) -> F,
    ) where
        F: Future<Output = Result<()>> + Send + 'static,
    {
        let id = self.accounts[self.current].id.clone();
        let Some(engine) = self.shared.engine.get() else { return ui.invoke_show_notice(notice.into()) };
        let (work, shared) = (work(engine.clone(), id.clone()), self.shared.clone());
        self.shared.host.runtime.spawn(async move {
            if work.await.is_err() {
                log::warn!("a change of a message was not accepted");
                shared.post(move |state, ui| {
                    ui.invoke_show_notice(notice.into());
                    if state.accounts[state.current].id == id {
                        undo(state, ui);
                    }
                });
            }
        });
    }
}
