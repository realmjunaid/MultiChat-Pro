//! Login by scanning a QR code with a phone that is signed in.
//!
//! The code holds a token that gives this session access to whichever account accepts it. It goes to the app
//! in `Event::Qr` and nowhere else.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use anyhow::{Result, ensure};
use app_core::{Event, LoginStep};
use grammers_session::Session;
use grammers_session::updates::UpdatesLike;
use grammers_tl_types::{enums, functions};
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep, timeout};

use crate::account::{Account, lock, now, updates_of};
use crate::login::{Stage, explain};
use crate::wire::Fault;
use crate::{ApiKeys, Error};

/// Nobody is looking at the code any more after this long.
const PATIENCE: Duration = Duration::from_secs(5 * 60);
/// Used when the token's end makes no sense, because the clock of this PC is wrong.
const LIFETIME: i64 = 30;
/// A new code comes this much before the old one ends.
const EARLY: i64 = 2;
const RETRY: Duration = Duration::from_secs(5);
const SOON: Duration = Duration::from_secs(1);
/// Longer waits end the codes.
const LONGEST_WAIT: u32 = 60;
/// How long `start` and `use_qr` wait to report wrong keys. Without a connection the work goes on after them.
const FIRST_ANSWER: Duration = Duration::from_secs(20);

/// How the user signs in now.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Way {
    /// Codes are shown by the task with this number.
    Codes(u64),
    /// They ran out or were refused.
    CodesEnded,
    /// With the phone number, or the password after a scan.
    Typed,
}

/// The answer to the first code; None when codes are shown already.
type First = Option<oneshot::Receiver<Result<()>>>;

pub(crate) async fn first_answer(first: First) -> Result<()> {
    let Some(first) = first else { return Ok(()) };
    match timeout(FIRST_ANSWER, first).await {
        Ok(Ok(answer)) => answer,
        // Still trying, or stopped meanwhile.
        Ok(Err(_)) | Err(_) => Ok(()),
    }
}

enum Round {
    /// Signed in, or the password is asked for.
    Done,
    /// A code is shown for this long.
    Shown(Duration),
    /// Nothing new yet: ask again after this time.
    Again(Duration),
}

impl Account {
    pub async fn use_phone(&self) -> Result<()> {
        let mut turn = self.turn.lock().await;
        ensure!(!self.is_signed_in(), "already signed in");
        // In our turn, so no code follows. An accepted one that is on its way still signs in.
        self.way.send_replace(Way::Typed);
        self.emit_in(&mut turn, vec![Event::Login(LoginStep::Phone)]).await
    }

    /// For `start`: does not take the user away from another way to sign in.
    pub fn resume_codes(self: &Arc<Self>) -> First {
        let ended = *self.way.borrow() == Way::CodesEnded;
        if ended && !self.is_signed_in() { self.show_codes() } else { None }
    }

    pub fn show_codes(self: &Arc<Self>) -> First {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let number = NEXT.fetch_add(1, Relaxed);
        let mut task = lock(&self.coder);
        let started = self.way.send_if_modified(|way| {
            let start = !matches!(way, Way::Codes(_));
            if start {
                *way = Way::Codes(number);
            }
            start
        });
        if !started {
            return None;
        }
        let (tell, first) = oneshot::channel();
        let (account, before) = (self.clone(), task.take());
        *task = Some(tokio::spawn(async move {
            if let Some(before) = before
                && before.await.is_err()
            {
                log::error!("login task failed");
            }
            account.codes(number, tell).await;
        }));
        Some(first)
    }

    async fn codes(self: Arc<Self>, number: u64, tell: oneshot::Sender<Result<()>>) {
        let mine = Way::Codes(number);
        let mut tell = Some(tell);
        let end = Instant::now() + PATIENCE;
        if let Some(updates) = &mut *self.updates.lock().await {
            // About earlier codes; the first request tells how things are now.
            while updates.try_recv().is_ok() {}
        }
        // An accepted login on its way to another datacenter.
        let mut moving = None;
        let mut fault = None;
        while *self.way.borrow() == mine && !self.link.is_stopping() && Instant::now() < end {
            let pause = match self.round(mine, &mut moving).await {
                Ok(Round::Done) => {
                    self.leave_codes(mine);
                    if let Some(tell) = tell.take() {
                        let _ = tell.send(Ok(()));
                    }
                    return;
                }
                Ok(round) => round,
                Err(error) => {
                    fault = Some(error);
                    break;
                }
            };
            if let Some(tell) = tell.take() {
                let _ = tell.send(Ok(()));
            }
            self.wait(mine, pause).await;
        }
        let mut turn = self.turn.lock().await;
        if self.link.is_stopping() || *self.way.borrow() != mine {
            return;
        }
        self.way.send_replace(Way::CodesEnded);
        // The connection would only cost a ping every minute.
        if let Ok(home) = self.link.home() {
            self.link.wire().hang_up(home);
        }
        match (tell.take(), fault) {
            // The caller still waits and gets the reason.
            (Some(tell), Some(fault)) => {
                let _ = tell.send(Err(fault));
            }
            _ => {
                if self.emit_in(&mut turn, vec![Event::Disconnected]).await.is_err() {
                    log::error!("Disconnected was not handled");
                }
            }
        }
    }

    fn leave_codes(&self, mine: Way) {
        self.way.send_if_modified(|way| {
            let leave = *way == mine;
            if leave {
                *way = Way::Typed;
            }
            leave
        });
    }

    /// Asks for a code. The same request tells whether the last one was accepted, so it does not matter
    /// when the update about that comes. An error ends the codes.
    async fn round(self: &Arc<Self>, mine: Way, moving: &mut Option<(i32, Vec<u8>)>) -> Result<Round> {
        let mut stage = self.stage.lock().await;
        if matches!(*stage, Stage::Done) {
            return Ok(Round::Done);
        }
        let answer = match moving.take() {
            Some((dc, token)) => self.move_login(dc, token, moving).await,
            None => {
                let ApiKeys { id: api_id, hash: api_hash } = self.keys.clone();
                let request = functions::auth::ExportLoginToken { api_id, api_hash, except_ids: vec![] };
                match self.ask_login(&request).await {
                    Ok(enums::auth::LoginToken::MigrateTo(to)) => self.move_login(to.dc_id, to.token, moving).await,
                    answer => answer,
                }
            }
        };
        let fault = match answer {
            Ok(enums::auth::LoginToken::Token(code)) => {
                let mut turn = self.turn.lock().await;
                if *self.way.borrow() == mine {
                    self.emit_in(&mut turn, vec![Event::Qr(link(&code.token))]).await?;
                }
                let left = i64::from(code.expires) - now()?;
                let left = if (EARLY + 1..=2 * LIFETIME).contains(&left) { left } else { LIFETIME };
                return Ok(Round::Shown(Duration::from_secs((left - EARLY) as u64)));
            }
            Ok(enums::auth::LoginToken::Success(done)) => {
                self.finish(&mut stage, done.authorization).await?;
                return Ok(Round::Done);
            }
            // Moved twice.
            Ok(enums::auth::LoginToken::MigrateTo(to)) => {
                *moving = Some((to.dc_id, to.token));
                return Ok(Round::Again(SOON));
            }
            Err(fault) => fault,
        };
        match fault {
            fault if fault.is("SESSION_PASSWORD_NEEDED") => match self.ask_password(&mut stage, false).await {
                Ok(()) => Ok(Round::Done),
                Err(error) if error.downcast_ref() == Some(&Error::Offline) => Ok(Round::Again(RETRY)),
                Err(error) => Err(error),
            },
            // The code ended on the way, or counts already: a new request tells.
            Fault::Refused { name, .. } if name.starts_with("AUTH_TOKEN_") => Ok(Round::Again(SOON)),
            Fault::Offline => Ok(Round::Again(RETRY)),
            Fault::Refused { code: 500.., .. } => Ok(Round::Again(RETRY)),
            Fault::Wait(seconds) if seconds <= LONGEST_WAIT => Ok(Round::Again(Duration::from_secs(seconds.into()))),
            fault => Err(explain(fault)),
        }
    }

    /// Takes an accepted login to the datacenter that has the account.
    async fn move_login(
        &self,
        dc: i32,
        token: Vec<u8>,
        moving: &mut Option<(i32, Vec<u8>)>,
    ) -> Result<enums::auth::LoginToken, Fault> {
        let old = self.link.home()?;
        if old != dc {
            self.link.wire().hang_up(old);
            self.storage.set_home_dc_id(dc).await.map_err(|_| Fault::Broken)?;
        }
        let answer = self.link.ask(&functions::auth::ImportLoginToken { token: token.clone() }).await;
        if matches!(answer, Err(Fault::Offline | Fault::Wait(_) | Fault::Refused { code: 500.., .. })) {
            // It was accepted already, so asking for a new code would lose it.
            *moving = Some((dc, token));
        }
        answer
    }

    /// Until the time is over, the user chose another way, or the code that is shown was scanned.
    async fn wait(&self, mine: Way, round: Round) {
        let (time, shown) = match round {
            Round::Done => return,
            Round::Shown(time) => (time, true),
            Round::Again(time) => (time, false),
        };
        let mut way = self.way.subscribe();
        let work = async {
            let mut updates = self.updates.lock().await;
            loop {
                let next = match &mut *updates {
                    Some(updates) => updates.recv().await,
                    None => None,
                };
                match next {
                    // Without a code there is only the pause to wait for.
                    Some(_) if !shown => {}
                    Some(UpdatesLike::Updates(news)) => {
                        let scanned = |update: &enums::Update| matches!(update, enums::Update::LoginToken);
                        if matches!(news, enums::Updates::TooLong) || updates_of(&news).iter().any(scanned) {
                            return;
                        }
                    }
                    // The news may have been lost with the connection.
                    Some(UpdatesLike::ConnectionClosed | UpdatesLike::MalformedUpdates) => return,
                    Some(_) => {}
                    None => {
                        self.hang_up().await;
                        *updates = Some(self.dial_again());
                        if shown {
                            return;
                        }
                    }
                }
            }
        };
        let work = async {
            tokio::select! {
                () = work => {}
                () = sleep(time) => {}
                _ = way.wait_for(|way| *way != mine) => {}
            }
        };
        let _ = self.link.unless_stopped(work).await;
    }
}

fn link(token: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut link = "tg://login?token=".to_owned();
    for part in token.chunks(3) {
        let bytes = part.iter().chain(&[0; 2]).take(3).fold(0, |all, byte| all << 8 | usize::from(*byte));
        for digit in 0..=part.len() {
            link.push(DIGITS[bytes >> (18 - 6 * digit) & 63].into());
        }
    }
    link
}

#[cfg(test)]
mod tests {
    use super::link;

    #[test]
    fn the_link_is_base64url_without_padding() {
        assert_eq!(link(b""), "tg://login?token=");
        assert_eq!(link(b"f"), "tg://login?token=Zg");
        assert_eq!(link(b"fo"), "tg://login?token=Zm8");
        assert_eq!(link(b"foobar"), "tg://login?token=Zm9vYmFy");
        assert_eq!(link(&[0xfb, 0xff, 0xfe]), "tg://login?token=-__-");
    }
}
