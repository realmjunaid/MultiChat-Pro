//! The edge to the library's connection pool. Everything above it is tested against a fake of `Dial`.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use grammers_mtsender::{ConnectionParams, InvocationError, NoRetries, SenderPool, SenderPoolHandle};
use grammers_session::updates::UpdatesLike;
use grammers_session::{BoxFuture, Session};
use grammers_tl_types::{Deserializable, RemoteCall};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::session::Storage;

/// A live connection answers within seconds; the library notices a dead one after about a minute.
const ANSWER_TIME: Duration = Duration::from_secs(60);
/// The library drops updates beyond this many and catches up later.
const UPDATE_QUEUE: usize = 1000;
/// Used when the server says "slow down" without a time.
const DEFAULT_WAIT: u32 = 60;

pub(crate) trait Wire: Send + Sync + 'static {
    /// Sends one request to a datacenter, connecting first when needed.
    fn call(&self, dc: i32, request: Vec<u8>) -> BoxFuture<'static, Result<Vec<u8>, InvocationError>>;
    fn hang_up(&self, dc: i32);
    fn quit(&self);
}

pub(crate) struct Line {
    pub wire: Arc<dyn Wire>,
    pub updates: mpsc::Receiver<UpdatesLike>,
    /// Ends after `quit`.
    pub runner: JoinHandle<()>,
}

pub(crate) trait Dial: Send + Sync + 'static {
    /// Makes no connection yet; the first call does.
    fn dial(&self, storage: Arc<Storage>, api_id: i32) -> Line;
}

pub(crate) struct Network;

struct Pool(SenderPoolHandle);

impl Dial for Network {
    fn dial(&self, storage: Arc<Storage>, api_id: i32) -> Line {
        let params = ConnectionParams {
            // Shown in the user's list of active sessions.
            device_model: "MultiChat Pro".to_owned(),
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
            // `Link` decides, so that waits can be shown to the user and interrupted.
            retry_policy: Box::new(NoRetries),
            updates_channel_capacity: NonZeroUsize::new(UPDATE_QUEUE).unwrap_or(NonZeroUsize::MIN),
            ..Default::default()
        };
        let pool = SenderPool::with_configuration(storage, api_id, params);
        let runner = tokio::spawn(pool.runner.run());
        Line { wire: Arc::new(Pool(pool.handle.thin)), updates: pool.updates, runner }
    }
}

impl Wire for Pool {
    fn call(&self, dc: i32, request: Vec<u8>) -> BoxFuture<'static, Result<Vec<u8>, InvocationError>> {
        let handle = self.0.clone();
        Box::pin(async move { handle.raw_invoke_in_dc(dc, request).await })
    }

    fn hang_up(&self, dc: i32) {
        self.0.disconnect_from_dc(dc);
    }

    fn quit(&self) {
        self.0.quit();
    }
}

/// Why a request has no answer. Never holds what was asked.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Fault {
    /// No connection, or it broke, or the account stops. The request may still have worked.
    Offline,
    /// The server asks to wait this many seconds.
    Wait(u32),
    /// The session is over.
    LoggedOut,
    /// The server's error, such as `CHAT_WRITE_FORBIDDEN`, with the number that was in it.
    Refused { code: i32, name: String, value: Option<u32> },
    /// The answer could not be read, or the session file failed.
    Broken,
}

impl Fault {
    pub fn is(&self, wanted: &str) -> bool {
        matches!(self, Self::Refused { name, .. } if name == wanted)
    }
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Offline => f.write_str("no answer from the server"),
            Self::Wait(seconds) => write!(f, "the server asks to wait {seconds} seconds"),
            Self::LoggedOut => f.write_str("the session is over"),
            Self::Refused { code, name, .. } => write!(f, "the server refused it: {code} {name}"),
            Self::Broken => f.write_str("unexpected answer"),
        }
    }
}

impl std::error::Error for Fault {}

impl From<InvocationError> for Fault {
    fn from(error: InvocationError) -> Self {
        match error {
            InvocationError::Rpc(error) => {
                let (code, name, value) = (error.code, error.name, error.value);
                if code == 420 {
                    return Self::Wait(value.unwrap_or(DEFAULT_WAIT));
                }
                // 401 is also the answer that a password is needed, which is part of a login.
                if (code == 401 && name != "SESSION_PASSWORD_NEEDED") || name == "AUTH_KEY_DUPLICATED" {
                    return Self::LoggedOut;
                }
                Self::Refused { code, name, value }
            }
            InvocationError::Io(_) | InvocationError::Transport(_) | InvocationError::Dropped(_) => Self::Offline,
            InvocationError::Session(_)
            | InvocationError::Deserialize(_)
            | InvocationError::InvalidDc
            | InvocationError::Authentication(_) => Self::Broken,
        }
    }
}

/// Requests of one account. Keeps the waits that the server asked for: until one is over,
/// requests of the same kind fail here without bothering the server.
pub(crate) struct Link {
    storage: Arc<Storage>,
    wire: RwLock<Arc<dyn Wire>>,
    waits: Mutex<HashMap<u32, Instant>>,
    stopping: watch::Receiver<bool>,
}

impl Link {
    pub fn new(storage: Arc<Storage>, wire: Arc<dyn Wire>, stopping: watch::Receiver<bool>) -> Self {
        Self { storage, wire: RwLock::new(wire), waits: Mutex::default(), stopping }
    }

    pub fn wire(&self) -> Arc<dyn Wire> {
        self.wire.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn replace(&self, wire: Arc<dyn Wire>) {
        *self.wire.write().unwrap_or_else(PoisonError::into_inner) = wire;
    }

    pub fn home(&self) -> Result<i32, Fault> {
        self.storage.home_dc_id().map_err(|_| Fault::Broken)
    }

    pub async fn ask<R: RemoteCall>(&self, request: &R) -> Result<R::Return, Fault> {
        self.ask_in(self.home()?, request).await
    }

    pub async fn ask_in<R: RemoteCall>(&self, dc: i32, request: &R) -> Result<R::Return, Fault> {
        let body = request.to_bytes();
        // Every request starts with the number of its kind.
        let kind = body.first_chunk().map_or(0, |start| u32::from_le_bytes(*start));
        if let Some(left) = self.wait_left(kind) {
            return Err(Fault::Wait(left));
        }
        let call = timeout(ANSWER_TIME, self.wire().call(dc, body));
        let answer = match self.unless_stopped(call).await {
            Some(Ok(answer)) => answer,
            Some(Err(_)) | None => return Err(Fault::Offline),
        };
        let answer = answer.map_err(|error| {
            // This one is about a single chat, not about all requests of the kind.
            let one_chat = error.is("SLOWMODE_WAIT");
            let fault = Fault::from(error);
            if let Fault::Wait(seconds) = fault
                && !one_chat
            {
                let until = Instant::now() + Duration::from_secs(seconds.into());
                self.waits.lock().unwrap_or_else(PoisonError::into_inner).insert(kind, until);
            }
            fault
        })?;
        R::Return::from_bytes(&answer).map_err(|_| Fault::Broken)
    }

    fn wait_left(&self, kind: u32) -> Option<u32> {
        let mut waits = self.waits.lock().unwrap_or_else(PoisonError::into_inner);
        let left = waits.get(&kind)?.saturating_duration_since(Instant::now());
        if left.is_zero() {
            waits.remove(&kind);
            return None;
        }
        Some(left.as_secs() as u32 + 1)
    }

    /// None when the account was told to stop meanwhile.
    pub async fn unless_stopped<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        let mut stopping = self.stopping.clone();
        tokio::select! {
            biased;
            _ = stopping.wait_for(|stopping| *stopping) => None,
            done = work => Some(done),
        }
    }

    pub fn is_stopping(&self) -> bool {
        *self.stopping.borrow()
    }
}

#[cfg(test)]
mod tests {
    use grammers_mtsender::RpcError;

    use super::*;

    fn fault(code: i32, message: &str) -> Fault {
        let error = grammers_tl_types::types::RpcError { error_code: code, error_message: message.into() };
        InvocationError::Rpc(RpcError::from(error)).into()
    }

    #[test]
    fn server_errors_are_told_apart() {
        assert_eq!(fault(420, "FLOOD_WAIT_31"), Fault::Wait(31));
        assert_eq!(fault(420, "SLOWMODE_WAIT_5"), Fault::Wait(5));
        assert_eq!(fault(401, "AUTH_KEY_UNREGISTERED"), Fault::LoggedOut);
        assert_eq!(fault(401, "SESSION_REVOKED"), Fault::LoggedOut);
        assert_eq!(fault(406, "AUTH_KEY_DUPLICATED"), Fault::LoggedOut);
        assert!(fault(401, "SESSION_PASSWORD_NEEDED").is("SESSION_PASSWORD_NEEDED"));
        let migrate = Fault::Refused { code: 303, name: "PHONE_MIGRATE".into(), value: Some(4) };
        assert_eq!(fault(303, "PHONE_MIGRATE_4"), migrate);
        assert_eq!(Fault::from(InvocationError::Dropped("gone")), Fault::Offline);
    }
}
