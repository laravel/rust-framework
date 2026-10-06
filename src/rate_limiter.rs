//! The rate limiter: PHP Laravel's `RateLimiter`.
//!
//! Counts how often something happens within a time, such as sign-in
//! attempts per account, in the default [cache](crate::cache) store, so
//! the count is shared by every request the store is:
//!
//! ```no_run
//! use std::time::Duration;
//!
//! use laravel::rate_limiter;
//!
//! # async fn example(email: &str) -> laravel::Result<()> {
//! let key = format!("sign-in:{email}");
//!
//! if rate_limiter::too_many_attempts(&key, 5).await? {
//!     let seconds = rate_limiter::available_in(&key).await?.as_secs();
//!     return Err(laravel::abort_with(429, format!("Try again in {seconds} seconds.")));
//! }
//!
//! rate_limiter::hit(&key, Duration::from_secs(60)).await?;
//! # Ok(())
//! # }
//! ```
//!
//! The first hit starts the clock: the count lasts for the `decay` it was
//! given, then starts over. Each hit is one atomic store operation, so
//! requests at the same moment are counted exactly. To limit requests to a
//! route, use the [`Throttle`](crate::http::middleware::Throttle) middleware.
//!
//! See [Rate Limiting](https://github.com/laravel/omega-framework/blob/main/docs/rate-limiting.md).

use std::future::Future;
use std::time::Duration;

use crate::cache::{self, Hits};
use crate::error::Result;

/// Count one more attempt at a key, which stays counted for `decay` from
/// the first. Returns the attempts so far, this one included.
///
/// # Errors
///
/// Fails when the cache can't be written, or the value at the key isn't
/// an integer.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`](crate::context::Context).
pub async fn hit(key: &str, decay: Duration) -> Result<u64> {
    Ok(count(key, decay).await?.count)
}

/// Count one more attempt, and return the window it's in.
pub(crate) async fn count(key: &str, decay: Duration) -> Result<Hits> {
    cache::store_default("laravel::rate_limiter::hit()")
        .hit(key, decay)
        .await
}

/// The attempts counted at a key, within its decay time.
async fn hits(key: &str) -> Result<Option<Hits>> {
    cache::store_default("laravel::rate_limiter").hits(key).await
}

/// The attempts counted at a key, or `0`.
///
/// # Errors
///
/// Fails when the cache can't be read, or the value at the key isn't an
/// integer.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`](crate::context::Context).
pub async fn attempts(key: &str) -> Result<u64> {
    Ok(hits(key).await?.map_or(0, |hits| hits.count))
}

/// Whether a key has had `max` attempts or more, within its decay time.
///
/// # Errors
///
/// Fails when the cache can't be read, or the value at the key isn't an
/// integer.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`](crate::context::Context).
pub async fn too_many_attempts(key: &str, max: u64) -> Result<bool> {
    Ok(attempts(key).await? >= max)
}

/// The attempts a key has left before `max`, never below `0`.
///
/// # Errors
///
/// Fails when the cache can't be read, or the value at the key isn't an
/// integer.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`](crate::context::Context).
pub async fn remaining(key: &str, max: u64) -> Result<u64> {
    Ok(max.saturating_sub(attempts(key).await?))
}

/// How long until a key's attempts start over, or zero when there are none.
///
/// # Errors
///
/// Fails when the cache can't be read, or the value at the key isn't an
/// integer.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`](crate::context::Context).
pub async fn available_in(key: &str) -> Result<Duration> {
    Ok(hits(key).await?.map_or(Duration::ZERO, |hits| hits.resets_in))
}

/// Forget a key's attempts, such as once someone signs in.
///
/// # Errors
///
/// Fails when the cache can't be written.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`](crate::context::Context).
pub async fn clear(key: &str) -> Result<()> {
    cache::forget(key).await?;
    Ok(())
}

/// Count one more attempt at a key and, unless that's more than `max`,
/// run `callback`: `None` when it didn't run. The attempt is counted first,
/// atomically, so concurrent callers can't run it more than `max` times.
///
/// ```no_run
/// use std::time::Duration;
///
/// use laravel::rate_limiter;
///
/// # async fn send_reminder() {}
/// # async fn example(user: u64) -> laravel::Result<()> {
/// let sent = rate_limiter::attempt(&format!("reminder:{user}"), 1, Duration::from_secs(3600), || async {
///     send_reminder().await;
/// })
/// .await?;
///
/// if sent.is_none() {
///     // Already sent within the hour.
/// }
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Fails when the cache can't be written, or the value at the key isn't
/// an integer.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`](crate::context::Context).
pub async fn attempt<T, F, Fut>(key: &str, max: u64, decay: Duration, callback: F) -> Result<Option<T>>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = T>,
{
    if hit(key, decay).await? > max {
        return Ok(None);
    }

    Ok(Some(callback().await))
}
