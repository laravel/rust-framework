use std::fmt;
use std::sync::Arc;

use axum::extract::FromRequestParts;
use http::request::Parts;
use laravel_core::auth::Code;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};

use super::{Auth, Loaded, Stateful, TOKEN_LENGTH, fingerprint, fingerprint_matches, now};
use crate::auth::events::{
    RecoveryCodeUsed, RecoveryCodesGenerated, TwoFactorChallenged, TwoFactorDisabled, TwoFactorEnabled, TwoFactorFailed,
};
use crate::auth::{self, Authenticatable, TwoFactorAuthenticatable, TwoFactorCredentials};
use crate::error::{Error, Result};
use crate::event::emit;
use crate::hash::Password;
use crate::lang;
use crate::rate_limit::{self, Limit, TooManyAttemptsInternals as _};
use crate::session::SessionInternals as _;
use crate::str::try_random;
use crate::validation::InvalidInput;

pub(super) const SETUP: &str = "auth.two_factor_setup";
pub(super) const CHALLENGE: &str = "auth.two_factor_challenge";

/// A login that needs a second factor. Return this error with `?` to redirect the browser
/// to the challenge page or send `{"two_factor":true}` to a JSON client.
#[derive(Debug, thiserror::Error)]
#[error("Two-factor authentication is required.")]
pub struct TwoFactorRequired;

#[derive(Serialize, Deserialize)]
struct Challenge<Id> {
    id: Id,
    fingerprint: String,
    remember: bool,
    expires: u64,
}

impl<U: Authenticatable> Auth<U> {
    pub(super) async fn begin_challenge(&self, state: &Stateful<U>, user: &U, remember: bool) -> Result<()> {
        state.session.regenerate()?;
        state.session.forget(auth::SESSION_KEY);
        self.forget_remember_cookie(state);
        self.set_user(Loaded::Guest);
        state.session.put(
            CHALLENGE,
            Challenge {
                id: user.auth_id(),
                fingerprint: fingerprint(user, state.encrypter.key()),
                remember,
                expires: now() + 600,
            },
        );
        emit(TwoFactorChallenged { user: user.clone() }).await;
        Err(Error::new(401, TwoFactorRequired))
    }
}

/// The QR code and manual key for an authenticator the user hasn't confirmed yet.
pub struct PendingTwoFactor {
    secret: String,
    account: String,
    issuer: String,
}

impl fmt::Debug for PendingTwoFactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingTwoFactor").finish_non_exhaustive()
    }
}

impl PendingTwoFactor {
    /// The Base32 key for users who can't scan the QR code.
    #[must_use]
    pub fn secret(&self) -> &str {
        &self.secret
    }

    /// The authenticator URL encoded in the QR code.
    #[must_use]
    pub fn otpauth_url(&self) -> String {
        const COMPONENT: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');
        let issuer = utf8_percent_encode(&self.issuer, COMPONENT);
        let account = utf8_percent_encode(&self.account, COMPONENT);
        format!(
            "otpauth://totp/{issuer}:{account}?secret={}&issuer={issuer}",
            self.secret
        )
    }

    /// Renders the setup QR code as an SVG.
    ///
    /// # Errors
    ///
    /// Fails when the application name and account make the URL too long for a QR code.
    pub fn qr_code_svg(&self) -> Result<String> {
        Ok(qrcode::QrCode::new(self.otpauth_url())?
            .render::<qrcode::render::svg::Color<'_>>()
            .min_dimensions(192, 192)
            .build())
    }
}

#[derive(Serialize, Deserialize)]
struct Setup {
    account: String,
    credentials: TwoFactorCredentials,
}

/// Manages two-factor authentication and completes a challenged login on a `web` route.
/// Protect setup, recovery codes, and removal with [`RequirePassword`](auth::RequirePassword).
///
/// ```no_run
/// use laravel::auth::{TwoFactor, TwoFactorAuthenticatable};
/// use laravel::hash::Password;
///
/// async fn challenge<U: TwoFactorAuthenticatable>(two_factor: TwoFactor<U>, code: Password) -> laravel::Result<()> {
///     let user = two_factor.challenge(&code).await?;
///     Ok(())
/// }
/// ```
pub struct TwoFactor<U: TwoFactorAuthenticatable>(Auth<U>);

impl<U: TwoFactorAuthenticatable> fmt::Debug for TwoFactor<U> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TwoFactor").finish_non_exhaustive()
    }
}

impl<U: TwoFactorAuthenticatable, S: Send + Sync> FromRequestParts<S> for TwoFactor<U> {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self> {
        let auth = Auth::of(parts).await?;
        auth.stateful("two_factor")?;
        Ok(Self(auth))
    }
}

impl<U: TwoFactorAuthenticatable> TwoFactor<U> {
    fn state(&self) -> &Stateful<U> {
        let super::Guard::Session(state) = &self.0.0.guard else {
            unreachable!("the extractor requires a session")
        };
        state
    }

    /// The user waiting to complete login, or `None` if the challenge is absent, expired,
    /// or invalidated by a change of password or authenticator.
    ///
    /// # Errors
    ///
    /// Fails if the provider can't look up the user.
    pub async fn challenged_user(&self) -> Result<Option<U>> {
        Ok(self.challenged().await?.map(|(user, _)| user))
    }

    async fn challenged(&self) -> Result<Option<(U, bool)>> {
        let state = self.state();
        let Some(challenge) = state.session.get::<Challenge<U::Id>>(CHALLENGE) else {
            return Ok(None);
        };
        if now() < challenge.expires
            && let Some(user) = state.provider.find(&challenge.id).await?
            && user.has_two_factor()
            && fingerprint_matches(state, &user, &challenge.fingerprint)
        {
            return Ok(Some((user, challenge.remember)));
        }
        state.session.forget(CHALLENGE);
        Ok(None)
    }

    /// Consumes an authenticator or recovery code and completes the login, including "remember me".
    ///
    /// # Errors
    ///
    /// A missing or expired challenge requires a fresh login. Invalid codes and throttled
    /// attempts return errors on `code`. Cache, provider, and session errors propagate.
    pub async fn challenge(&self, code: &Password) -> Result<U> {
        let (user, remember) = self.challenged().await?.ok_or_else(auth::unauthenticated)?;
        let key = limit(&user, "login").await?;
        let mut credentials = user.two_factor().cloned().ok_or_else(auth::unauthenticated)?;
        let Some(used) = credentials.consume(code.as_str().trim()) else {
            emit(TwoFactorFailed { user }).await;
            return Err(invalid_code());
        };

        let state = self.state();
        let user = state
            .provider
            .update_two_factor(&user, Some(&credentials), None)
            .await?
            .ok_or_else(invalid_code)?;
        state.session.forget(CHALLENGE);
        rate_limit::clear(&key).await?;
        if let Code::Recovery = used {
            emit(RecoveryCodeUsed {
                user: user.clone(),
                remaining: credentials.recovery_codes().len(),
            })
            .await;
        }
        self.0.complete_login(state, &user, remember).await?;
        Ok(user)
    }

    /// Starts setup in the session. Calling this again keeps the same key until the user
    /// confirms or cancels setup. An enrolled user keeps their existing authenticator.
    ///
    /// # Errors
    ///
    /// Fails for a guest or if Laravel can't load the user, generate credentials, or encrypt them.
    pub async fn enable(&self) -> Result<()> {
        let user = self.user().await?;
        let state = self.state();
        if !user.has_two_factor() && !state.session.has(SETUP) {
            let setup = Setup {
                account: user.two_factor_account().to_owned(),
                credentials: TwoFactorCredentials::generate()?,
            };
            state.session.put(SETUP, state.encrypter.encrypt(setup)?);
        }
        Ok(())
    }

    /// Returns the setup key and QR code until the user confirms or cancels setup.
    ///
    /// # Errors
    ///
    /// Fails if the pending setup can't be decrypted.
    pub fn pending(&self) -> Result<Option<PendingTwoFactor>> {
        Ok(self.setup()?.map(|setup| PendingTwoFactor {
            secret: setup.credentials.setup_key(),
            account: setup.account,
            issuer: crate::config::config().app.name.clone(),
        }))
    }

    fn setup(&self) -> Result<Option<Setup>> {
        let state = self.state();
        state
            .session
            .get::<String>(SETUP)
            .map(|encrypted| Ok(state.encrypter.decrypt(&encrypted)?))
            .transpose()
    }

    /// Enables two-factor authentication after the first code matches. Other sessions expire.
    ///
    /// # Errors
    ///
    /// Fails for guests, invalid codes, or missing setup. Cache, session, and provider errors propagate.
    pub async fn confirm(&self, code: &Password) -> Result<()> {
        let user = self.user().await?;
        let mut setup = self.setup()?.ok_or_else(invalid_code)?;
        let key = limit(&user, "setup").await?;
        if user.has_two_factor() || !setup.credentials.confirm(code.as_str().trim()) {
            return Err(invalid_code());
        }
        let user = self.change(&user, Some(&setup.credentials)).await?;
        rate_limit::clear(&key).await?;
        emit(TwoFactorEnabled { user: user.clone() }).await;
        emit(RecoveryCodesGenerated { user }).await;
        Ok(())
    }

    /// Replaces all eight recovery codes without changing the authenticator or logging anyone out.
    /// Does nothing for a user without an authenticator.
    ///
    /// # Errors
    ///
    /// Fails for a guest or if Laravel can't generate or store the codes.
    pub async fn regenerate_recovery_codes(&self) -> Result<()> {
        let user = self.user().await?;
        let Some(mut credentials) = user.two_factor().cloned() else {
            return Ok(());
        };
        credentials.regenerate()?;
        let user = self.change(&user, Some(&credentials)).await?;
        emit(RecoveryCodesGenerated { user }).await;
        Ok(())
    }

    /// Cancels pending setup or removes the authenticator and signs out other devices.
    ///
    /// # Errors
    ///
    /// Fails for a guest or if the session or provider can't save the change.
    pub async fn disable(&self) -> Result<()> {
        let user = self.user().await?;
        self.state().session.forget(SETUP);
        if user.has_two_factor() {
            let user = self.change(&user, None).await?;
            emit(TwoFactorDisabled { user }).await;
        }
        Ok(())
    }

    async fn user(&self) -> Result<U> {
        self.0.user().await?.ok_or_else(auth::unauthenticated)
    }

    async fn change(&self, user: &U, credentials: Option<&TwoFactorCredentials>) -> Result<U> {
        let state = self.state();
        let changed = user.has_two_factor() != credentials.is_some();
        let token = if credentials.is_none() {
            Some(format!("{}:{}", try_random(20)?, try_random(39)?))
        } else {
            None
        };
        let updated = state
            .provider
            .update_two_factor(user, credentials, token.as_deref())
            .await?
            .ok_or_else(|| crate::abort_with(409, "Your two-factor settings changed. Please try again."))?;
        if changed {
            state.session.forget(SETUP);
            self.0.start_session(state, &updated)?;
            state
                .session
                .destroy_other_sessions(serde_json::to_value(user.auth_id())?);
            if let Some(old) = self.0.remember_token(state, user) {
                self.0.queue_remember_cookie(state, &updated, token.unwrap_or(old))?;
            }
        }
        self.0.set_user(Loaded::User(Arc::new(updated.clone())));
        Ok(updated)
    }
}

fn invalid_code() -> Error {
    InvalidInput::new()
        .with(
            "code",
            lang::get!("The provided two-factor authentication code was invalid."),
        )
        .into()
}

async fn limit<U: Authenticatable>(user: &U, purpose: &str) -> Result<String> {
    let key = format!(
        "two_factor:{purpose}:{}:{}",
        std::any::type_name::<U>(),
        auth::id_string(&user.auth_id())?
    );
    if let Err(limited) = rate_limit::attempt(&key, Limit::per_minute(5)).await? {
        let seconds = limited.retry_after_seconds();
        let message = lang::choice!(
            seconds,
            "Too many attempts. Please try again in :seconds second.",
            "Too many attempts. Please try again in :seconds seconds.",
            seconds = seconds
        );
        return Err(Error::new(429, InvalidInput::new().with("code", message)));
    }
    Ok(key)
}

// Disabling the authenticator must not restore the fingerprint from before enrollment.
// Keep a generation in the remember token, separate from the part rotated at logout...
fn generation<U: Authenticatable>(user: &U) -> Option<&str> {
    let (generation, _) = user.remember_token()?.split_once(':')?;
    (generation.len() == 20).then_some(generation)
}

pub(super) fn identity<U: Authenticatable>(user: &U) -> String {
    user.two_factor().map_or_else(
        || generation(user).unwrap_or_default().to_owned(),
        TwoFactorCredentials::setup_key,
    )
}

pub(super) fn rotate_token<U: Authenticatable>(user: &U) -> Result<String> {
    match generation(user) {
        Some(generation) => Ok(format!("{generation}:{}", try_random(39)?)),
        None => Ok(try_random(TOKEN_LENGTH)?),
    }
}
