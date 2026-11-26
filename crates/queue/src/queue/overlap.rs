use std::fmt;
use std::time::Duration;

use jiff::ZonedDateTimeArithmetic;

use super::job::__Registration;
use super::{Attempt, Middleware, Next};
use crate::Result;
use crate::clock::exact_duration;
use crate::time::ExactDuration;

/// Job middleware that stops a job from running while another copy of it with the same `key` is
/// still running, on any worker. See [`WithoutOverlapping`].
///
/// ```
/// use laravel::queue::{IntoMiddleware, job, without_overlapping};
/// use laravel::time::ToSpan;
///
/// #[derive(laravel::queue::Queueable)]
/// struct ChargeInvoice { invoice_id: i64 }
///
/// #[job(retry_for = 1.hours())]
/// impl ChargeInvoice {
///     fn middleware(&self) -> impl IntoMiddleware {
///         without_overlapping(self.invoice_id).release_after(10.seconds())
///     }
///
///     async fn handle(self) -> laravel::Result<()> {
///         // Charge the invoice...
///
///         Ok(())
///     }
/// }
/// ```
pub fn without_overlapping(key: impl fmt::Display) -> WithoutOverlapping {
    WithoutOverlapping {
        key: key.to_string(),
        release_after: Duration::ZERO,
        expire_after: None,
    }
}

/// Job middleware that holds a [cache lock](crate::cache::Lock) while the rest of the job runs, from
/// [`without_overlapping`].
///
/// The lock's name is the job's name and the key, so jobs of different types don't block each
/// other with the same key. When another copy of the job holds the lock, the attempt doesn't run
/// and the job is released back to its queue, which counts toward its `tries`.
///
/// The lock is released when the rest of the job finishes, fails, panics, or runs past the job's
/// `timeout`. A worker that stops without releasing the lock, such as one that crashes, leaves it
/// held until it expires, which is after the job's `timeout` unless
/// [`expire_after`](Self::expire_after) sets another duration. The lock is kept in the default
/// cache store, so use a store that every worker shares, such as `database` or `redis`.
#[derive(Debug)]
#[must_use = "job middleware does nothing unless a job's `middleware` method returns it"]
pub struct WithoutOverlapping {
    key: String,
    release_after: Duration,
    expire_after: Option<Duration>,
}

impl WithoutOverlapping {
    /// Release an overlapping job with this delay before it's attempted again. By default, it's
    /// released without a delay.
    pub fn release_after(mut self, delay: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.release_after = exact_duration(delay);
        self
    }

    /// Let the lock expire after this long, in case the worker holding it stops without releasing
    /// it. Defaults to the job's `timeout`.
    pub fn expire_after(mut self, duration: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.expire_after = Some(exact_duration(duration));
        self
    }
}

impl Middleware for WithoutOverlapping {
    async fn handle(self, attempt: &Attempt, next: Next) -> Result<()> {
        let expire_after = match self.expire_after {
            Some(duration) => duration,
            None => __Registration::find(attempt.name())?.options().attempt_timeout(),
        };
        let name = format!("laravel-queue-overlap:{}:{}", attempt.name(), self.key);
        let ran = crate::cache::lock(&name, ExactDuration::from(expire_after))?
            .get(move || next.run())
            .await?;
        if ran.is_none() {
            attempt.release(ExactDuration::from(self.release_after));
        }

        Ok(())
    }
}
