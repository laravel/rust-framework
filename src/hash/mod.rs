//! Password hashing with bcrypt.
//!
//! [`make`] hashes a password with the configured [rounds](crate::config::Hashing::rounds),
//! [`check`] verifies a password against a stored hash, and [`needs_rehash`] says when a stored
//! hash should be replaced with a new one. Hashing is slow by design, so `make` and `check` run on
//! Tokio's blocking pool instead of stalling the task serving the request.
//!
//! ```no_run
//! # async fn example() -> laravel::Result<()> {
//! let hash = laravel::hash::make("correct horse battery staple").await?;
//!
//! assert!(laravel::hash::check("correct horse battery staple", &hash).await);
//! assert!(!laravel::hash::check("wrong password", &hash).await);
//! # Ok(()) }
//! ```
//!
//! Hashes use bcrypt's `$2y$` format, and `check` also verifies `$2a$` and `$2b$` hashes.

use std::fmt;
use std::ops::RangeInclusive;
use std::str::FromStr;

use bcrypt::{HashParts, Version};

use crate::context::Context;
use crate::error::Error;

/// The rounds bcrypt accepts.
pub(crate) const ROUNDS: RangeInclusive<u32> = 4..=31;

/// The most bytes of a password bcrypt uses.
pub const MAX_PASSWORD_BYTES: usize = 72;

/// Hash a password with the configured rounds, on Tokio's blocking pool.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// let hash = laravel::hash::make("correct horse battery staple").await?;
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// Fails with a `422` [`PasswordTooLong`] for a password over [`MAX_PASSWORD_BYTES`], which
/// bcrypt would otherwise cut short. Fails with a `500` when the configured rounds are out of
/// bcrypt's range of 4 to 31, or when hashing can't run.
///
/// # Panics
///
/// Panics outside of the application: see [`Context`], or without a
/// Tokio runtime.
pub async fn make(password: &str) -> crate::Result<PasswordHash> {
    let rounds = rounds("laravel::hash::make()");

    if password.len() > MAX_PASSWORD_BYTES {
        return Err(Error::new(422, PasswordTooLong));
    }

    let password = password.to_owned();
    let parts = tokio::task::spawn_blocking(move || bcrypt::hash_with_result(password, rounds)).await??;

    Ok(PasswordHash(parts.format_for_version(Version::TwoY)))
}

/// Whether a password matches a stored hash, verified on Tokio's blocking pool.
///
/// An empty hash, a malformed one, or one that isn't bcrypt's is never a match. As bcrypt only
/// uses a password's first [`MAX_PASSWORD_BYTES`], a longer password is checked by those, so
/// hashes made elsewhere from long passwords still verify.
///
/// ```no_run
/// # async fn example(stored: String) {
/// if laravel::hash::check("correct horse battery staple", &stored).await {
///     // Log the user in...
/// }
/// # }
/// ```
///
/// # Panics
///
/// Panics without a Tokio runtime.
pub async fn check(password: &str, hash: impl AsRef<str>) -> bool {
    let hash = hash.as_ref();

    if !is_bcrypt(hash) {
        return false;
    }

    let (password, hash) = (password.to_owned(), hash.to_owned());

    tokio::task::spawn_blocking(move || bcrypt::verify(password, &hash).unwrap_or(false))
        .await
        .unwrap_or(false)
}

/// Whether a stored hash should be replaced, because it isn't a `$2y$` bcrypt hash with the
/// configured rounds. Hash the password again after checking it, and store the new hash.
///
/// ```no_run
/// # async fn example(password: &str, stored: laravel::hash::PasswordHash) -> laravel::Result<()> {
/// if laravel::hash::check(password, &stored).await && laravel::hash::needs_rehash(&stored) {
///     let rehashed = laravel::hash::make(password).await?;
///     // Store the new hash...
/// }
/// # Ok(()) }
/// ```
///
/// # Panics
///
/// Panics outside of the application: see [`Context`].
#[track_caller]
pub fn needs_rehash(hash: impl AsRef<str>) -> bool {
    let rounds = rounds("laravel::hash::needs_rehash()");

    cost(hash.as_ref()) != Some(rounds)
}

/// The configured rounds, from the current context.
#[track_caller]
fn rounds(helper: &str) -> u32 {
    Context::expect(helper).config().hashing.rounds
}

/// Whether a hash is in one of bcrypt's formats that verify alike.
fn is_bcrypt(hash: &str) -> bool {
    ["$2y$", "$2b$", "$2a$"].iter().any(|prefix| hash.starts_with(prefix))
}

/// The rounds of a well-formed `$2y$` hash.
fn cost(hash: &str) -> Option<u32> {
    if !hash.starts_with("$2y$") {
        return None;
    }

    HashParts::from_str(hash).ok().map(|parts| parts.get_cost())
}

/// A password over [`MAX_PASSWORD_BYTES`], which [`make`] refuses to hash.
///
/// Validate passwords' length before hashing them. A rule such as `max_length = 72` counts
/// characters, so a password of many multi-byte characters can still fail here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("The password may not be longer than 72 bytes.")]
pub struct PasswordTooLong;

/// A stored password hash, as a user's `password` column holds.
///
/// It formats as `PasswordHash([redacted])` in debug output and doesn't implement `Serialize`, so
/// a struct holding one can't put it in a JSON response or a log line by accident. With the
/// `database` feature, it binds and decodes as text.
///
/// ```
/// use laravel::hash::PasswordHash;
///
/// let hash = PasswordHash::from("$2y$12$L6Bc/AlTQHyd9liGgGEZyOFLPHNgyxeEPfgYfBCVxJ7JIlwxyVU3u");
///
/// assert_eq!(format!("{hash:?}"), "PasswordHash([redacted])");
/// assert!(hash.as_str().starts_with("$2y$12$"));
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct PasswordHash(String);

impl PasswordHash {
    /// The hash, as it's stored.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The hash, as an owned string.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Debug for PasswordHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PasswordHash([redacted])")
    }
}

impl AsRef<str> for PasswordHash {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<String> for PasswordHash {
    fn from(hash: String) -> Self {
        Self(hash)
    }
}

impl From<&str> for PasswordHash {
    fn from(hash: &str) -> Self {
        Self(hash.to_owned())
    }
}

impl From<PasswordHash> for String {
    fn from(hash: PasswordHash) -> Self {
        hash.0
    }
}

#[cfg(feature = "database")]
mod database;

#[cfg(test)]
mod tests;
