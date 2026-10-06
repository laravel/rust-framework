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
//! given, then starts over. To limit requests to a route, use the
//! [`Throttle`](crate::http::middleware::Throttle) middleware.
//!
//! See [Rate Limiting](https://github.com/laravel/omega-framework/blob/main/docs/rate-limiting.md).
//!
//! The helpers read and write the cache without a lock, as PHP Laravel
//! does, so requests at the same moment can slip a few over a limit.

use std::future::Future;
use std::time::{Duration, UNIX_EPOCH};

use crate::cache;
use crate::clock::system_now;
use crate::error::Result;

/// The key of the time a count's lockout ends, as a Unix timestamp.
fn timer(key: &str) -> String {
    format!("{key}:timer")
}

/// The application's time, in seconds since the Unix epoch.
pub(crate) fn unix_time() -> i64 {
    system_now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(i64::MAX))
}

/// Count one more attempt at a key, which stays counted for `decay` from
/// the first. Returns the attempts so far, this one included.
///
/// # Errors
///
/// Fails when the cache can't be read or written.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`](crate::context::Context).
pub async fn hit(key: &str, decay: Duration) -> Result<i64> {
    // Whole seconds, rounded up, so the timer and the count end together
    // and `available_in` is never zero while the count still holds.
    let decay = Duration::from_secs(decay.as_secs() + u64::from(decay.subsec_nanos() > 0));
    let available_at = unix_time().saturating_add(i64::try_from(decay.as_secs()).unwrap_or(i64::MAX));
    cache::add(&timer(key), &available_at, decay).await?;

    let added = cache::add(key, &0, decay).await?;
    let hits = cache::increment(key, 1).await?;

    // The counter expired between the add and the increment, so the
    // increment made a new one, which has no expiry: give it one.
    if !added && hits == 1 {
        cache::put(key, &1, decay).await?;
    }

    Ok(hits)
}

/// The attempts counted at a key, or `0`.
///
/// # Errors
///
/// Fails when the cache can't be read.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`](crate::context::Context).
pub async fn attempts(key: &str) -> Result<i64> {
    Ok(cache::get::<i64>(key).await?.unwrap_or(0))
}

/// Whether a key has had `max` attempts or more, within its decay time.
///
/// # Errors
///
/// Fails when the cache can't be read or written.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`](crate::context::Context).
pub async fn too_many_attempts(key: &str, max: i64) -> Result<bool> {
    if attempts(key).await? < max {
        return Ok(false);
    }

    if cache::has(&timer(key)).await? {
        return Ok(true);
    }

    // The window ended but the count is still there: start it over.
    reset_attempts(key).await?;
    Ok(false)
}

/// The attempts a key has left before `max`, never below `0`.
///
/// # Errors
///
/// Fails when the cache can't be read.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`](crate::context::Context).
pub async fn remaining(key: &str, max: i64) -> Result<i64> {
    Ok(max.saturating_sub(attempts(key).await?).max(0))
}

/// How long until a key's attempts start over: whole seconds, `0` when
/// there are none.
///
/// # Errors
///
/// Fails when the cache can't be read.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`](crate::context::Context).
pub async fn available_in(key: &str) -> Result<Duration> {
    let available_at = cache::get::<i64>(&timer(key)).await?.unwrap_or(0);

    Ok(Duration::from_secs(
        u64::try_from(available_at.saturating_sub(unix_time())).unwrap_or(0),
    ))
}

/// Forget a key's attempts, but not when they start over: see [`clear`].
///
/// # Errors
///
/// Fails when the cache can't be written.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`](crate::context::Context).
pub async fn reset_attempts(key: &str) -> Result<bool> {
    cache::forget(key).await
}

/// Forget a key's attempts and its lockout, such as once someone signs in.
///
/// # Errors
///
/// Fails when the cache can't be written.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`](crate::context::Context).
pub async fn clear(key: &str) -> Result<()> {
    reset_attempts(key).await?;
    cache::forget(&timer(key)).await?;
    Ok(())
}

/// Run `callback` unless the key has had `max` attempts, and count one
/// more when it's done: `None` when it didn't run. A callback that panics
/// isn't counted. Return a `Result` from it to count failures too.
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
/// Fails when the cache can't be read or written.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`](crate::context::Context).
pub async fn attempt<T, F, Fut>(key: &str, max: i64, decay: Duration, callback: F) -> Result<Option<T>>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = T>,
{
    if too_many_attempts(key, max).await? {
        return Ok(None);
    }

    let result = callback().await;
    hit(key, decay).await?;

    Ok(Some(result))
}
