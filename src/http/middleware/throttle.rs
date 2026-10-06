//! Request rate limiting.

use std::sync::Arc;
use std::time::Duration;

use http::HeaderValue;
use sha1::{Digest, Sha1};

use super::{Middleware, Next};
use crate::error::Result;
use crate::http::{Request, Response};
use crate::rate_limiter;

const LIMIT: &str = "x-ratelimit-limit";
const REMAINING: &str = "x-ratelimit-remaining";
const RESET: &str = "x-ratelimit-reset";

type KeyResolver = dyn Fn(&Request) -> String + Send + Sync;

/// Limits how often a route may be requested, with a `429 Too Many Attempts.`
/// once a client has used up its requests: PHP Laravel's `ThrottleRequests`.
///
/// ```
/// # use laravel::routing::Router;
/// use laravel::http::middleware::Throttle;
///
/// # async fn sign_in() {}
/// # async fn search() {}
/// # fn routes(route: &mut Router) {
/// route.post("/sign-in", sign_in).middleware(Throttle::per_minute(5));
/// route.get("/search", search).middleware(Throttle::per_hour(300));
/// # }
/// ```
///
/// Requests are counted by client IP address, so one client can't use up
/// another's. A `Throttle` on a group of routes, such as the API group, is
/// one limit for all of them. Count requests by something else, such as a
/// user, with [`by`](Throttle::by):
///
/// ```
/// # use laravel::routing::Router;
/// use laravel::http::middleware::Throttle;
///
/// # async fn export() {}
/// # fn routes(route: &mut Router) {
/// route.post("/export", export).middleware(
///     Throttle::per_minute(10).by(|request| request.bearer_token().unwrap_or("guest").to_owned()),
/// );
/// # }
/// ```
///
/// Every response says where the client stands, with `X-RateLimit-Limit`
/// and `X-RateLimit-Remaining`. The `429` adds `Retry-After`, the seconds to
/// wait, and `X-RateLimit-Reset`, when the client may try again, as a Unix
/// timestamp. As any error, it's rendered as JSON for API requests.
///
/// The count is in the default [cache](crate::cache) store, so it's shared by
/// every server that uses it, and starts over when the store is flushed. A
/// request is counted before its route handles it, whatever the response.
///
/// A key from [`by`](Throttle::by) is the cache key as it is, which a
/// [`rate_limiter::clear`] can reset. The default key also has the limit in
/// it, so `Throttle`s with different limits count apart.
#[derive(Clone)]
#[must_use = "a throttle does nothing unless it's added as middleware"]
pub struct Throttle {
    max: i64,
    decay: Duration,
    key: Option<Arc<KeyResolver>>,
}

impl Throttle {
    /// Allow `max` requests within `decay` of the first.
    pub fn new(max: u32, decay: Duration) -> Self {
        Self {
            max: i64::from(max),
            decay,
            key: None,
        }
    }

    /// Allow `max` requests a minute.
    pub fn per_minute(max: u32) -> Self {
        Self::new(max, Duration::from_secs(60))
    }

    /// Allow `max` requests an hour.
    pub fn per_hour(max: u32) -> Self {
        Self::new(max, Duration::from_secs(60 * 60))
    }

    /// Count requests by the key a function gives, instead of by client IP
    /// address: requests with the same key share their limit.
    pub fn by(mut self, key: impl Fn(&Request) -> String + Send + Sync + 'static) -> Self {
        self.key = Some(Arc::new(key));
        self
    }

    fn key(&self, request: &Request) -> String {
        if let Some(key) = &self.key {
            return key(request);
        }

        let ip = request.ip().map(|ip| ip.to_string()).unwrap_or_default();
        let identity = format!("{}|{ip}|{}|{}", request.host(), self.max, self.decay.as_secs());

        hex::encode(Sha1::digest(identity))
    }
}

impl std::fmt::Debug for Throttle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Throttle")
            .field("max", &self.max)
            .field("decay", &self.decay)
            .finish_non_exhaustive()
    }
}

impl Middleware for Throttle {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let key = self.key(&request);

        if rate_limiter::too_many_attempts(&key, self.max).await? {
            let retry_after = rate_limiter::available_in(&key).await?.as_secs();
            let reset = rate_limiter::unix_time().saturating_add(i64::try_from(retry_after).unwrap_or(i64::MAX));

            return Err(crate::abort_with(429, "Too Many Attempts.")
                .with_header("retry-after", retry_after.to_string())
                .with_header(LIMIT, self.max.to_string())
                .with_header(REMAINING, "0")
                .with_header(RESET, reset.to_string()));
        }

        rate_limiter::hit(&key, self.decay).await?;

        let mut response = next.run(request).await;
        let remaining = rate_limiter::remaining(&key, self.max).await?;

        // A route with more throttles than one reports the tightest.
        let tighter = response
            .headers()
            .get(REMAINING)
            .and_then(|value| value.to_str().ok()?.parse::<i64>().ok())
            .is_some_and(|already| already <= remaining);

        if !tighter {
            response.headers_mut().insert(LIMIT, HeaderValue::from(self.max));
            response.headers_mut().insert(REMAINING, HeaderValue::from(remaining));
        }

        Ok(response)
    }
}
