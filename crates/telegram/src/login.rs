//! Phone number, code, password; `qr` has the other way. Nothing the user types here is kept longer than the login needs it.

use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use app_core::{Event, LoginStep};
use grammers_session::Session;
use grammers_crypto::two_factor_auth::{calculate_2fa, check_p_and_g};
use grammers_tl_types::{RemoteCall, enums, functions, types};
use tokio::task::spawn_blocking;

use crate::account::Account;
use crate::qr::Way;
use crate::wire::Fault;
use crate::{ApiKeys, Error};

/// What the login waits for.
#[derive(Default)]
pub(crate) enum Stage {
    /// The phone number, or a scan of the QR code.
    #[default]
    Phone,
    Code { phone: String, ticket: String, by_email: bool },
    Password(Box<types::account::Password>),
    Done,
}

/// The user can act on some errors; the text of the others names no input.
pub(crate) fn explain(fault: Fault) -> anyhow::Error {
    let error = match &fault {
        Fault::Offline => Error::Offline,
        Fault::Wait(seconds) => Error::TooMany { seconds: Some(*seconds) },
        Fault::Refused { name, .. } => match name.as_str() {
            "PHONE_NUMBER_INVALID" => Error::WrongPhone,
            "PHONE_NUMBER_BANNED" => Error::Banned,
            "PHONE_NUMBER_UNOCCUPIED" => Error::NoAccount,
            "PHONE_CODE_INVALID" | "PHONE_CODE_EMPTY" | "CODE_INVALID" | "EMAIL_CODE_INVALID" => Error::WrongCode,
            "PHONE_CODE_EXPIRED" | "PHONE_CODE_HASH_EMPTY" | "EMAIL_VERIFY_EXPIRED" => Error::ExpiredCode,
            "PASSWORD_HASH_INVALID" => Error::WrongPassword,
            "API_ID_INVALID" | "API_ID_PUBLISHED_FLOOD" => Error::BadKeys,
            "PHONE_NUMBER_FLOOD" | "PHONE_PASSWORD_FLOOD" => Error::TooMany { seconds: None },
            _ => return fault.into(),
        },
        Fault::LoggedOut | Fault::Broken => return fault.into(),
    };
    error.into()
}

impl Account {
    /// Asks, and moves to the datacenter that has the account when the server names one.
    pub async fn ask_login<R: RemoteCall>(&self, request: &R) -> Result<R::Return, Fault> {
        let answer = self.link.ask(request).await;
        let Err(Fault::Refused { code: 303, value: Some(dc), .. }) = &answer else { return answer };
        let (old, new) = (self.link.home()?, *dc as i32);
        self.link.wire().hang_up(old);
        self.storage.set_home_dc_id(new).await.map_err(|_| Fault::Broken)?;
        self.link.ask(request).await
    }

    async fn ask_user(&self, step: LoginStep) -> Result<()> {
        self.emit(vec![Event::Login(step)]).await
    }

    pub async fn submit_phone(self: &Arc<Self>, phone: &str) -> Result<()> {
        let phone: String = phone.chars().filter(char::is_ascii_digit).collect();
        ensure!((5..=20).contains(&phone.len()), Error::WrongPhone);
        self.way.send_replace(Way::Typed);
        let mut stage = self.stage.lock().await;
        ensure!(!matches!(*stage, Stage::Done), "already signed in");
        let ApiKeys { id, hash } = self.keys.clone();
        let settings = types::CodeSettings {
            allow_flashcall: false,
            current_number: false,
            allow_app_hash: false,
            allow_missed_call: false,
            allow_firebase: false,
            logout_tokens: None,
            token: None,
            app_sandbox: None,
            unknown_number: false,
        };
        let request =
            functions::auth::SendCode { phone_number: phone.clone(), api_id: id, api_hash: hash, settings: settings.into() };
        match self.ask_login(&request).await.map_err(explain)? {
            enums::auth::SentCode::Code(sent) => {
                let by_email = match sent.r#type {
                    enums::auth::SentCodeType::SetUpEmailRequired(_) => {
                        bail!("Telegram wants a login e-mail address first; set it in an official app")
                    }
                    kind => matches!(kind, enums::auth::SentCodeType::EmailCode(_)),
                };
                *stage = Stage::Code { phone, ticket: sent.phone_code_hash, by_email };
                self.ask_user(LoginStep::Code { wrong: false }).await
            }
            enums::auth::SentCode::Success(done) => self.finish(&mut stage, done.authorization).await,
            enums::auth::SentCode::PaymentRequired(_) => {
                bail!("Telegram sends no free code to this number; sign in with an official app first")
            }
        }
    }

    pub async fn submit_code(self: &Arc<Self>, code: &str) -> Result<()> {
        let mut stage = self.stage.lock().await;
        let Stage::Code { phone, ticket, by_email } = &*stage else { bail!("no code was asked for") };
        let code: String = code.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
        let (phone_code, email_verification) = if *by_email {
            (None, Some(types::EmailVerificationCode { code }.into()))
        } else {
            (Some(code), None)
        };
        let request = functions::auth::SignIn {
            phone_number: phone.clone(),
            phone_code_hash: ticket.clone(),
            phone_code,
            email_verification,
        };
        let fault = match self.ask_login(&request).await {
            Ok(answer) => return self.finish(&mut stage, answer).await,
            Err(fault) => fault,
        };
        if fault.is("SESSION_PASSWORD_NEEDED") {
            return self.ask_password(&mut stage, false).await;
        }
        let error = explain(fault);
        match error.downcast_ref() {
            Some(Error::WrongCode) => self.ask_user(LoginStep::Code { wrong: true }).await?,
            Some(Error::ExpiredCode | Error::NoAccount) => {
                *stage = Stage::Phone;
                self.ask_user(LoginStep::Phone).await?;
            }
            _ => {}
        }
        Err(error)
    }

    pub async fn submit_password(self: &Arc<Self>, text: String) -> Result<()> {
        let mut stage = self.stage.lock().await;
        let Stage::Password(password) = &*stage else { bail!("no password was asked for") };
        let password = password.clone();
        // Slow on purpose, by design of the method.
        let answer = spawn_blocking(move || prove(&password, &text)).await.context("password check failed")??;
        let fault = match self.ask_login(&functions::auth::CheckPassword { password: answer.into() }).await {
            Ok(answer) => return self.finish(&mut stage, answer).await,
            Err(fault) => fault,
        };
        // Each proof is good for one try.
        if fault.is("PASSWORD_HASH_INVALID") || fault.is("SRP_ID_INVALID") || fault.is("SRP_PASSWORD_CHANGED") {
            let wrong = fault.is("PASSWORD_HASH_INVALID");
            self.ask_password(&mut stage, wrong).await?;
        }
        Err(explain(fault))
    }

    pub async fn ask_password(&self, stage: &mut Stage, wrong: bool) -> Result<()> {
        let answer = self.link.ask(&functions::account::GetPassword {}).await.map_err(explain)?;
        let enums::account::Password::Password(password) = answer;
        let hint = password.hint.clone().unwrap_or_default();
        *stage = Stage::Password(Box::new(password));
        self.ask_user(LoginStep::Password { hint, wrong }).await
    }

    pub async fn finish(self: &Arc<Self>, stage: &mut Stage, answer: enums::auth::Authorization) -> Result<()> {
        let done = match answer {
            enums::auth::Authorization::Authorization(done) => done,
            enums::auth::Authorization::SignUpRequired(_) => {
                *stage = Stage::Phone;
                self.ask_user(LoginStep::Phone).await?;
                bail!(Error::NoAccount);
            }
        };
        self.signed_in(done.user).await?;
        *stage = Stage::Done;
        Ok(())
    }
}

/// The prime that Telegram uses. Checking another one takes seconds.
pub(crate) const KNOWN_PRIME: &str = "c71caeb9c6b1c9048e6c522f70f13f73980d40238e3e21c14934d037563d930f48198a0aa7c14058229493d22530f4dbfa336f6e0ac925139543aed44cce7c3720fd51f69458705ac68cd4fe6b6b13abdc9746512969328454f18faf8c595f642477fe96bb2a941d5bcd1d4ac8cc49880708fa9b378e3c4f3a9060bee67cf9a4a4a695811051907e162753b56b0f6b410dba74d8a84b2a14b3144e0ef1284754fd17ed950d5965b4b9dd46582db1178d169c6bc465b0d6ff9ca3928fef5b9ae4e418fc15e83ebea0f87fa9ff5eed70050ded2849f47bf959d956850ce929851f0d8115f635b105ee2e4e15d04b2454bf6f4fadf034b10403119cd8e3b92fcc5b";

/// Shows that we know the password, without sending it.
fn prove(password: &types::account::Password, text: &str) -> Result<types::InputCheckPasswordSrp> {
    use enums::PasswordKdfAlgo as Method;
    let Some(Method::Sha256Sha256Pbkdf2Hmacsha512iter100000Sha256ModPow(method)) = &password.current_algo else {
        bail!("this kind of password is not supported");
    };
    let known = method.p.iter().map(|byte| format!("{byte:02x}")).collect::<String>() == KNOWN_PRIME;
    let safe = if known { matches!(method.g, 3 | 4 | 5 | 7) } else { check_p_and_g(&method.p, &method.g) };
    ensure!(safe, "the server's password parameters are not safe");
    let (Some(srp_b), Some(srp_id)) = (&password.srp_b, password.srp_id) else { bail!("password details are missing") };
    let secret = password.secure_random.clone();
    let (m1, a) = calculate_2fa(&method.salt1, &method.salt2, &method.p, &method.g, srp_b.clone(), secret, text);
    Ok(types::InputCheckPasswordSrp { srp_id, a: a.to_vec(), m1: m1.to_vec() })
}
