//! The rate limiter: counts attempts at something within a window of time, such as sign-ins per
//! account, in a [cache](crate::cache) store, so every server sharing the store shares the count.
//!
//! ```no_run
//! use laravel::rate_limiter;
//! use laravel::time::ToSpan;
//!
//! # async fn send_message() {}
//! # async fn example(user: u64) -> laravel::Result<()> {
//! let sent = rate_limiter::attempt(&format!("send-message:{user}"), 5, 1.minute(), || async {
//!     send_message().await;
//! })
//! .await?;
//!
//! if sent.is_none() {
//!     // Too many messages sent...
//! }
//! # Ok(()) }
//! ```
//!
//! The first hit at a key starts its window, and its count starts over once the window has passed.
//! Each hit is one atomic operation in the store, so concurrent requests are counted exactly.
//!
//! The limiter counts in the store `CACHE_LIMITER` names, or the default store. To limit
//! requests to routes, use the [`Throttle`](crate::http::middleware::Throttle) middleware with
//! limits from [`Limit`], optionally named with [`Limiters`].
//!
//! See [Rate limiting](https://github.com/laravel/omega-framework/blob/main/docs/rate-limiting.md).

mod limit;

use std::future::Future;
use std::time::Duration;

use jiff::ZonedArithmetic;

use crate::cache::{Hits, Repository};
use crate::clock::exact_duration;
use crate::error::Result;

pub use self::limit::{Limit, Limiters};

/// A rate limiter counting in one cache store. [`store`] returns one for a store by name, and
/// the module's functions use the store `CACHE_LIMITER` names, or the default store.
///
/// ```no_run
/// use laravel::time::ToSpan;
///
/// # async fn example() -> laravel::Result<()> {
/// let limiter = laravel::rate_limiter::store("redis")?;
///
/// if limiter.too_many_attempts("exports", 10).await? {
///     laravel::abort!(429);
/// }
/// limiter.hit("exports", 1.hour()).await?;
/// # Ok(()) }
/// ```
#[derive(Debug, Clone)]
pub struct RateLimiter {
    cache: Repository,
}

impl RateLimiter {
    /// A rate limiter counting in a cache store.
    #[must_use]
    pub const fn new(cache: Repository) -> Self {
        Self { cache }
    }

    /// Count an attempt at `key` and, unless that makes more than `max` within the window, run
    /// `callback` and return its result. `None` means the callback didn't run. The attempt is
    /// counted before the callback runs, so concurrent callers never run it more than `max`
    /// times in a window.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written, or the value at the key isn't an integer.
    pub async fn attempt<T, F, Fut>(
        &self,
        key: &str,
        max: u64,
        decay: impl Into<ZonedArithmetic>,
        callback: F,
    ) -> Result<Option<T>>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        if self.hit(key, decay).await? > max {
            return Ok(None);
        }

        Ok(Some(callback().await))
    }

    /// Count an attempt at `key`, and return the attempts in its window, this one included. The
    /// first attempt starts a window that lasts for `decay`.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written, or the value at the key isn't an integer.
    pub async fn hit(&self, key: &str, decay: impl Into<ZonedArithmetic>) -> Result<u64> {
        self.increment(key, decay, 1).await
    }

    /// Count `amount` attempts at `key` at once, and return the attempts in its window. The first
    /// attempt starts a window that lasts for `decay`.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written, the value at the key isn't an integer, or the
    /// count overflows.
    pub async fn increment(&self, key: &str, decay: impl Into<ZonedArithmetic>, amount: u64) -> Result<u64> {
        let amount = i64::try_from(amount).unwrap_or(i64::MAX);

        Ok(self.count(key, amount, exact_duration(decay)).await?.count)
    }

    /// Take `amount` attempts back from `key`, such as for work that didn't happen after all, and
    /// return the attempts left in its window, never below zero.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written, the value at the key isn't an integer, or the
    /// count overflows.
    pub async fn decrement(&self, key: &str, decay: impl Into<ZonedArithmetic>, amount: u64) -> Result<u64> {
        let amount = i64::try_from(amount).map_or(i64::MIN, |amount| -amount);

        Ok(self.count(key, amount, exact_duration(decay)).await?.count)
    }

    pub(crate) async fn count(&self, key: &str, amount: i64, decay: Duration) -> Result<Hits> {
        self.cache.hit(key, amount, decay).await
    }

    pub(crate) async fn window(&self, key: &str) -> Result<Option<Hits>> {
        self.cache.hits(key).await
    }

    /// The attempts counted at `key` in its current window, or zero.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read, or the value at the key isn't an integer.
    pub async fn attempts(&self, key: &str) -> Result<u64> {
        Ok(self.cache.hits(key).await?.map_or(0, |hits| hits.count))
    }

    /// Whether `key` has had `max` attempts or more in its current window.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read, or the value at the key isn't an integer.
    pub async fn too_many_attempts(&self, key: &str, max: u64) -> Result<bool> {
        Ok(self.attempts(key).await? >= max)
    }

    /// The attempts `key` has left before `max` in its current window.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read, or the value at the key isn't an integer.
    pub async fn remaining(&self, key: &str, max: u64) -> Result<u64> {
        Ok(max.saturating_sub(self.attempts(key).await?))
    }

    /// How long until the attempts at `key` start over, or zero when it has none.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read, or the value at the key isn't an integer.
    pub async fn available_in(&self, key: &str) -> Result<Duration> {
        Ok(self
            .cache
            .hits(key)
            .await?
            .map_or(Duration::ZERO, |hits| hits.resets_in))
    }

    /// Forget the attempts at `key`, keeping when its window ends in stores that keep it apart.
    /// Use [`clear`](Self::clear) to forget both.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    pub async fn reset_attempts(&self, key: &str) -> Result<()> {
        self.cache.forget(key).await?;

        Ok(())
    }

    /// Forget the attempts at `key`, such as after a successful sign-in.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    pub async fn clear(&self, key: &str) -> Result<()> {
        self.cache.clear_hits(key).await
    }
}

/// A rate limiter counting in a cache store by name.
///
/// # Errors
///
/// Fails when no store has the name, or its configuration is invalid.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn store(name: &str) -> Result<RateLimiter> {
    Ok(RateLimiter::new(crate::cache::store(name)?))
}

/// The rate limiter counting in the store `CACHE_LIMITER` names, or the default store.
#[track_caller]
pub(crate) fn limiter() -> Result<RateLimiter> {
    let cache = crate::cache::manager();
    let repository = match &crate::config().cache.limiter {
        Some(name) => cache.store(name)?,
        None => cache.default_store()?,
    };

    Ok(RateLimiter::new(repository))
}

/// Count an attempt and run `callback` unless there were too many. See [`RateLimiter::attempt`].
///
/// # Errors
///
/// Fails when the store can't be written, or the value at the key isn't an integer.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn attempt<T, F, Fut>(
    key: &str,
    max: u64,
    decay: impl Into<ZonedArithmetic>,
    callback: F,
) -> Result<Option<T>>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = T>,
{
    limiter()?.attempt(key, max, decay, callback).await
}

/// Count an attempt at a key. See [`RateLimiter::hit`].
///
/// ```no_run
/// use laravel::rate_limiter;
/// use laravel::time::ToSpan;
///
/// # async fn example(email: &str) -> laravel::Result<()> {
/// let key = format!("sign-in:{email}");
///
/// if rate_limiter::too_many_attempts(&key, 5).await? {
///     let seconds = rate_limiter::available_in(&key).await?.as_secs();
///     return Err(laravel::abort_with(429, format!("Try again in {seconds} seconds.")));
/// }
///
/// rate_limiter::hit(&key, 1.minute()).await?;
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// Fails when the store can't be written, or the value at the key isn't an integer.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn hit(key: &str, decay: impl Into<ZonedArithmetic>) -> Result<u64> {
    limiter()?.hit(key, decay).await
}

/// Count several attempts at a key at once. See [`RateLimiter::increment`].
///
/// # Errors
///
/// Fails when the store can't be written, the value at the key isn't an integer, or the count
/// overflows.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn increment(key: &str, decay: impl Into<ZonedArithmetic>, amount: u64) -> Result<u64> {
    limiter()?.increment(key, decay, amount).await
}

/// Take attempts back from a key. See [`RateLimiter::decrement`].
///
/// # Errors
///
/// Fails when the store can't be written, the value at the key isn't an integer, or the count
/// overflows.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn decrement(key: &str, decay: impl Into<ZonedArithmetic>, amount: u64) -> Result<u64> {
    limiter()?.decrement(key, decay, amount).await
}

/// Forget a key's attempts, but not when its window ends. See [`RateLimiter::reset_attempts`].
///
/// # Errors
///
/// Fails when the store can't be written.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn reset_attempts(key: &str) -> Result<()> {
    limiter()?.reset_attempts(key).await
}

/// The attempts counted at a key. See [`RateLimiter::attempts`].
///
/// # Errors
///
/// Fails when the store can't be read, or the value at the key isn't an integer.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn attempts(key: &str) -> Result<u64> {
    limiter()?.attempts(key).await
}

/// Whether a key has had `max` attempts or more. See [`RateLimiter::too_many_attempts`].
///
/// # Errors
///
/// Fails when the store can't be read, or the value at the key isn't an integer.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn too_many_attempts(key: &str, max: u64) -> Result<bool> {
    limiter()?.too_many_attempts(key, max).await
}

/// The attempts a key has left before `max`. See [`RateLimiter::remaining`].
///
/// # Errors
///
/// Fails when the store can't be read, or the value at the key isn't an integer.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn remaining(key: &str, max: u64) -> Result<u64> {
    limiter()?.remaining(key, max).await
}

/// How long until a key's attempts start over. See [`RateLimiter::available_in`].
///
/// # Errors
///
/// Fails when the store can't be read, or the value at the key isn't an integer.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn available_in(key: &str) -> Result<Duration> {
    limiter()?.available_in(key).await
}

/// Forget a key's attempts. See [`RateLimiter::clear`].
///
/// # Errors
///
/// Fails when the store can't be written.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn clear(key: &str) -> Result<()> {
    limiter()?.clear(key).await
}
