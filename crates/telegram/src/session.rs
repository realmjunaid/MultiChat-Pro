//! The account's `session.db`: keys, update state, and what the server told about people and chats.
//! Whoever has this file has the account, so nothing of it may reach a log or an error text.

use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use grammers_session::types::{
    ChannelKind, ChannelState, DcOption, PeerAuth, PeerId, PeerInfo, PeerKind, UpdateState, UpdatesState,
};
use grammers_session::{BoxFuture, Session, SessionData};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::map::{Peer, Person, Scope};

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS meta (name TEXT PRIMARY KEY, value INTEGER NOT NULL) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS dc (id INTEGER PRIMARY KEY, ipv4 TEXT NOT NULL, ipv6 TEXT NOT NULL, key BLOB);
    CREATE TABLE IF NOT EXISTS channel (id INTEGER PRIMARY KEY, pts INTEGER NOT NULL);
    -- `id`: users positive, basic groups negative, channels below -1000000000000.
    CREATE TABLE IF NOT EXISTS peer (
        id INTEGER PRIMARY KEY, hash INTEGER, broadcast INTEGER NOT NULL, name TEXT, photo INTEGER, photo_dc INTEGER,
        listed INTEGER NOT NULL DEFAULT 0, muted INTEGER, read_to INTEGER NOT NULL DEFAULT 0);
    -- Own messages that the other side has not read yet.
    CREATE TABLE IF NOT EXISTS outgoing (peer INTEGER, id INTEGER, PRIMARY KEY (peer, id)) WITHOUT ROWID;
    -- The server sends whole lists; this tells what changed. NULL: taken back.
    CREATE TABLE IF NOT EXISTS reaction (
        peer INTEGER, message INTEGER, sender TEXT, emoji TEXT, timestamp INTEGER NOT NULL,
        PRIMARY KEY (peer, message, sender)) WITHOUT ROWID;
";
/// Reactions older than this are forgotten; only taking one back is missed then.
const REACTION_AGE: &str = "DELETE FROM reaction WHERE timestamp < (unixepoch() - 30 * 86400) * 1000";

#[derive(Debug)]
pub(crate) enum StorageError {
    Database(Option<rusqlite::ErrorCode>),
    Damaged,
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // SQLite's own text may quote values.
            Self::Database(code) => write!(f, "session database failed: {code:?}"),
            Self::Damaged => f.write_str("session database is damaged"),
        }
    }
}

impl std::error::Error for StorageError {}

impl From<rusqlite::Error> for StorageError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error.sqlite_error_code())
    }
}

type Result<T> = std::result::Result<T, StorageError>;

/// What is known about a person, group or channel.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Known {
    pub hash: Option<i64>,
    pub broadcast: bool,
    pub name: Option<String>,
    /// Picture id and the datacenter that has it.
    pub photo: Option<(i64, i32)>,
    /// Its name was reported as a chat.
    pub listed: bool,
    /// None: follows the setting for all chats of its kind. 0: never muted.
    pub muted: Option<i64>,
    /// Own messages up to this id were read.
    pub read_to: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StoredReaction {
    pub sender: String,
    pub emoji: Option<String>,
    pub timestamp: i64,
}

struct Cache {
    home: i32,
    dcs: HashMap<i32, DcOption>,
    own: Option<i64>,
}

pub(crate) struct Storage {
    db: Mutex<Connection>,
    /// The library asks for these on every request.
    cache: Mutex<Cache>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn meta(db: &Connection, name: &str) -> Result<Option<i64>> {
    let sql = "SELECT value FROM meta WHERE name = ?1";
    Ok(db.prepare_cached(sql)?.query_row([name], |row| row.get(0)).optional()?)
}

fn set_meta(db: &Connection, name: &str, value: i64) -> Result<()> {
    db.prepare_cached("INSERT OR REPLACE INTO meta VALUES (?1, ?2)")?.execute(params![name, value])?;
    Ok(())
}

fn scope_name(scope: Scope) -> &'static str {
    match scope {
        Scope::Users => "mute_users",
        Scope::Groups => "mute_groups",
        Scope::Channels => "mute_channels",
    }
}

fn read_dc(row: &Row) -> rusqlite::Result<(i32, String, String, Option<Vec<u8>>)> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
}

impl Storage {
    pub fn open(path: &Path) -> Result<Storage> {
        let db = Connection::open(path)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        // A lost update state is caught up again; the keys are saved with FULL, see `set_dc_option`.
        db.pragma_update(None, "synchronous", "NORMAL")?;
        db.pragma_update(None, "secure_delete", true)?;
        db.pragma_update(None, "cache_size", -256)?; // KiB
        db.pragma_update(None, "journal_size_limit", 1024 * 1024)?;
        db.execute_batch(SCHEMA)?;
        db.execute(REACTION_AGE, [])?;
        let cache = read_cache(&db)?;
        Ok(Storage { db: Mutex::new(db), cache: Mutex::new(cache) })
    }

    /// The signed-in user; None before the login.
    pub fn own(&self) -> Option<i64> {
        lock(&self.cache).own
    }

    pub fn sign_in(&self, own: i64) -> Result<()> {
        self.durable(|db| set_meta(db, "own", own))?;
        lock(&self.cache).own = Some(own);
        Ok(())
    }

    /// Forgets the login and everything that belongs to it.
    pub fn reset(&self) -> Result<()> {
        let mut db = lock(&self.db);
        let tx = db.transaction()?;
        tx.execute_batch(
            "DELETE FROM meta; DELETE FROM dc; DELETE FROM channel; DELETE FROM peer; DELETE FROM outgoing;
             DELETE FROM reaction;",
        )?;
        tx.commit()?;
        // The keys must not stay behind in the log file either.
        db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        *lock(&self.cache) = read_cache(&db)?;
        Ok(())
    }

    /// Survives a power cut: without the key the user would have to log in again.
    fn durable(&self, write: impl FnOnce(&Connection) -> Result<()>) -> Result<()> {
        let db = lock(&self.db);
        db.pragma_update(None, "synchronous", "FULL")?;
        let written = write(&db);
        db.pragma_update(None, "synchronous", "NORMAL")?;
        written
    }

    pub fn state(&self) -> Result<UpdatesState> {
        let db = lock(&self.db);
        let number = |name| Ok::<i32, StorageError>(meta(&db, name)?.unwrap_or_default() as i32);
        let channels = db
            .prepare_cached("SELECT id, pts FROM channel")?
            .query_map([], |row| Ok(ChannelState { id: row.get(0)?, pts: row.get(1)? }))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(UpdatesState { pts: number("pts")?, qts: number("qts")?, date: number("date")?, seq: number("seq")?, channels })
    }

    /// Saves the state of the account and of the given channels; the other channels stay.
    pub fn save_state(&self, state: &UpdatesState) -> Result<()> {
        let mut db = lock(&self.db);
        let tx = db.transaction()?;
        for (name, value) in [("pts", state.pts), ("qts", state.qts), ("date", state.date), ("seq", state.seq)] {
            set_meta(&tx, name, value.into())?;
        }
        for channel in &state.channels {
            tx.prepare_cached("INSERT OR REPLACE INTO channel VALUES (?1, ?2)")?.execute([channel.id, channel.pts.into()])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The next start takes the server's current state and fetches the chat list again.
    pub fn forget_state(&self) -> Result<()> {
        let sql = "DELETE FROM channel; DELETE FROM meta WHERE name IN ('pts', 'qts', 'date', 'seq', 'listed');";
        Ok(lock(&self.db).execute_batch(sql)?)
    }

    pub fn forget_channel(&self, id: i64) -> Result<()> {
        lock(&self.db).prepare_cached("DELETE FROM channel WHERE id = ?1")?.execute([id])?;
        Ok(())
    }

    /// Whether the chat list was fetched to its end.
    pub fn is_listed(&self) -> Result<bool> {
        Ok(meta(&lock(&self.db), "listed")? == Some(1))
    }

    pub fn set_listed(&self, listed: bool) -> Result<()> {
        set_meta(&lock(&self.db), "listed", listed.into())
    }

    pub fn known(&self, peer: Peer) -> Result<Option<Known>> {
        let sql = "SELECT hash, broadcast, name, photo, photo_dc, listed, muted, read_to FROM peer WHERE id = ?1";
        let known = lock(&self.db).prepare_cached(sql)?.query_row([peer.key()], |row| {
            let photo: Option<i64> = row.get(3)?;
            let dc: Option<i32> = row.get(4)?;
            Ok(Known {
                hash: row.get(0)?,
                broadcast: row.get(1)?,
                name: row.get(2)?,
                photo: photo.zip(dc),
                listed: row.get(5)?,
                muted: row.get(6)?,
                read_to: row.get(7)?,
            })
        });
        Ok(known.optional()?)
    }

    pub fn save_person(&self, person: &Person) -> Result<()> {
        lock(&self.db)
            .prepare_cached(
                "INSERT INTO peer (id, hash, broadcast, name, photo, photo_dc) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT DO UPDATE SET hash = coalesce(excluded.hash, hash), broadcast = excluded.broadcast,
                     name = excluded.name, photo = excluded.photo, photo_dc = excluded.photo_dc",
            )?
            .execute(params![
                person.peer.key(),
                person.hash,
                person.broadcast,
                person.name,
                person.photo.map(|(id, _)| id),
                person.photo.map(|(_, dc)| dc),
            ])?;
        Ok(())
    }

    pub fn set_name(&self, peer: Peer, name: &str) -> Result<()> {
        lock(&self.db).prepare_cached("UPDATE peer SET name = ?2 WHERE id = ?1")?.execute(params![peer.key(), name])?;
        Ok(())
    }

    /// Marks a known peer as a chat that the app shows.
    pub fn list_chat(&self, peer: Peer) -> Result<()> {
        lock(&self.db).prepare_cached("UPDATE peer SET listed = 1 WHERE id = ?1")?.execute([peer.key()])?;
        Ok(())
    }

    pub fn set_muted(&self, peer: Peer, muted: Option<i64>) -> Result<()> {
        lock(&self.db).prepare_cached("UPDATE peer SET muted = ?2 WHERE id = ?1")?.execute(params![peer.key(), muted])?;
        Ok(())
    }

    /// The mute time for chats without their own setting; 0: not muted. None: never asked for.
    pub fn scope_mute(&self, scope: Scope) -> Result<Option<i64>> {
        meta(&lock(&self.db), scope_name(scope))
    }

    pub fn set_scope_mute(&self, scope: Scope, until: i64) -> Result<()> {
        set_meta(&lock(&self.db), scope_name(scope), until)
    }

    /// Shown chats of this kind that follow the setting for all.
    pub fn following(&self, scope: Scope) -> Result<Vec<Peer>> {
        let db = lock(&self.db);
        let mut statement = db.prepare_cached("SELECT id, broadcast FROM peer WHERE listed = 1 AND muted IS NULL")?;
        let peers = statement
            .query_map([], |row| Ok((Peer::from_key(row.get(0)?), row.get(1)?)))?
            .collect::<rusqlite::Result<Vec<(Peer, bool)>>>()?;
        Ok(peers.into_iter().filter(|(peer, broadcast)| peer.scope(*broadcast) == scope).map(|(peer, _)| peer).collect())
    }

    pub fn add_outgoing(&self, peer: Peer, id: i32) -> Result<()> {
        lock(&self.db)
            .prepare_cached("INSERT OR IGNORE INTO outgoing VALUES (?1, ?2)")?
            .execute([peer.key(), id.into()])?;
        Ok(())
    }

    /// Own messages up to `last` that were not reported as read yet, oldest first.
    pub fn outgoing(&self, peer: Peer, last: i32) -> Result<Vec<i32>> {
        let ids = lock(&self.db)
            .prepare_cached("SELECT id FROM outgoing WHERE peer = ?1 AND id <= ?2 ORDER BY id")?
            .query_map([peer.key(), last.into()], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    /// Never goes back.
    pub fn set_read_to(&self, peer: Peer, last: i32) -> Result<()> {
        let db = lock(&self.db);
        db.prepare_cached("UPDATE peer SET read_to = max(read_to, ?2) WHERE id = ?1")?.execute([peer.key(), last.into()])?;
        db.prepare_cached("DELETE FROM outgoing WHERE peer = ?1 AND id <= ?2")?.execute([peer.key(), last.into()])?;
        Ok(())
    }

    pub fn reactions(&self, peer: Peer, message: i32) -> Result<Vec<StoredReaction>> {
        let found = lock(&self.db)
            .prepare_cached("SELECT sender, emoji, timestamp FROM reaction WHERE peer = ?1 AND message = ?2")?
            .query_map([peer.key(), message.into()], |row| {
                Ok(StoredReaction { sender: row.get(0)?, emoji: row.get(1)?, timestamp: row.get(2)? })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(found)
    }

    pub fn save_reaction(&self, peer: Peer, message: i32, reaction: &StoredReaction) -> Result<()> {
        lock(&self.db)
            .prepare_cached("INSERT OR REPLACE INTO reaction VALUES (?1, ?2, ?3, ?4, ?5)")?
            .execute(params![peer.key(), message, reaction.sender, reaction.emoji, reaction.timestamp])?;
        Ok(())
    }
}

fn read_cache(db: &Connection) -> Result<Cache> {
    let SessionData { home_dc, dc_options: mut dcs, .. } = SessionData::default();
    let mut statement = db.prepare("SELECT id, ipv4, ipv6, key FROM dc")?;
    for row in statement.query_map([], read_dc)? {
        let (id, ipv4, ipv6, key) = row?;
        let auth_key = key.map(TryInto::try_into).transpose().map_err(|_| StorageError::Damaged)?;
        let option = DcOption {
            id,
            ipv4: ipv4.parse().map_err(|_| StorageError::Damaged)?,
            ipv6: ipv6.parse().map_err(|_| StorageError::Damaged)?,
            auth_key,
        };
        dcs.insert(id, option);
    }
    let home = meta(db, "home_dc")?.map_or(home_dc, |home| home as i32);
    Ok(Cache { home, dcs, own: meta(db, "own")? })
}

/// The library's connection pool uses the datacenter part only; the rest completes the trait.
impl Session for Storage {
    type Error = StorageError;

    fn home_dc_id(&self) -> Result<i32> {
        Ok(lock(&self.cache).home)
    }

    fn set_home_dc_id(&self, dc_id: i32) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            self.durable(|db| set_meta(db, "home_dc", dc_id.into()))?;
            lock(&self.cache).home = dc_id;
            Ok(())
        })
    }

    fn dc_option(&self, dc_id: i32) -> Result<Option<DcOption>> {
        Ok(lock(&self.cache).dcs.get(&dc_id).cloned())
    }

    fn set_dc_option(&self, dc_option: &DcOption) -> BoxFuture<'_, Result<()>> {
        let option = dc_option.clone();
        Box::pin(async move {
            // The library repeats all of them on every connection.
            if lock(&self.cache).dcs.get(&option.id) == Some(&option) {
                return Ok(());
            }
            self.durable(|db| {
                db.execute(
                    "INSERT OR REPLACE INTO dc VALUES (?1, ?2, ?3, ?4)",
                    params![option.id, option.ipv4.to_string(), option.ipv6.to_string(), option.auth_key.as_ref().map(|key| &key[..])],
                )?;
                Ok(())
            })?;
            lock(&self.cache).dcs.insert(option.id, option);
            Ok(())
        })
    }

    fn peer(&self, peer: PeerId) -> BoxFuture<'_, Result<Option<PeerInfo>>> {
        Box::pin(async move {
            let Some(id) = peer.bare_id().or_else(|| self.own()) else { return Ok(None) };
            let peer = match peer.kind() {
                PeerKind::User => Peer::User(id),
                PeerKind::Chat => Peer::Group(id),
                PeerKind::Channel => Peer::Channel(id),
            };
            let Some(known) = self.known(peer)? else { return Ok(None) };
            let auth = known.hash.map(PeerAuth::from_hash);
            Ok(Some(match peer {
                Peer::User(id) => PeerInfo::User { id, auth, bot: None, is_self: Some(self.own() == Some(id)) },
                Peer::Group(id) => PeerInfo::Chat { id },
                Peer::Channel(id) => {
                    let kind = if known.broadcast { ChannelKind::Broadcast } else { ChannelKind::Megagroup };
                    PeerInfo::Channel { id, auth, kind: Some(kind) }
                }
            }))
        })
    }

    /// Does nothing: `save_person` keeps more about a peer than the library offers here.
    fn cache_peer(&self, _: PeerInfo) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn updates_state(&self) -> BoxFuture<'_, Result<UpdatesState>> {
        Box::pin(async { self.state() })
    }

    fn set_update_state(&self, update: UpdateState) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let mut state = UpdatesState { channels: vec![], ..self.state()? };
            match update {
                UpdateState::All(all) => state = all,
                UpdateState::Primary { pts, date, seq } => state = UpdatesState { pts, date, seq, ..state },
                UpdateState::Secondary { qts } => state.qts = qts,
                UpdateState::Channel { id, pts } => state.channels.push(ChannelState { id, pts }),
            }
            self.save_state(&state)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(peer: Peer, name: &str) -> Person {
        Person { peer, hash: Some(7), broadcast: false, name: Some(name.into()), photo: Some((5, 2)) }
    }

    #[tokio::test]
    async fn login_survives_reopening_and_reset_forgets_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.db");
        let storage = Storage::open(&path).unwrap();
        let known = storage.dc_option(4).unwrap().unwrap();
        assert_eq!((storage.home_dc_id().unwrap(), known.auth_key), (2, None));
        let keyed = DcOption { auth_key: Some([9; 256]), ..known.clone() };
        storage.set_dc_option(&keyed).await.unwrap();
        storage.set_home_dc_id(4).await.unwrap();
        storage.sign_in(10).unwrap();
        storage.save_person(&person(Peer::User(10), "Me")).unwrap();
        drop(storage);

        let storage = Storage::open(&path).unwrap();
        assert_eq!((storage.home_dc_id().unwrap(), storage.own()), (4, Some(10)));
        assert_eq!(storage.dc_option(4).unwrap(), Some(keyed));
        let own = storage.peer(PeerId::self_user()).await.unwrap().unwrap();
        assert!(matches!(own, PeerInfo::User { id: 10, is_self: Some(true), .. }));

        storage.reset().unwrap();
        assert_eq!((storage.home_dc_id().unwrap(), storage.own()), (2, None));
        assert_eq!(storage.dc_option(4).unwrap(), Some(known));
        assert_eq!(storage.known(Peer::User(10)).unwrap(), None);
        drop(storage);
        for file in std::fs::read_dir(dir.path()).unwrap() {
            let bytes = std::fs::read(file.unwrap().path()).unwrap();
            assert!(!bytes.windows(32).any(|part| part == [9; 32]), "the key is still on disk");
        }
    }

    #[test]
    fn state_keeps_the_channels_that_are_not_named() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(&dir.path().join("session.db")).unwrap();
        assert_eq!(storage.state().unwrap(), UpdatesState::default());
        let channel = |id, pts| ChannelState { id, pts };
        let state = |pts, channels| UpdatesState { pts, qts: 1, date: 2, seq: 3, channels };
        storage.save_state(&state(4, vec![channel(1, 10), channel(2, 20)])).unwrap();
        storage.save_state(&state(5, vec![channel(2, 21)])).unwrap();
        assert_eq!(storage.state().unwrap(), state(5, vec![channel(1, 10), channel(2, 21)]));
        storage.forget_channel(1).unwrap();
        assert_eq!(storage.state().unwrap(), state(5, vec![channel(2, 21)]));
    }

    #[test]
    fn a_newer_name_keeps_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(&dir.path().join("session.db")).unwrap();
        let peer = Peer::Channel(3);
        storage.save_person(&person(peer, "Old")).unwrap();
        storage.list_chat(peer).unwrap();
        storage.set_muted(peer, Some(0)).unwrap();
        storage.set_read_to(peer, 8).unwrap();
        storage.set_read_to(peer, 6).unwrap();
        storage.save_person(&Person { hash: None, photo: None, ..person(peer, "New") }).unwrap();
        let known = storage.known(peer).unwrap().unwrap();
        let expected = Known {
            hash: Some(7),
            name: Some("New".into()),
            listed: true,
            muted: Some(0),
            read_to: 8,
            ..Known::default()
        };
        assert_eq!(known, expected);
    }

    #[test]
    fn outgoing_messages_are_told_apart_by_chat() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(&dir.path().join("session.db")).unwrap();
        let (one, two) = (Peer::User(1), Peer::User(2));
        for (peer, id) in [(one, 5), (one, 9), (two, 6), (one, 5)] {
            storage.add_outgoing(peer, id).unwrap();
        }
        assert_eq!(storage.outgoing(one, 8).unwrap(), [5]);
        storage.set_read_to(one, 8).unwrap();
        assert_eq!(storage.outgoing(one, 100).unwrap(), [9]);
        assert_eq!(storage.outgoing(two, 100).unwrap(), [6]);
    }
}
