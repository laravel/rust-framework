use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use jiff::ZonedDateTimeArithmetic;

use super::{Attempt, JobId, Middleware, Next};
use crate::clock::exact_duration;
use crate::rate_limit::{self, Limit};
use crate::{Error, Result};

/// Job middleware that stops running a job once it has failed too often, so a job that calls a
/// service which is down doesn't use up its tries while the service recovers.
///
/// An attempt that ends in an error is released back onto the queue rather than failed, and the
/// error is counted. Once `max` errors were counted within the span, further attempts are
/// released without running the job until the [rate limiter](crate::rate_limit) allows another.
/// An attempt that succeeds clears the count.
///
/// ```
/// use laravel::queue::{IntoMiddleware, Queueable, ThrottlesExceptions, job};
/// use laravel::time::ToSpan;
///
/// #[derive(Queueable)]
/// pub struct SyncInventory {
///     pub warehouse_id: i64,
/// }
///
/// #[job(retry_for = 1.hours())]
/// impl SyncInventory {
///     fn middleware(&self) -> impl IntoMiddleware {
///         ThrottlesExceptions::new(10, 10.minutes()).backoff(1.minutes())
///     }
///
///     async fn handle(self) -> laravel::Result<()> {
///         Ok(())
///     }
/// }
/// ```
///
/// Every release counts toward the job's `tries`, as any other release does, so give the job a
/// `retry_for` window or enough tries to outlast the span.
///
/// The count is a rate limit of `max` errors within the span: it gives back one error every
/// `span / max`, rather than all of them when the span ends. It is kept under the job's name, so
/// every job of one type shares it, unless [`by`](Self::by) or [`by_job`](Self::by_job) says
/// otherwise. The count lives in the default cache store, which must be shared between workers,
/// as the `database` and `redis` stores are, to throttle a job on more than one worker.
#[derive(Clone)]
#[must_use = "a middleware does nothing until a job's `middleware` method returns it"]
pub struct ThrottlesExceptions {
    limit: Limit,
    backoff: Duration,
    key: Option<String>,
    by_job: bool,
    prefix: String,
    when: Option<Matches>,
    report: Option<Matches>,
    delete_when: Vec<Matches>,
    fail_when: Vec<Matches>,
}

/// Says whether an error is one a middleware's rule applies to.
type Matches = Arc<dyn Fn(&Error) -> bool + Send + Sync>;

impl ThrottlesExceptions {
    /// How long a throttled attempt waits past the moment the rate limiter allows another, so
    /// the released job doesn't come back a moment too early.
    const MARGIN: Duration = Duration::from_secs(3);

    /// A middleware that throttles a job after `max` errors within `span`.
    ///
    /// # Panics
    ///
    /// Panics when `max` is zero, or the span is shorter than a millisecond.
    #[track_caller]
    pub fn new(max: u32, span: impl Into<ZonedDateTimeArithmetic>) -> Self {
        Self {
            limit: Limit::per(max, span),
            backoff: Duration::ZERO,
            key: None,
            by_job: false,
            prefix: "laravel_throttles_exceptions:".to_owned(),
            when: None,
            report: None,
            delete_when: Vec::new(),
            fail_when: Vec::new(),
        }
    }

    /// Release an attempt that ended in an error back onto the queue after `delay`, instead of
    /// right away.
    pub fn backoff(mut self, delay: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.backoff = exact_duration(delay);
        self
    }

    /// Count the errors under `key`, such as the name of the service the job calls, so that
    /// every job that gives the same key shares one count.
    ///
    /// Each distinct key takes an entry in the cache for up to the span. Bound or scope a key
    /// that comes from outside your application, such as a hostname from a request.
    ///
    /// A key given here is used even when [`by_job`](Self::by_job) is called too.
    pub fn by(mut self, key: impl fmt::Display) -> Self {
        self.key = Some(key.to_string());
        self
    }

    /// Count each queued job's errors on their own, rather than with the other jobs of its type.
    pub fn by_job(mut self) -> Self {
        self.by_job = true;
        self
    }

    /// Start the count's key with `prefix`, instead of `laravel_throttles_exceptions:`.
    pub fn with_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.prefix = prefix.into();
        self
    }

    /// Throttle only the errors `throttled` returns `true` for. Any other error fails the
    /// attempt, as it would without the middleware, and isn't counted.
    pub fn when(mut self, throttled: impl Fn(&Error) -> bool + Send + Sync + 'static) -> Self {
        self.when = Some(Arc::new(throttled));
        self
    }

    /// [Report](crate::report) every error that releases or deletes the job. By default those
    /// errors aren't reported.
    pub fn report(self) -> Self {
        self.report_when(|_| true)
    }

    /// [Report](crate::report) the errors that release or delete the job and that `reported`
    /// returns `true` for.
    ///
    /// An error that [`fail_when`](Self::fail_when) fails isn't reported here, since the worker
    /// reports a job once, when it fails for good.
    pub fn report_when(mut self, reported: impl Fn(&Error) -> bool + Send + Sync + 'static) -> Self {
        self.report = Some(Arc::new(reported));
        self
    }

    /// Delete the job, without counting the error or running the job again, when `deleted`
    /// returns `true` for the error. Call it again to add another rule.
    ///
    /// ```
    /// # use laravel::queue::ThrottlesExceptions;
    /// # use laravel::time::ToSpan;
    /// # #[derive(Debug, thiserror::Error)]
    /// # #[error("the customer was deleted")]
    /// # struct CustomerDeleted;
    /// ThrottlesExceptions::new(10, 10.minutes()).delete_when(|error| error.is::<CustomerDeleted>());
    /// ```
    pub fn delete_when(mut self, deleted: impl Fn(&Error) -> bool + Send + Sync + 'static) -> Self {
        self.delete_when.push(Arc::new(deleted));
        self
    }

    /// Fail the job for good, without counting the error or retrying the job, when `failed`
    /// returns `true` for the error. Call it again to add another rule.
    ///
    /// An error that [`delete_when`](Self::delete_when) matches deletes the job instead.
    pub fn fail_when(mut self, failed: impl Fn(&Error) -> bool + Send + Sync + 'static) -> Self {
        self.fail_when.push(Arc::new(failed));
        self
    }

    /// The rate limit's key for a job. Each kind of key has a segment of its own, so a key the
    /// application gives can't land on the count of a job with that name.
    fn key(&self, name: &str, id: JobId) -> String {
        match &self.key {
            Some(key) => format!("{}key:{key}", self.prefix),
            None if self.by_job => format!("{}job:{id}", self.prefix),
            None => format!("{}name:{name}", self.prefix),
        }
    }
}

impl fmt::Debug for ThrottlesExceptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThrottlesExceptions")
            .field("limit", &self.limit)
            .field("backoff", &self.backoff)
            .field("key", &self.key)
            .field("by_job", &self.by_job)
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}

impl Middleware for ThrottlesExceptions {
    async fn handle(self, attempt: &Attempt, next: Next) -> Result<()> {
        let key = self.key(attempt.name(), attempt.id());
        if let Err(too_many) = rate_limit::check(&key, self.limit).await? {
            attempt.release(whole_seconds(too_many.retry_after().into()) + Self::MARGIN);
            return Ok(());
        }

        let Err(error) = next.run().await else {
            // The job has done its work, and an error here would make the worker run it again...
            if let Err(unavailable) = rate_limit::clear(&key).await {
                crate::report(unavailable);
            }
            return Ok(());
        };
        if self.when.as_ref().is_some_and(|throttled| !throttled(&error)) {
            return Err(error);
        }

        let matches = |rules: &[Matches]| rules.iter().any(|rule| rule(&error));
        let delete = matches(&self.delete_when);
        if !delete && matches(&self.fail_when) {
            // The worker reports a job once, when it fails for good, so the error isn't reported here...
            attempt.fail(error);
            return Ok(());
        }
        let report = || {
            if self.report.as_ref().is_some_and(|reported| reported(&error)) {
                crate::report(error.clone());
            }
        };
        if delete {
            report();
            attempt.delete();
            return Ok(());
        }

        // An error that can't be counted fails the attempt with the job's own error, which the
        // worker reports if the job then fails for good...
        if let Err(unavailable) = rate_limit::hit(&key, self.limit).await {
            crate::report(unavailable);
            return Err(error);
        }
        report();
        attempt.release(self.backoff);

        Ok(())
    }
}

/// `duration` rounded up to a whole second.
fn whole_seconds(duration: Duration) -> Duration {
    Duration::from_secs(
        duration
            .as_secs()
            .saturating_add(u64::from(duration.subsec_nanos() > 0)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::ToSpan;

    #[test]
    fn each_kind_of_key_has_a_segment_of_its_own() {
        let id = JobId::generate();
        let throttle = || ThrottlesExceptions::new(10, 10.minutes());

        assert_eq!(
            throttle().key("send-mail", id),
            "laravel_throttles_exceptions:name:send-mail"
        );
        assert_eq!(
            throttle().by("send-mail").key("sync-inventory", id),
            "laravel_throttles_exceptions:key:send-mail"
        );
        assert_eq!(
            throttle().by_job().key("send-mail", id),
            format!("laravel_throttles_exceptions:job:{id}")
        );
        assert_eq!(
            throttle().by_job().key("send-mail", id),
            throttle().by_job().key("sync-inventory", id),
            "one queued job has one count"
        );
        assert_ne!(
            throttle().by_job().key("send-mail", id),
            throttle().by_job().key("send-mail", JobId::generate())
        );
        assert_eq!(
            throttle().by("warehouse").by_job().key("send-mail", id),
            throttle().by_job().by("warehouse").key("send-mail", id),
            "a given key is used whichever is called first"
        );
        assert_eq!(
            throttle().by_job().by("warehouse").key("send-mail", id),
            "laravel_throttles_exceptions:key:warehouse"
        );
        assert_eq!(
            throttle().with_prefix("tenant-1:").key("send-mail", id),
            "tenant-1:name:send-mail"
        );
    }

    #[test]
    fn a_wait_is_rounded_up_to_a_whole_second() {
        assert_eq!(whole_seconds(Duration::from_millis(299_500)), Duration::from_secs(300));
        assert_eq!(whole_seconds(Duration::from_secs(300)), Duration::from_secs(300));
        assert_eq!(whole_seconds(Duration::ZERO), Duration::ZERO);
    }
}
