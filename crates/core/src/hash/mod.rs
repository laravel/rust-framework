//! `laravel::hash`, which the `laravel-rust` package documents.

use std::fmt;
use std::ops::RangeInclusive;
use std::str::FromStr;

use argon2::{
    ARGON2ID_IDENT, Algorithm, Argon2, Params as Argon2Params, PasswordHash as PhcHash, PasswordHasher as _,
    PasswordVerifier as _, Version as Argon2Version,
};
use bcrypt::{HashParts, Version as BcryptVersion};

use crate::config::hashing::{Argon, Driver, Hashing};
use crate::context::{Context, Internals};
use crate::error::Error;

/// The rounds bcrypt accepts.
const ROUNDS: RangeInclusive<u32> = 4..=31;

/// The rounds, if bcrypt accepts them.
///
/// # Errors
///
/// Fails with a message that gives the accepted range.
pub fn valid_rounds(rounds: u32) -> Result<u32, String> {
    if ROUNDS.contains(&rounds) {
        Ok(rounds)
    } else {
        Err(format!(
            "bcrypt's rounds must be between {} and {}, not {rounds}",
            ROUNDS.start(),
            ROUNDS.end()
        ))
    }
}

/// Validates the Argon2id memory cost in KiB (`ARGON_MEMORY`).
///
/// # Errors
///
/// Fails when `memory` is below Argon2's minimum (`8` KiB).
pub fn valid_argon_memory(memory: u32) -> Result<u32, String> {
    if memory >= Argon2Params::MIN_M_COST {
        Ok(memory)
    } else {
        Err(format!(
            "Argon2id's memory must be at least {} KiB, not {memory}",
            Argon2Params::MIN_M_COST
        ))
    }
}

/// Validates the Argon2id iteration count (`ARGON_TIME`).
///
/// # Errors
///
/// Fails when `time` is below Argon2's minimum (`1`).
pub fn valid_argon_time(time: u32) -> Result<u32, String> {
    if time >= Argon2Params::MIN_T_COST {
        Ok(time)
    } else {
        Err(format!(
            "Argon2id's time must be at least {}, not {time}",
            Argon2Params::MIN_T_COST
        ))
    }
}

/// Validates the Argon2id parallelism degree (`ARGON_THREADS`).
///
/// # Errors
///
/// Fails when `threads` is outside Argon2's accepted range (`1..=16_777_215`).
pub fn valid_argon_threads(threads: u32) -> Result<u32, String> {
    if (Argon2Params::MIN_P_COST..=Argon2Params::MAX_P_COST).contains(&threads) {
        Ok(threads)
    } else {
        Err(format!(
            "Argon2id's threads must be between {} and {}, not {threads}",
            Argon2Params::MIN_P_COST,
            Argon2Params::MAX_P_COST
        ))
    }
}

/// Validates the full hashing configuration at application startup.
///
/// # Errors
///
/// Fails when bcrypt's rounds or Argon2id's parameters are outside their accepted ranges.
pub fn validate(config: &Hashing) -> Result<(), String> {
    valid_rounds(config.rounds)?;
    valid_argon(config.argon)?;

    Ok(())
}

fn valid_argon(config: Argon) -> Result<Argon2Params, String> {
    valid_argon_memory(config.memory)?;
    valid_argon_time(config.time)?;
    valid_argon_threads(config.threads)?;

    let min_memory = config.threads * 8;
    if config.memory < min_memory {
        return Err(format!(
            "Argon2id's memory must be at least 8 * threads ({min_memory} KiB), not {} KiB",
            config.memory
        ));
    }

    Argon2Params::new(config.memory, config.time, config.threads, None)
        .map_err(|error| format!("Argon2id's parameters are invalid: {error}"))
}

/// The most bytes of a password bcrypt uses.
pub const MAX_PASSWORD_BYTES: usize = 72;

/// Internal marker name used when deserializing [`Password`] so the validation deserializer can
/// record password paths and enforce [`MAX_PASSWORD_BYTES`] when using bcrypt.
pub const PASSWORD_NEWTYPE: &str = "__laravel_password";

/// Returns the maximum password length in bytes for the configured driver, or `None` when the
/// driver has no 72-byte limit (such as Argon2id). Outside an application context, falls back to
/// the default driver's limit ([`MAX_PASSWORD_BYTES`]).
#[must_use]
pub fn max_password_bytes() -> Option<usize> {
    let driver = Context::current()
        .map(|context| context.config().hashing.driver)
        .unwrap_or_default();

    match driver {
        Driver::Bcrypt => Some(MAX_PASSWORD_BYTES),
        Driver::Argon2id => None,
    }
}

/// Hashes a password with the configured driver and cost parameters, returning the hash to store.
///
/// With the default `bcrypt` driver, returns a `$2y$` hash. With the `argon2id` driver, returns an
/// `$argon2id$` PHC string. The hashing runs on Tokio's blocking pool.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// let hash = laravel::hash::make("correct horse battery staple").await?;
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// With the `bcrypt` driver, fails with a `422` [`PasswordTooLong`] error when the password is
/// longer than [`MAX_PASSWORD_BYTES`], because bcrypt would otherwise cut it short. The `argon2id`
/// driver accepts passwords of any length. Fails with a `500` when hashing can't run.
///
/// # Panics
///
/// Panics outside of the application, as described for [`Context`], and without a Tokio runtime.
pub async fn make(password: impl AsRef<str>) -> crate::Result<PasswordHash> {
    let config = hashing("laravel::hash::make()");
    let password = password.as_ref();

    match config.driver {
        Driver::Bcrypt => {
            if password.len() > MAX_PASSWORD_BYTES {
                return Err(Error::new(422, PasswordTooLong));
            }

            let rounds = config.rounds;
            let password = password.to_owned();
            let parts = tokio::task::spawn_blocking(move || bcrypt::hash_with_result(password, rounds)).await??;

            Ok(PasswordHash(parts.format_for_version(BcryptVersion::TwoY)))
        }
        Driver::Argon2id => {
            let params = valid_argon(config.argon).map_err(crate::error::fail)?;
            let password = password.to_owned();
            let hash = tokio::task::spawn_blocking(move || hash_argon2id(&password, params))
                .await?
                .map_err(|error| crate::error::fail(format!("Argon2id hashing failed: {error}")))?;

            Ok(PasswordHash(hash))
        }
    }
}

/// Returns whether a password matches a stored hash.
///
/// The check runs on Tokio's blocking pool and inspects the hash prefix to verify both bcrypt
/// (`$2y$`, `$2b$`, `$2a$`) and Argon2id (`$argon2id$`) hashes regardless of which driver is
/// currently configured. An empty hash, a malformed hash, or a hash from another algorithm never
/// matches.
///
/// Bcrypt uses only the first [`MAX_PASSWORD_BYTES`] of a password, so `check` compares only those
/// bytes when verifying a bcrypt hash. Hashes that other applications made from long passwords
/// still verify. Argon2id verifies the full password.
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
pub async fn check(password: impl AsRef<str>, hash: impl AsRef<str>) -> bool {
    let hash = hash.as_ref();

    if is_bcrypt(hash) {
        let (password, hash) = (password.as_ref().to_owned(), hash.to_owned());

        return tokio::task::spawn_blocking(move || bcrypt::verify(password, &hash).unwrap_or(false))
            .await
            .unwrap_or(false);
    }

    if is_argon2id(hash) {
        let (password, hash) = (password.as_ref().to_owned(), hash.to_owned());

        return tokio::task::spawn_blocking(move || verify_argon2id(&password, &hash))
            .await
            .unwrap_or(false);
    }

    false
}

/// Returns whether a stored hash should be replaced.
///
/// Returns `true` when the hash uses a different algorithm or different cost parameters than the
/// current configuration (for example, a bcrypt hash when `HASH_DRIVER=argon2id`, a `$2b$` hash
/// instead of `$2y$`, or an Argon2id hash with different memory, time, or thread settings). After
/// [`check`] accepts the password, hash the password again with [`make`] and store the new hash.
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
/// Panics outside of the application, as described for [`Context`].
#[track_caller]
pub fn needs_rehash(hash: impl AsRef<str>) -> bool {
    let config = hashing("laravel::hash::needs_rehash()");

    needs_rehash_for(hash.as_ref(), &config)
}

/// Whether `hash` needs rehashing and `password` can be safely rehashed with the configured
/// driver.
///
/// For bcrypt, skips rehashing passwords longer than [`MAX_PASSWORD_BYTES`]. For Argon2id, skips
/// upgrading a legacy bcrypt hash when the submitted password is longer than
/// [`MAX_PASSWORD_BYTES`], because bcrypt only verified the first 72 bytes.
#[track_caller]
pub fn can_rehash(password: &str, hash: impl AsRef<str>) -> bool {
    let hash = hash.as_ref();
    let config = hashing("laravel::hash::can_rehash()");

    if !needs_rehash_for(hash, &config) {
        return false;
    }

    match config.driver {
        Driver::Bcrypt => password.len() <= MAX_PASSWORD_BYTES,
        Driver::Argon2id => !is_bcrypt(hash) || password.len() <= MAX_PASSWORD_BYTES,
    }
}

/// Whether a login's password matches the account's hash, if the account exists. It takes at least
/// as long as hashing with the configured driver and cost parameters, so a failed login takes as
/// long whether the account is missing, has no usable hash, or has a hash with weaker parameters.
pub async fn check_login(password: &str, hash: Option<&PasswordHash>) -> bool {
    let Some(hash) = hash.filter(|hash| is_supported(hash.as_str())) else {
        waste_time(password).await;
        return false;
    };

    if !needs_rehash(hash) {
        return check(password, hash).await;
    }

    tokio::join!(check(password, hash), waste_time(password)).0
}

/// Spend the time a [`check`] with the configured driver and cost takes, without a hash to check
/// against.
async fn waste_time(password: &str) {
    let config = hashing("laravel::auth");

    match config.driver {
        Driver::Bcrypt => {
            let rounds = config.rounds;
            let password = password.as_bytes()[..password.len().min(MAX_PASSWORD_BYTES)].to_vec();

            let _ = tokio::task::spawn_blocking(move || bcrypt::hash(password, rounds)).await;
        }
        Driver::Argon2id => {
            let Ok(params) = valid_argon(config.argon) else {
                return;
            };
            let password = password.to_owned();

            let _ = tokio::task::spawn_blocking(move || hash_argon2id(&password, params)).await;
        }
    }
}

#[track_caller]
fn hashing(helper: &str) -> Hashing {
    Context::expect(helper).config().hashing.clone()
}

fn needs_rehash_for(hash: &str, config: &Hashing) -> bool {
    match config.driver {
        Driver::Bcrypt => bcrypt_cost(hash) != Some(config.rounds),
        Driver::Argon2id => !argon2id_matches(hash, config.argon),
    }
}

fn is_supported(hash: &str) -> bool {
    is_bcrypt(hash) || is_argon2id(hash)
}

fn is_bcrypt(hash: &str) -> bool {
    ["$2y$", "$2b$", "$2a$"].iter().any(|prefix| hash.starts_with(prefix))
}

fn is_argon2id(hash: &str) -> bool {
    hash.starts_with("$argon2id$")
}

fn bcrypt_cost(hash: &str) -> Option<u32> {
    if !hash.starts_with("$2y$") {
        return None;
    }

    HashParts::from_str(hash).ok().map(|parts| parts.get_cost())
}

fn hash_argon2id(password: &str, params: Argon2Params) -> Result<String, argon2::password_hash::Error> {
    Argon2::new(Algorithm::Argon2id, Argon2Version::V0x13, params)
        .hash_password(password.as_bytes())
        .map(|hash| hash.to_string())
}

fn verify_argon2id(password: &str, hash: &str) -> bool {
    let Ok(parsed) = PhcHash::new(hash) else {
        return false;
    };
    if parsed.algorithm != ARGON2ID_IDENT {
        return false;
    }

    Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok()
}

fn argon2id_matches(hash: &str, expected: Argon) -> bool {
    if !is_argon2id(hash) {
        return false;
    }

    let Ok(parsed) = PhcHash::new(hash) else {
        return false;
    };
    if parsed.algorithm != ARGON2ID_IDENT || parsed.version != Some(u32::from(Argon2Version::V0x13)) {
        return false;
    }
    if parsed.salt.is_none()
        || parsed
            .hash
            .as_ref()
            .is_none_or(|output| output.len() != Argon2Params::DEFAULT_OUTPUT_LEN)
    {
        return false;
    }

    let Ok(params) = Argon2Params::try_from(&parsed) else {
        return false;
    };

    params.m_cost() == expected.memory
        && params.t_cost() == expected.time
        && params.p_cost() == expected.threads
        && params.keyid().is_empty()
        && params.data().is_empty()
}

/// The error for a password longer than [`MAX_PASSWORD_BYTES`], which [`make`] refuses to hash
/// when using the `bcrypt` driver.
///
/// Declare form fields as [`Password`], so that a password this long fails validation instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("The password may not be longer than 72 bytes.")]
pub struct PasswordTooLong;

/// A stored password hash, such as the value of a user's `password` column.
///
/// The debug output is `PasswordHash([redacted])`, and the type doesn't implement `Serialize`, so a
/// struct that holds a hash can't put it in a JSON response or a log line by accident. With the
/// `database` feature, a `PasswordHash` binds and decodes as text.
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
pub struct PasswordHash(#[doc(hidden)] pub String);

impl PasswordHash {
    /// Returns the hash as it's stored.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the hash as an owned string.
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

/// A plain-text password from a form, such as a login or sign-up form's `password` field.
///
/// A `Password` deserializes from a string. The debug output is `Password([redacted])`, and the
/// type implements neither `Serialize` nor `Display`, so a form struct that holds one can't write
/// the password to a log line or a response by accident. Pass it straight to [`make`] or
/// [`check`].
///
/// In a struct that derives `Validate`, a `Password` field enforces [`MAX_PASSWORD_BYTES`] when
/// using the `bcrypt` driver, failing validation with a message on the field when a password is too
/// long to hash. With the `argon2id` driver, passwords of any length are accepted.
///
/// ```
/// use laravel::hash::Password;
///
/// #[derive(Debug, serde::Deserialize)]
/// struct Login {
///     email: String,
///     password: Password,
/// }
///
/// # fn main() -> Result<(), serde_json::Error> {
/// let login: Login = serde_json::from_str(r#"{"email": "taylor@example.com", "password": "secret"}"#)?;
///
/// assert_eq!(login.password.as_str(), "secret");
/// assert!(!format!("{login:?}").contains("secret"));
/// # Ok(())
/// # }
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct Password(String);

impl<'de> serde::Deserialize<'de> for Password {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PasswordVisitor;

        impl<'de> serde::de::Visitor<'de> for PasswordVisitor {
            type Value = Password;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a password string")
            }

            fn visit_newtype_struct<D: serde::Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                <String as serde::Deserialize>::deserialize(deserializer).map(Password)
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(Password(value.to_owned()))
            }

            fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Self::Value, E> {
                Ok(Password(value))
            }
        }

        deserializer.deserialize_newtype_struct(PASSWORD_NEWTYPE, PasswordVisitor)
    }
}

impl Password {
    /// Returns the password as it was submitted.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password([redacted])")
    }
}

impl AsRef<str> for Password {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<String> for Password {
    fn from(password: String) -> Self {
        Self(password)
    }
}

impl From<&str> for Password {
    fn from(password: &str) -> Self {
        Self(password.to_owned())
    }
}

#[cfg(feature = "database")]
crate::__sqlx_text_newtype!(PasswordHash);

#[cfg(test)]
mod tests;
