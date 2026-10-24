use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::response::IntoResponse;
use http::HeaderMap;
use jiff::ZonedArithmetic;

use crate::clock::exact_duration;
use crate::error::{Error, Result};
use crate::http::{Request, Response};

type Respond = dyn Fn(&Request, &HeaderMap) -> Response + Send + Sync;

type Counts = dyn Fn(&Response) -> bool + Send + Sync;

type Limiter = dyn Fn(&Request) -> Vec<Limit> + Send + Sync;

type JobLimiter = dyn Fn(&dyn Any) -> Option<Vec<Limit>> + Send + Sync;

/// How many requests a [named limiter](Limiters) allows in a window of time, and whose requests
/// count together.
///
/// ```
/// use laravel::rate_limiter::Limit;
///
/// let limit = Limit::per_minute(60);
/// let uploads = Limit::per_hour(100).by("uploads");
/// ```
///
/// Requests count by client IP address unless [`by`](Self::by) names another key. Each limit
/// starts its window at the first request it counts, and starts over once the window has passed.
#[derive(Clone)]
#[must_use]
pub struct Limit {
    pub(crate) max: Option<u64>,
    pub(crate) decay: Duration,
    pub(crate) key: Option<String>,
    pub(crate) response: Option<Arc<Respond>>,
    pub(crate) after: Option<Arc<Counts>>,
}

impl Limit {
    /// Allow `max` requests within `decay` of the first, such as `5.minutes()` with
    /// [`ToSpan`](crate::time::ToSpan) in scope, or a `std::time::Duration`.
    pub fn new(max: u64, decay: impl Into<ZonedArithmetic>) -> Self {
        Self {
            max: Some(max),
            decay: exact_duration(decay),
            key: None,
            response: None,
            after: None,
        }
    }

    /// Allow `max` requests a second.
    pub fn per_second(max: u64) -> Self {
        Self::new(max, Duration::from_secs(1))
    }

    /// Allow `max` requests a minute.
    pub fn per_minute(max: u64) -> Self {
        Self::new(max, Duration::from_secs(60))
    }

    /// Allow `max` requests an hour.
    pub fn per_hour(max: u64) -> Self {
        Self::new(max, Duration::from_secs(60 * 60))
    }

    /// Allow `max` requests a day.
    pub fn per_day(max: u64) -> Self {
        Self::new(max, Duration::from_secs(24 * 60 * 60))
    }

    /// No limit, such as for requests from a trusted client.
    ///
    /// ```
    /// # use laravel::rate_limiter::Limiters;
    /// use laravel::rate_limiter::Limit;
    ///
    /// # fn define(limiters: &mut Limiters) {
    /// limiters.define("api", |request| match request.header("x-internal-token") {
    ///     Some("secret") => Limit::none(),
    ///     _ => Limit::per_minute(60),
    /// });
    /// # }
    /// ```
    pub const fn none() -> Self {
        Self {
            max: None,
            decay: Duration::ZERO,
            key: None,
            response: None,
            after: None,
        }
    }

    /// Count requests with the same key together, instead of by client IP address. A key such as a
    /// user's ID gives each user a limit, and a fixed key gives every client one shared limit.
    pub fn by(mut self, key: impl fmt::Display) -> Self {
        self.key = Some(key.to_string());
        self
    }

    /// Respond to requests over the limit with the callback's response, instead of a `429 Too
    /// Many Requests` error. The callback receives the rate limit headers, which are added to
    /// its response unless it sets them itself.
    ///
    /// ```
    /// use laravel::http::StatusCode;
    /// use laravel::rate_limiter::Limit;
    ///
    /// let limit = Limit::per_minute(10).response(|_request, headers| {
    ///     let seconds = headers["retry-after"].to_str().unwrap_or_default();
    ///     (StatusCode::TOO_MANY_REQUESTS, format!("Slow down! Try again in {seconds} seconds."))
    /// });
    /// ```
    pub fn response<R: IntoResponse>(
        mut self,
        respond: impl Fn(&Request, &HeaderMap) -> R + Send + Sync + 'static,
    ) -> Self {
        self.response = Some(Arc::new(move |request, headers| {
            Response::new(respond(request, headers))
        }));
        self
    }

    /// Count a request only once the route has responded, and only when `counts` says its response
    /// should count, such as a failed sign-in. Requests over the limit are still turned away
    /// before the route runs.
    ///
    /// ```
    /// use laravel::rate_limiter::Limit;
    ///
    /// let failed_sign_ins = Limit::per_minute(5).after(|response| response.status().is_client_error());
    /// let every_response = Limit::per_minute(5).after(|_response| true);
    /// ```
    pub fn after(mut self, counts: impl Fn(&Response) -> bool + Send + Sync + 'static) -> Self {
        self.after = Some(Arc::new(counts));
        self
    }
}

impl fmt::Debug for Limit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Limit")
            .field("max", &self.max)
            .field("decay", &self.decay)
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

impl From<Limit> for Vec<Limit> {
    fn from(limit: Limit) -> Self {
        vec![limit]
    }
}

/// The application's named rate limiters, which the [`Throttle`](crate::http::middleware::Throttle)
/// middleware uses by name. Define them with
/// [`with_rate_limiters`](crate::foundation::ApplicationBuilder::with_rate_limiters), or a
/// provider's [`rate_limiters`](crate::container::Registrar::rate_limiters).
///
/// A limiter is a function from the request to its [`Limit`], or to several limits, which each
/// request must satisfy:
///
/// ```
/// use laravel::rate_limiter::{Limit, Limiters};
///
/// fn define(limiters: &mut Limiters) {
///     limiters.define("api", |_request| Limit::per_minute(60));
///
///     limiters.define("uploads", |request| {
///         let team = request.header("x-team").unwrap_or("none").to_owned();
///
///         [Limit::per_minute(10), Limit::per_day(1_000).by(team)]
///     });
/// }
/// ```
#[derive(Clone, Default)]
pub struct Limiters {
    limiters: BTreeMap<String, Arc<Limiter>>,
    jobs: BTreeMap<String, Arc<JobLimiter>>,
}

impl Limiters {
    /// Define a limiter by name, replacing any limiter with the name. The function returns a
    /// [`Limit`], an array or a `Vec` of them.
    pub fn define<L: Into<Vec<Limit>>>(
        &mut self,
        name: impl Into<String>,
        limiter: impl Fn(&Request) -> L + Send + Sync + 'static,
    ) -> &mut Self {
        self.limiters
            .insert(name.into(), Arc::new(move |request| limiter(request).into()));
        self
    }

    /// Define a limiter for queued jobs of one type by name, which the
    /// [`RateLimited`](crate::queue::RateLimited) job middleware uses. The function receives the
    /// job and returns its limits, as a request limiter does. Job limiters have names of their own,
    /// apart from request limiters'.
    ///
    /// ```
    /// use laravel::rate_limiter::{Limit, Limiters};
    /// # struct Backup { user_id: u64 }
    ///
    /// fn define(limiters: &mut Limiters) {
    ///     limiters.define_job("backups", |backup: &Backup| Limit::per_hour(1).by(backup.user_id));
    /// }
    /// ```
    ///
    /// A job limit without [`by`](Limit::by) is shared by every job the limiter limits.
    pub fn define_job<J: 'static, L: Into<Vec<Limit>>>(
        &mut self,
        name: impl Into<String>,
        limiter: impl Fn(&J) -> L + Send + Sync + 'static,
    ) -> &mut Self {
        let limiter = move |job: &dyn Any| job.downcast_ref::<J>().map(|job| limiter(job).into());
        self.jobs.insert(name.into(), Arc::new(limiter));
        self
    }

    /// The names of the request limiters, sorted.
    pub fn names(&self) -> impl ExactSizeIterator<Item = &str> {
        self.limiters.keys().map(String::as_str)
    }

    /// Whether a request limiter has the name.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.limiters.contains_key(name)
    }

    /// The limits a limiter sets for a request, or `None` when no limiter has the name.
    pub(crate) fn limits(&self, name: &str, request: &Request) -> Option<Vec<Limit>> {
        self.limiters.get(name).map(|limiter| limiter(request))
    }

    /// The limits a job limiter sets for a job.
    pub(crate) fn job_limits<J: 'static>(&self, name: &str, job: &J) -> Result<Vec<Limit>> {
        let Some(limiter) = self.jobs.get(name) else {
            return Err(Error::msg(500, format!("Job rate limiter [{name}] is not defined.")));
        };

        limiter(job).ok_or_else(|| {
            Error::msg(
                500,
                format!(
                    "Job rate limiter [{name}] limits other jobs than [{}].",
                    std::any::type_name::<J>()
                ),
            )
        })
    }
}

impl fmt::Debug for Limiters {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.names()).finish()
    }
}
