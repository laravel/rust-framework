use std::fmt;
use std::time::Duration;

use super::{Attempt, Middleware, Next};
use jiff::ZonedDateTimeArithmetic;

use crate::Result;
use crate::clock::exact_duration;

/// Job middleware that stops a job from running while another attempt of it holds the same
/// [cache lock](crate::cache::lock).
///
/// Give the middleware a key, such as a user's ID, so that only the jobs for the same key wait for
/// each other. By default, an attempt that finds the lock taken is released back onto the queue
/// right away. The lock is released when the attempt ends, even when the job fails, panics, or
/// times out.
///
/// ```
/// use laravel::queue::{IntoMiddleware, Queueable, WithoutOverlapping, job};
/// use laravel::time::ToSpan;
///
/// #[derive(Queueable)]
/// pub struct UpdateCreditScore {
///     pub user_id: i64,
/// }
///
/// #[job]
/// impl UpdateCreditScore {
///     fn middleware(&self) -> impl IntoMiddleware {
///         WithoutOverlapping::new(self.user_id).release_after(10.seconds())
///     }
///
///     async fn handle(self) -> laravel::Result<()> {
///         Ok(())
///     }
/// }
/// ```
///
/// The lock is named `laravel-queue-overlap:{job}:{key}`, after the job's name and the key. Call
/// [`shared`](Self::shared) to drop the job's name, so that different jobs with the same key
/// wait for each other. The lock lives in the default cache store, so the store must support
/// locks, and must be shared between workers, as the `database` and `redis` stores are, for the
/// lock to cover jobs on more than one worker.
#[derive(Clone, Debug)]
#[must_use = "a middleware does nothing until a job's `middleware` method returns it"]
pub struct WithoutOverlapping {
    key: String,
    release_after: Option<Duration>,
    expire_after: Duration,
    prefix: String,
    shared: bool,
}

impl WithoutOverlapping {
    /// The lock's duration, unless [`expire_after`](Self::expire_after) sets another.
    ///
    /// A lock needs a duration, so a worker that dies while holding it doesn't keep the job from
    /// running forever.
    pub const DEFAULT_EXPIRATION: Duration = Duration::from_hours(24);

    /// A middleware that stops two attempts with the same `key` from running at once.
    ///
    /// Pass an empty key, as `WithoutOverlapping::new("")`, so that no two attempts of the job
    /// run at once.
    pub fn new(key: impl fmt::Display) -> Self {
        Self {
            key: key.to_string(),
            release_after: Some(Duration::ZERO),
            expire_after: Self::DEFAULT_EXPIRATION,
            prefix: "laravel-queue-overlap:".to_owned(),
            shared: false,
        }
    }

    /// Release an attempt that finds the lock taken back onto the queue after `delay`, instead of
    /// right away.
    ///
    /// The release counts toward the job's `tries`, as any other release does.
    pub fn release_after(mut self, delay: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.release_after = Some(exact_duration(delay));
        self
    }

    /// End an attempt that finds the lock taken without running the job or releasing it, so the
    /// job is removed from the queue.
    pub fn dont_release(mut self) -> Self {
        self.release_after = None;
        self
    }

    /// Hold the lock for at most `ttl`, instead of [`DEFAULT_EXPIRATION`](Self::DEFAULT_EXPIRATION).
    ///
    /// Choose a duration longer than the job takes, since another attempt may start once the lock
    /// expires.
    pub fn expire_after(mut self, ttl: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.expire_after = exact_duration(ttl);
        self
    }

    /// Start the lock's name with `prefix`, instead of `laravel-queue-overlap:`.
    pub fn with_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.prefix = prefix.into();
        self
    }

    /// Share the lock with every job that uses the same key, by leaving the job's name out of the
    /// lock's name.
    pub fn shared(mut self) -> Self {
        self.shared = true;
        self
    }

    /// The name of the lock this middleware takes for an attempt of the job named `job`.
    pub fn lock_name(&self, job: &str) -> String {
        if self.shared {
            format!("{}{}", self.prefix, self.key)
        } else {
            format!("{}{job}:{}", self.prefix, self.key)
        }
    }
}

impl Middleware for WithoutOverlapping {
    async fn handle(self, attempt: &Attempt, next: Next) -> Result<()> {
        let lock = crate::cache::lock(&self.lock_name(attempt.name()), self.expire_after)?;
        if lock.get(|| next.run()).await?.is_none()
            && let Some(delay) = self.release_after
        {
            attempt.release(delay);
        }

        Ok(())
    }
}
