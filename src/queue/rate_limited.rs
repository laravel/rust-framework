use std::fmt;
use std::time::Duration;

use sha1::{Digest, Sha1};

use super::{Attempt, Middleware, Next};
use crate::context::Context;
use crate::error::{Error, Result};
use crate::rate_limiter::{self, Limit, Limiters};

/// Job middleware that limits how often jobs run, through the [rate limiter](crate::rate_limiter).
/// A job over its limit goes back to its queue until the limit's window has passed, which counts
/// toward its tries.
///
/// Use a [job limiter](crate::rate_limiter::Limiters::define_job), which decides the limits from
/// the job, or give the limits inline:
///
/// ```
/// use laravel::queue::{IntoMiddleware, RateLimited, job};
/// use laravel::rate_limiter::Limit;
///
/// #[derive(serde::Serialize, serde::Deserialize)]
/// pub struct Backup {
///     user_id: u64,
/// }
///
/// #[job]
/// impl Backup {
///     fn middleware(&self) -> impl IntoMiddleware {
///         RateLimited::using("backups", self)
///     }
///
///     async fn handle(self) {
///         // ...
///     }
/// }
///
/// # fn inline(backup: &Backup) -> RateLimited {
/// RateLimited::new(Limit::per_hour(1).by(backup.user_id))
/// # }
/// ```
///
/// A job is counted before it runs, in one atomic operation per limit, so concurrent workers
/// never run more jobs than the limit allows. An inline limit without [`by`](Limit::by) is shared
/// by every job of the type. Limits' [`after`](Limit::after) and [`response`](Limit::response)
/// apply only to requests.
#[must_use = "a job middleware does nothing unless a job's `middleware` method returns it"]
pub struct RateLimited {
    name: Option<String>,
    limits: Result<Vec<Limit>>,
    release: bool,
}

impl RateLimited {
    /// Limit the job with the job limiter of that name, which receives the job.
    pub fn using<J: 'static>(limiter: impl Into<String>, job: &J) -> Self {
        let name = limiter.into();
        let limits = Context::current()
            .and_then(|context| context.services().built::<Limiters>())
            .ok_or_else(|| Error::msg(500, "Job rate limiters can only be used inside the application"))
            .and_then(|limiters| limiters.job_limits(&name, job));

        Self {
            name: Some(name),
            limits,
            release: true,
        }
    }

    /// Limit the job with these limits: a [`Limit`], an array or a `Vec` of them.
    pub fn new(limits: impl Into<Vec<Limit>>) -> Self {
        Self {
            name: None,
            limits: Ok(limits.into()),
            release: true,
        }
    }

    /// Skip a job over its limit instead of releasing it: the attempt ends without running the
    /// job, and the job doesn't run again.
    pub fn dont_release(mut self) -> Self {
        self.release = false;
        self
    }
}

impl Middleware for RateLimited {
    async fn handle(self, attempt: &Attempt, next: Next) -> Result<()> {
        let limits = self.limits?;
        let limiter = rate_limiter::limiter()?;
        let name = self.name.as_deref().unwrap_or(attempt.name());

        let mut wait: Option<Duration> = None;
        for limit in &limits {
            let Some(max) = limit.max else {
                continue;
            };
            let hits = limiter.count(&key(name, limit, max), 1, limit.decay).await?;
            if hits.count > max {
                wait = Some(wait.unwrap_or_default().max(hits.resets_in));
            }
        }

        let Some(wait) = wait else {
            return next.run().await;
        };
        if self.release {
            attempt.release(wait);
        }

        Ok(())
    }
}

impl fmt::Debug for RateLimited {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RateLimited")
            .field("name", &self.name)
            .field("limits", &self.limits)
            .field("release", &self.release)
            .finish()
    }
}

/// The cache key a job limit counts under, apart from request limits' keys.
fn key(name: &str, limit: &Limit, max: u64) -> String {
    let identity = format!(
        "{name}|{max}|{}|{}",
        limit.decay.as_millis(),
        limit.key.as_deref().unwrap_or_default()
    );

    format!("job-throttle:{}", hex::encode(Sha1::digest(identity)))
}
