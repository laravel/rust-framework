//! Two-factor authentication with codes from an authenticator app, and recovery codes.

mod totp;

use std::any::{Any, TypeId, type_name};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use axum::extract::FromRequestParts;
use http::StatusCode;
use http::request::Parts;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use super::events::{RecoveryCodeUsed, RecoveryCodesGenerated, TwoFactorDisabled, TwoFactorEnabled, TwoFactorFailed};
use super::{Auth, Authenticatable, Provider, Registry};
use crate::cache::{CacheManager, Repository};
use crate::crypt::{Encrypter, hmac};
use crate::error::{Error, Result};
use crate::event::dispatch;
use crate::http::{Json, Redirect, Request};
use crate::rate_limit::{self, Limit};
use crate::routing::url::route_to;
use crate::session::Session;
use crate::time::Timestamp;
use crate::validation::InvalidInput;

/// The session key of the secret that [`TwoFactor::enable`] made, before [`TwoFactor::confirm`]
/// stores it.
pub(super) const SETUP: &str = "auth.two_factor_setup";

/// How many wrong codes [`TwoFactor::challenge`] allows each challenged user.
const LIMIT: Limit = Limit::per_minute(5);

/// How long a claimed code stays claimed: longer than the 90 seconds it's valid for.
const CLAIM: Duration = Duration::from_secs(120);

/// The recovery codes that new credentials get.
const RECOVERY_CODES: usize = 8;

/// The characters of recovery codes: lowercase letters and digits without `0`, `o`, `1`, and
/// `l`, which look alike. 32 of them, so each holds 5 bits.
const RECOVERY_ALPHABET: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";

/// The message a wrong code gives the `code` field.
const INVALID_CODE: &str = "The provided two-factor authentication code was invalid.";

/// The characters an `otpauth://` label and query value keep as they are.
const OTPAUTH: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');

/// A user who can turn on two-factor authentication.
///
/// Derive it. The derive reads the `two_factor` field, and the field the user logs in by, which
/// authenticator apps show as the account's name:
///
/// ```
/// use laravel::auth::{Authenticatable, RememberToken, TwoFactorAuthenticatable, TwoFactorCredentials};
/// use laravel::hash::PasswordHash;
///
/// #[derive(Clone, Authenticatable, TwoFactorAuthenticatable)]
/// pub struct User {
///     pub id: i64,
///     pub email: String,
///     pub password: Option<PasswordHash>,
///     pub remember_token: Option<RememberToken>,
///     pub two_factor: Option<TwoFactorCredentials>,
/// }
/// ```
///
/// A [model](crate::model) keeps the field encrypted, as an
/// `Option<Encrypted<TwoFactorCredentials>>` in a nullable text column, with `#[serde(skip)]`.
/// The field is `None` while two-factor authentication is off. Mark a field with another name
/// with `#[auth(two_factor)]`. The account's name is the field marked `#[auth(username)]`, or
/// else `email`.
///
/// Deriving it turns on two-factor authentication for the session guard's users: a user whose
/// field is `Some` enters a code after their password, on the page marked
/// [`#[laravel::auth::page(two_factor_challenge)]`](macro@super::page). [`TwoFactor`] sets it up
/// and checks the codes, and the provider stores the credentials with
/// [`UserProvider::update_two_factor`](super::UserProvider::update_two_factor). The derive is the
/// only way to implement the trait, because it registers the user type with the session guard,
/// and it doesn't work on generic structs.
///
/// A field of another type doesn't compile:
///
/// ```compile_fail
/// # use laravel::auth::{Authenticatable, RememberToken, TwoFactorAuthenticatable};
/// # use laravel::hash::PasswordHash;
/// #[derive(Clone, Authenticatable, TwoFactorAuthenticatable)]
/// pub struct User {
///     pub id: i64,
///     pub email: String,
///     pub password: Option<PasswordHash>,
///     pub remember_token: Option<RememberToken>,
///     pub two_factor: Option<String>,
/// }
/// ```
pub trait TwoFactorAuthenticatable: Authenticatable + super::__private::DerivedTwoFactor {
    /// The user's credentials, or `None` while two-factor authentication is off.
    fn two_factor(&self) -> Option<&TwoFactorCredentials>;

    /// The name authenticator apps show for the user's account, such as their email address.
    fn two_factor_account(&self) -> &str;

    /// Whether the user has turned on two-factor authentication.
    fn has_two_factor(&self) -> bool {
        self.two_factor().is_some()
    }
}

/// A user's confirmed two-factor secret and recovery codes.
///
/// A model keeps them in an `Option<Encrypted<TwoFactorCredentials>>` field, which stores them as
/// encrypted JSON. Their debug output is redacted. [`TwoFactor::confirm`] makes them when a user
/// turns on two-factor authentication. Tests and seeders make them with
/// [`generate`](Self::generate):
///
/// ```
/// use laravel::auth::TwoFactorCredentials;
///
/// let two_factor = TwoFactorCredentials::generate()?;
///
/// assert_eq!(two_factor.recovery_codes().len(), 8);
/// assert_eq!(two_factor.current_code().len(), 6);
/// # Ok::<(), laravel::Error>(())
/// ```
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwoFactorCredentials {
    secret: Secret,
    recovery_codes: Vec<String>,
    enabled_at: Timestamp,
}

/// A secret in Base32, as authenticator apps read it. Credentials whose secret isn't Base32 don't
/// load, so codes are never checked against a key that anyone could guess.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
struct Secret(String);

impl Secret {
    fn generate() -> Result<Self> {
        Ok(Self(totp::base32(&random_bytes::<{ totp::SECRET_BYTES }>()?)))
    }

    fn bytes(&self) -> Vec<u8> {
        totp::from_base32(&self.0).expect("a secret is Base32")
    }
}

impl TryFrom<String> for Secret {
    type Error = &'static str;

    fn try_from(secret: String) -> std::result::Result<Self, Self::Error> {
        match totp::from_base32(&secret) {
            Some(bytes) if !bytes.is_empty() => Ok(Self(secret)),
            _ => Err("a two-factor secret must be Base32"),
        }
    }
}

impl From<Secret> for String {
    fn from(secret: Secret) -> Self {
        secret.0
    }
}

impl fmt::Debug for TwoFactorCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TwoFactorCredentials")
            .field("enabled_at", &self.enabled_at)
            .finish_non_exhaustive()
    }
}

impl TwoFactorCredentials {
    /// New credentials with a random secret and eight recovery codes, turned on now.
    ///
    /// # Errors
    ///
    /// Fails when the operating system can't provide random bytes.
    pub fn generate() -> Result<Self> {
        Self::new(Secret::generate()?)
    }

    fn new(secret: Secret) -> Result<Self> {
        Ok(Self {
            secret,
            recovery_codes: recovery_codes()?,
            enabled_at: Timestamp::try_from(crate::clock::system_now()).unwrap_or(Timestamp::UNIX_EPOCH),
        })
    }

    /// The recovery codes the user hasn't used yet, such as `a7k2m-9xq4p`. Each logs the user in
    /// once in place of a code from their app.
    #[must_use]
    pub fn recovery_codes(&self) -> &[String] {
        &self.recovery_codes
    }

    /// When the user turned on two-factor authentication.
    #[must_use]
    pub fn enabled_at(&self) -> Timestamp {
        self.enabled_at
    }

    /// The code an authenticator app shows now, for tests and seeders.
    #[must_use]
    pub fn current_code(&self) -> String {
        totp::code(&self.secret.bytes(), totp::step_at(unix_seconds()))
    }
}

/// The secret that [`TwoFactor::enable`] made, which the user scans into their authenticator app
/// before [`TwoFactor::confirm`] stores it.
pub struct PendingTwoFactor {
    secret: String,
    issuer: String,
    account: String,
}

impl fmt::Debug for PendingTwoFactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingTwoFactor")
            .field("issuer", &self.issuer)
            .field("account", &self.account)
            .finish_non_exhaustive()
    }
}

impl PendingTwoFactor {
    /// The secret in Base32, for users who type it into their app.
    #[must_use]
    pub fn secret(&self) -> &str {
        &self.secret
    }

    /// The `otpauth://` URL that the QR code holds, for a page that draws its own QR code. The
    /// issuer is the application's name, from `APP_NAME`.
    #[must_use]
    pub fn otpauth_url(&self) -> String {
        let issuer = utf8_percent_encode(&self.issuer, OTPAUTH);
        let account = utf8_percent_encode(&self.account, OTPAUTH);

        format!(
            "otpauth://totp/{issuer}:{account}?secret={}&issuer={issuer}",
            self.secret
        )
    }

    /// The QR code of the [`otpauth_url`](Self::otpauth_url), as an SVG document, black on white.
    ///
    /// # Panics
    ///
    /// Panics when the URL is too long for a QR code, which takes an application name and account
    /// name of over a thousand characters.
    #[must_use]
    pub fn qr_code_svg(&self) -> String {
        qrcode::QrCode::new(self.otpauth_url())
            .expect("the otpauth URL fits in a QR code")
            .render::<qrcode::render::svg::Color<'_>>()
            .min_dimensions(192, 192)
            .build()
    }
}

/// [`Auth::attempt`] and [`Auth::login`] fail with it, with a `401` status, for a user with
/// two-factor authentication, after storing the half-finished login in the session.
///
/// It renders as a redirect to the page marked
/// [`#[laravel::auth::page(two_factor_challenge)]`](macro@super::page), and as `200` with
/// `{"two_factor": true}` for a request that expects JSON. Its status keeps it out of error
/// reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("Two-factor authentication is required.")]
pub struct TwoFactorRequired;

/// The error that sends a user with two-factor authentication to the challenge.
#[track_caller]
pub(super) fn required() -> Error {
    Error::new(401, TwoFactorRequired)
}

/// The built-in rendering of [`TwoFactorRequired`]: a redirect to the challenge page, or
/// `{"two_factor": true}` for JSON.
pub(crate) fn render_required(
    error: &Error,
    request: &Request,
    _status: StatusCode,
) -> Option<axum::response::Response> {
    error.downcast_ref::<TwoFactorRequired>()?;
    if request.expects_json() {
        let json = Json(serde_json::json!({ "two_factor": true }));
        return Some(crate::http::IntoResponse::into_response(json).into_http());
    }
    let page = super::services(&request.parts().extensions)
        .ok()?
        .built::<Registry>()?
        .pages
        .two_factor_challenge?;
    let redirect = route_to(page.handler, ()).map(Redirect::to);

    Some(crate::http::IntoResponse::into_response(redirect).into_http())
}

/// A user type that derives [`TwoFactorAuthenticatable`], which the derive registers, so the
/// session guard challenges users of that type.
#[doc(hidden)]
#[derive(Debug)]
pub struct __TwoFactorUser {
    pub user: fn() -> TypeId,
    pub credentials: fn(&dyn Any) -> Option<&TwoFactorCredentials>,
    pub set: SetCredentials,
}

/// Replaces a user's credentials, for code that doesn't know the user type derives
/// [`TwoFactorAuthenticatable`].
#[doc(hidden)]
pub type SetCredentials = fn(&mut dyn Any, Option<TwoFactorCredentials>) -> Result<()>;

inventory::collect!(__TwoFactorUser);

fn registered<U: 'static>() -> Option<&'static __TwoFactorUser> {
    inventory::iter::<__TwoFactorUser>
        .into_iter()
        .find(|registered| (registered.user)() == TypeId::of::<U>())
}

/// A user's credentials, for code that doesn't know the user type derives
/// [`TwoFactorAuthenticatable`].
pub(crate) type CredentialsOf = fn(&dyn Any) -> Option<&TwoFactorCredentials>;

/// How to read a user of type `U`'s credentials, when `U` derives [`TwoFactorAuthenticatable`].
pub(crate) fn credentials_of<U: 'static>() -> Option<CredentialsOf> {
    registered::<U>().map(|registered| registered.credentials)
}

/// How to set a user of type `U`'s credentials, when `U` derives [`TwoFactorAuthenticatable`].
#[cfg(feature = "database")]
pub(crate) fn set_credentials_of<U: 'static>() -> Option<SetCredentials> {
    registered::<U>().map(|registered| registered.set)
}

/// Two-factor authentication for users of type `U`: the login challenge, and turning it on and
/// off.
///
/// Take it as a handler argument, on routes in the `web` group, where the session guard logs in
/// users of type `U`:
///
/// ```no_run
/// # mod app {
/// # use laravel::auth::{Authenticatable, RememberToken, TwoFactorAuthenticatable, TwoFactorCredentials};
/// # use laravel::hash::PasswordHash;
/// # #[derive(Clone, Authenticatable, TwoFactorAuthenticatable)]
/// # pub struct User {
/// #     pub id: u64,
/// #     pub email: String,
/// #     pub password: Option<PasswordHash>,
/// #     pub remember_token: Option<RememberToken>,
/// #     pub two_factor: Option<TwoFactorCredentials>,
/// # }
/// # }
/// # mod dashboard { pub async fn show() {} }
/// # use app::*;
/// use laravel::auth::TwoFactor;
/// use laravel::prelude::*;
///
/// #[laravel::auth::page(two_factor_challenge)]
/// async fn show_challenge() -> &'static str {
///     "Enter the code from your authenticator app"
/// }
///
/// async fn challenge(two_factor: TwoFactor<User>, request: Request) -> laravel::Result<Redirect> {
///     two_factor.challenge(&request.string("code").unwrap_or_default()).await?;
///
///     Ok(Redirect::intended(dashboard::show, ()))
/// }
/// ```
///
/// Each code works once, even when two requests race. The cache's default store keeps the codes
/// that were used and the challenge's limit, so every server must share it, as for password reset
/// tokens.
pub struct TwoFactor<U: TwoFactorAuthenticatable> {
    auth: Auth<U>,
    provider: Arc<dyn Provider<U>>,
    cache: Repository,
    encrypter: Encrypter,
    session: Option<Session>,
}

/// The session's record of a secret that [`TwoFactor::enable`] made.
#[derive(Serialize, Deserialize)]
struct Setup {
    /// The secret in Base32, encrypted with the application's key.
    secret: String,
    account: String,
}

impl<U: TwoFactorAuthenticatable> fmt::Debug for TwoFactor<U> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TwoFactor").finish_non_exhaustive()
    }
}

impl<U: TwoFactorAuthenticatable, S: Send + Sync> FromRequestParts<S> for TwoFactor<U> {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self> {
        let services = super::services(&parts.extensions)?.clone();
        let registry = services.resolve::<Registry>().await?;
        let definition = registry.definition::<U>()?;

        Ok(Self {
            auth: Auth::of(parts).await?,
            provider: (definition.provider)(services.clone()).await?,
            cache: services.resolve::<CacheManager>().await?.default_store()?,
            encrypter: crate::crypt::of_request(&parts.extensions)?.clone(),
            session: parts.extensions.get::<Session>().cloned(),
        })
    }
}

impl<U: TwoFactorAuthenticatable> TwoFactor<U> {
    /// The user who entered their password and has yet to enter a code, or `None` when there's
    /// no such login in progress. The challenge page uses it to send everyone else to the login
    /// page.
    ///
    /// A challenge lasts ten minutes, and ends when the user's password changes or they turn off
    /// two-factor authentication.
    ///
    /// # Errors
    ///
    /// Fails when the provider fails.
    pub async fn challenged_user(&self) -> Result<Option<U>> {
        Ok(self.auth.challenged().await?.map(|(user, _)| user))
    }

    /// Log in the challenged user with a code from their authenticator app, or one of their
    /// recovery codes, and return them. They're remembered with a cookie when they chose it on
    /// the login form.
    ///
    /// Six digits are checked as a code from the app, and anything else as a recovery code,
    /// ignoring case and surrounding whitespace. A recovery code is removed once used, and
    /// dispatches [`RecoveryCodeUsed`](super::events::RecoveryCodeUsed). Logging in dispatches
    /// [`Login`](super::events::Login).
    ///
    /// It allows 5 wrong codes a minute for each challenged user.
    ///
    /// # Errors
    ///
    /// Without a live challenge, fails as [`Authenticated`](super::Authenticated) does for a
    /// guest, with a redirect to the login page. A wrong code dispatches
    /// [`TwoFactorFailed`](super::events::TwoFactorFailed) and fails like a failed validation,
    /// with "The provided two-factor authentication code was invalid." on the `code` field. Over
    /// the limit, fails the same way with "Too many attempts. Please try again in 42 seconds.", and
    /// a `429` status.
    /// Fails when the provider, the cache, or a listener fails.
    pub async fn challenge(&self, code: &str) -> Result<U> {
        let Some((user, remember)) = self.auth.challenged().await? else {
            return Err(super::unauthenticated());
        };
        let credentials = user.two_factor().cloned().ok_or_else(super::unauthenticated)?;
        let key = self.key(&user)?;
        if let Err(limited) = rate_limit::check(&key, LIMIT).await? {
            let seconds = limited.retry_after().as_secs().max(1);
            let message = format!("Too many attempts. Please try again in {seconds} seconds.");

            return Err(Error::new(429, InvalidInput::new().with("code", message)));
        }

        let code = code.trim();
        let mut user = user;
        let mut remaining = None;
        let accepted = if totp::is_code(code) {
            self.claim_code(&user, &credentials.secret.bytes(), code).await?
        } else {
            let code = code.to_lowercase();
            let index = recovery_code_index(&credentials, &code);
            match index {
                Some(index) if self.claim(&user, &format!("recovery:{}", self.hash(&code))).await? => {
                    let mut credentials = credentials;
                    credentials.recovery_codes.remove(index);
                    remaining = Some(credentials.recovery_codes.len());
                    self.provider.update_two_factor(&user, Some(&credentials)).await?;
                    user = self.provider.find(&user.auth_id()).await?.unwrap_or(user);
                    true
                }
                _ => false,
            }
        };

        if !accepted {
            rate_limit::hit(&key, LIMIT).await?;
            dispatch(TwoFactorFailed { user }).await?;

            return Err(InvalidInput::new().with("code", INVALID_CODE).into());
        }
        rate_limit::clear(&key, LIMIT).await?;

        if let Some(remaining) = remaining {
            dispatch(RecoveryCodeUsed {
                user: user.clone(),
                remaining,
            })
            .await?;
        }
        self.auth.finish_challenge(&user, remember).await?;

        Ok(user)
    }

    /// Start turning on two-factor authentication for the logged-in user: make a secret, and keep
    /// it in the session, encrypted, until [`confirm`](Self::confirm) stores it.
    /// [`pending`](Self::pending) returns it, for the settings page to show as a QR code. A secret
    /// that's already pending stays, so a second click doesn't break the QR code the user just
    /// scanned. The user keeps logging in with their password alone until they confirm. Does
    /// nothing for a user who has two-factor authentication on already: they turn it off first.
    ///
    /// # Errors
    ///
    /// A guest gets what [`Authenticate`](super::Authenticate) gives them. Fails when the secret
    /// can't be made or encrypted, or the route has no session.
    pub async fn enable(&self) -> Result<()> {
        let session = self.session("enable")?;
        let Some(user) = self.auth.user().await? else {
            return Err(super::unauthenticated());
        };
        if user.has_two_factor() || session.has(SETUP) {
            return Ok(());
        }

        let secret = Secret::generate()?;
        session.put(
            SETUP,
            Setup {
                secret: self.encrypter.encrypt_string(&secret.0)?,
                account: user.two_factor_account().to_owned(),
            },
        );

        Ok(())
    }

    /// The secret that [`enable`](Self::enable) made, until [`confirm`](Self::confirm) stores it,
    /// or `None`.
    ///
    /// # Errors
    ///
    /// Fails when the secret can't be decrypted, or the route has no session.
    pub fn pending(&self) -> Result<Option<PendingTwoFactor>> {
        let Some(setup) = self.session("pending")?.get::<Setup>(SETUP) else {
            return Ok(None);
        };

        Ok(Some(PendingTwoFactor {
            secret: self.encrypter.decrypt_string(&setup.secret)?,
            issuer: crate::config::config().app.name.clone(),
            account: setup.account,
        }))
    }

    /// Finish turning on two-factor authentication, with a code from the app the user scanned
    /// the [pending](Self::pending) secret into: store the secret through the provider, with eight
    /// new recovery codes. Logs the user out on their other devices, and keeps this one logged in.
    /// Dispatches [`TwoFactorEnabled`](super::events::TwoFactorEnabled) and
    /// [`RecoveryCodesGenerated`](super::events::RecoveryCodesGenerated).
    ///
    /// # Errors
    ///
    /// A guest gets what [`Authenticate`](super::Authenticate) gives them. A wrong code, or no
    /// pending secret, fails like a failed validation, with "The provided two-factor
    /// authentication code was invalid." on the `code` field. Fails when the provider, the cache,
    /// or a listener fails.
    pub async fn confirm(&self, code: &str) -> Result<()> {
        let Some(user) = self.auth.user().await? else {
            return Err(super::unauthenticated());
        };
        let secret = self
            .pending()?
            .and_then(|pending| Secret::try_from(pending.secret).ok());
        let Some(secret) = secret else {
            return Err(InvalidInput::new().with("code", INVALID_CODE).into());
        };
        let code = code.trim();
        if !totp::is_code(code) || !self.claim_code(&user, &secret.bytes(), code).await? {
            return Err(InvalidInput::new().with("code", INVALID_CODE).into());
        }

        let credentials = TwoFactorCredentials::new(secret)?;
        self.provider.update_two_factor(&user, Some(&credentials)).await?;
        self.session("confirm")?.forget(SETUP);
        let Some(user) = self.auth.refreshed("confirm", &user).await? else {
            return Ok(());
        };

        dispatch(TwoFactorEnabled { user: user.clone() }).await?;
        dispatch(RecoveryCodesGenerated { user }).await
    }

    /// Replace the logged-in user's recovery codes with eight new ones. Does nothing when they
    /// haven't turned on two-factor authentication. Dispatches
    /// [`RecoveryCodesGenerated`](super::events::RecoveryCodesGenerated).
    ///
    /// # Errors
    ///
    /// A guest gets what [`Authenticate`](super::Authenticate) gives them. Fails when the codes
    /// can't be made, or the provider or a listener fails.
    pub async fn regenerate_recovery_codes(&self) -> Result<()> {
        let Some(user) = self.auth.user().await? else {
            return Err(super::unauthenticated());
        };
        let Some(credentials) = user.two_factor() else {
            return Ok(());
        };

        let credentials = TwoFactorCredentials {
            recovery_codes: recovery_codes()?,
            ..credentials.clone()
        };
        self.provider.update_two_factor(&user, Some(&credentials)).await?;
        let user = self.provider.find(&user.auth_id()).await?.unwrap_or(user);

        dispatch(RecoveryCodesGenerated { user }).await
    }

    /// Turn off two-factor authentication for the logged-in user, and forget a secret that's
    /// pending. Logs the user out on their other devices, and keeps this one logged in. Does
    /// nothing more when it's already off. Dispatches
    /// [`TwoFactorDisabled`](super::events::TwoFactorDisabled).
    ///
    /// # Errors
    ///
    /// A guest gets what [`Authenticate`](super::Authenticate) gives them. Fails when the provider
    /// or a listener fails.
    pub async fn disable(&self) -> Result<()> {
        let Some(user) = self.auth.user().await? else {
            return Err(super::unauthenticated());
        };
        self.session("disable")?.forget(SETUP);
        if !user.has_two_factor() {
            return Ok(());
        }

        self.provider.update_two_factor(&user, None).await?;
        let Some(user) = self.auth.refreshed("disable", &user).await? else {
            return Ok(());
        };

        dispatch(TwoFactorDisabled { user }).await
    }

    /// Claim the step whose code from `secret` is `code`, so the code works once.
    async fn claim_code(&self, user: &U, secret: &[u8], code: &str) -> Result<bool> {
        for step in totp::matching_steps(secret, code, unix_seconds()) {
            if self.claim(user, &format!("step:{step}")).await? {
                return Ok(true);
            }
        }

        Ok(false)
    }

    /// Store a claim on one of the user's codes, and say whether this request made it.
    async fn claim(&self, user: &U, code: &str) -> Result<bool> {
        let key = format!("{}:{code}", self.key(user)?);

        self.cache.add(&key, true, CLAIM).await
    }

    /// The cache key of the user's challenge limit, which their claims extend.
    fn key(&self, user: &U) -> Result<String> {
        Ok(format!(
            "two_factor:{}:{}",
            type_name::<U>(),
            super::id_string(&user.auth_id())?
        ))
    }

    fn hash(&self, code: &str) -> String {
        hmac::sign(self.encrypter.key(), [code])
    }

    fn session(&self, method: &str) -> Result<&Session> {
        self.session.as_ref().ok_or_else(|| {
            crate::error::fail(format!(
                "`TwoFactor::{method}` needs a session: move the route to the `web` group"
            ))
        })
    }
}

/// The index of the recovery code that matches `code`, comparing each in constant time.
fn recovery_code_index(credentials: &TwoFactorCredentials, code: &str) -> Option<usize> {
    credentials
        .recovery_codes
        .iter()
        .enumerate()
        .fold(None, |found, (index, candidate)| {
            let matches = bool::from(candidate.as_bytes().ct_eq(code.as_bytes()));
            found.or(matches.then_some(index))
        })
}

/// Eight new recovery codes, such as `a7k2m-9xq4p`.
fn recovery_codes() -> Result<Vec<String>> {
    (0..RECOVERY_CODES)
        .map(|_| {
            let bytes = random_bytes::<10>()?;
            let mut code: String = bytes
                .iter()
                .map(|byte| char::from(RECOVERY_ALPHABET[usize::from(byte & 31)]))
                .collect();
            code.insert(5, '-');
            Ok(code)
        })
        .collect()
}

fn random_bytes<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|error| crate::error::fail(format!("couldn't get random bytes: {error}")))?;

    Ok(bytes)
}

/// The application clock's time, in seconds since the Unix epoch.
pub(super) fn unix_seconds() -> i64 {
    crate::clock::system_now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_codes_are_ten_characters_of_the_alphabet_split_by_a_hyphen() {
        let codes = recovery_codes().unwrap();

        assert_eq!(codes.len(), 8);
        for code in &codes {
            let (left, right) = code.split_once('-').unwrap();
            assert_eq!((left.len(), right.len()), (5, 5), "{code}");
            assert!(
                format!("{left}{right}")
                    .bytes()
                    .all(|byte| RECOVERY_ALPHABET.contains(&byte)),
                "{code}"
            );
        }
    }

    #[test]
    fn the_otpauth_url_encodes_the_issuer_and_account() {
        let pending = PendingTwoFactor {
            secret: "JBSWY3DPEHPK3PXP".to_owned(),
            issuer: "Acme & Co".to_owned(),
            account: "taylor@laravel.com".to_owned(),
        };

        assert_eq!(
            pending.otpauth_url(),
            "otpauth://totp/Acme%20%26%20Co:taylor%40laravel.com?secret=JBSWY3DPEHPK3PXP&issuer=Acme%20%26%20Co"
        );
        assert!(pending.qr_code_svg().starts_with("<?xml"));
    }

    #[test]
    fn debug_output_hides_the_secret_and_codes() {
        let credentials = TwoFactorCredentials {
            secret: Secret("JBSWY3DPEHPK3PXP".to_owned()),
            recovery_codes: vec!["a7k2m-9xq4p".to_owned()],
            enabled_at: Timestamp::UNIX_EPOCH,
        };

        let debug = format!("{credentials:?}");
        assert!(
            !debug.contains("JBSWY3DPEHPK3PXP") && !debug.contains("a7k2m"),
            "{debug}"
        );
    }

    #[test]
    fn credentials_whose_secret_isnt_base32_dont_load() {
        let credentials = |secret: &str| {
            serde_json::from_value::<TwoFactorCredentials>(serde_json::json!({
                "secret": secret,
                "recovery_codes": [],
                "enabled_at": "2026-11-15T09:00:00Z",
            }))
        };

        assert!(credentials("JBSWY3DPEHPK3PXP").is_ok());
        assert!(credentials("not base32!").is_err());
        assert!(credentials("").is_err());
    }
}
