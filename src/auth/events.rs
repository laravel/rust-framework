//! The events that authentication dispatches, such as [`Login`] and [`PasswordReset`].
//!
//! Each event that names a user is generic over the user type, as [`Created<M>`](crate::model::Created)
//! is over the model, so a listener takes an `Event<Login<User>>`:
//!
//! ```no_run
//! # #[derive(Clone)] pub struct User { pub id: i64 }
//! use laravel::auth::events::Login;
//! use laravel::event::{Event, listener};
//!
//! #[listener]
//! async fn record_login(event: Event<Login<User>>) {
//!     tracing::info!(user = event.user.id, remember = event.remember, "logged in");
//! }
//! ```
//!
//! Authentication dispatches each event with [`event::dispatch`](crate::event::dispatch) once the
//! change it describes has happened, so a listener's error fails the call that dispatched it. No
//! event holds a password, a code, a token, or a secret. When the user type is a
//! [model](crate::model), the events that hold a user are [`Queueable`](crate::queue::Queueable),
//! and the queue stores the user's key.

use std::net::IpAddr;

/// A user logged in: through [`Auth::login`](super::Auth::login) or
/// [`Auth::attempt`](super::Auth::attempt), by finishing a
/// [two-factor challenge](super::TwoFactor::challenge), or with a remember cookie once their
/// session ended.
#[derive(Clone, Debug)]
pub struct Login<U> {
    /// The user who logged in.
    pub user: U,
    /// Whether the user has a remember cookie: they asked to be remembered, or a remember cookie
    /// logged them in.
    pub remember: bool,
}

/// A user logged out, through [`Auth::logout`](super::Auth::logout).
#[derive(Clone, Debug)]
pub struct Logout<U> {
    /// The user who logged out.
    pub user: U,
}

/// A login failed: [`Auth::validate`](super::Auth::validate), or [`Auth::attempt`](super::Auth::attempt),
/// found no user with that login and password.
#[derive(Clone, Debug)]
pub struct Failed<U> {
    /// What the user typed into the login field, such as their email address.
    pub login: String,
    /// The user with that login, when there is one and the password was wrong.
    pub user: Option<U>,
}

/// A login was refused because it failed too many times in the last minute.
#[derive(Clone, Debug, crate::queue::Queueable)]
pub struct Lockout {
    /// What the user typed into the login field.
    pub login: String,
    /// The IP address the request came from.
    pub ip: Option<IpAddr>,
}

/// A user's password changed, through [`Auth::update_password`](super::Auth::update_password).
#[derive(Clone, Debug)]
pub struct PasswordUpdated<U> {
    /// The user, with their new password hash.
    pub user: U,
}

/// A user logged out their other devices, through
/// [`Auth::logout_other_devices`](super::Auth::logout_other_devices).
#[derive(Clone, Debug)]
pub struct OtherDeviceLogout<U> {
    /// The user, who stays logged in on this device.
    pub user: U,
}

/// A password reset link was sent, through
/// [`Passwords::send_reset_link`](super::Passwords::send_reset_link).
#[derive(Clone, Debug)]
pub struct PasswordResetLinkSent<U> {
    /// The user the link was sent to.
    pub user: U,
}

/// A user reset their password, through [`Passwords::reset`](super::Passwords::reset).
#[derive(Clone, Debug)]
pub struct PasswordReset<U> {
    /// The user, with their new password hash.
    pub user: U,
}

/// A user verified their email address, through
/// [`EmailVerification::verify`](super::EmailVerification::verify).
#[derive(Clone, Debug)]
pub struct Verified<U> {
    /// The user who verified their email.
    pub user: U,
}

/// A user with two-factor authentication entered the right password, and must enter a code next.
#[derive(Clone, Debug)]
pub struct TwoFactorChallenged<U> {
    /// The user who must enter a code.
    pub user: U,
}

/// A two-factor challenge got a wrong code. The password was right, so it may have leaked.
#[derive(Clone, Debug)]
pub struct TwoFactorFailed<U> {
    /// The challenged user.
    pub user: U,
}

/// A user turned on two-factor authentication, through
/// [`TwoFactor::confirm`](super::TwoFactor::confirm).
#[derive(Clone, Debug)]
pub struct TwoFactorEnabled<U> {
    /// The user, with their new credentials.
    pub user: U,
}

/// A user turned off two-factor authentication, through
/// [`TwoFactor::disable`](super::TwoFactor::disable).
#[derive(Clone, Debug)]
pub struct TwoFactorDisabled<U> {
    /// The user, without credentials.
    pub user: U,
}

/// A user got new recovery codes: when they turned on two-factor authentication, or through
/// [`TwoFactor::regenerate_recovery_codes`](super::TwoFactor::regenerate_recovery_codes).
#[derive(Clone, Debug)]
pub struct RecoveryCodesGenerated<U> {
    /// The user, with their new codes.
    pub user: U,
}

/// A user finished a two-factor challenge with a recovery code, which no longer works.
#[derive(Clone, Debug)]
pub struct RecoveryCodeUsed<U> {
    /// The user, without the used code.
    pub user: U,
    /// How many recovery codes the user has left.
    pub remaining: usize,
}
