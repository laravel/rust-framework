use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::response::IntoResponse;
use http::HeaderMap;
use jiff::ZonedArithmetic;

use crate::clock::exact_duration;
use crate::http::{Request, Response};

type Respond = dyn Fn(&Request, &HeaderMap) -> Response + Send + Sync;

type Limiter = dyn Fn(&Request) -> Vec<Limit> + Send + Sync;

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

    /// The names of the limiters, sorted.
    pub fn names(&self) -> impl ExactSizeIterator<Item = &str> {
        self.limiters.keys().map(String::as_str)
    }

    /// The limits a limiter sets for a request, or `None` when no limiter has the name.
    pub(crate) fn limits(&self, name: &str, request: &Request) -> Option<Vec<Limit>> {
        self.limiters.get(name).map(|limiter| limiter(request))
    }
}

impl fmt::Debug for Limiters {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.names()).finish()
    }
}
