//! Limiting how often clients may request routes.

use std::time::{Duration, UNIX_EPOCH};

use http::{HeaderMap, HeaderValue};
use jiff::ZonedArithmetic;
use sha1::{Digest, Sha1};

use super::{Middleware, Next};
use crate::cache::Hits;
use crate::error::{Error, Result};
use crate::http::{Request, Response};
use crate::rate_limiter::{self, Limit, Limiters};

const LIMIT: &str = "x-ratelimit-limit";
const REMAINING: &str = "x-ratelimit-remaining";
const RESET: &str = "x-ratelimit-reset";
const RETRY_AFTER: &str = "retry-after";

/// Limits how often clients may request a route, or a group of routes, with a `429 Too Many
/// Requests` response once a client has used up its requests.
///
/// Use a [named limiter](crate::rate_limiter::Limiters), or give the limit inline:
///
/// ```
/// # use laravel::routing::Router;
/// use laravel::http::middleware::Throttle;
///
/// # async fn index() {}
/// # async fn store() {}
/// # fn routes(route: &mut Router) {
/// route.get("/podcasts", index).middleware(Throttle::using("api"));
/// route.post("/podcasts", store).middleware(Throttle::per_minute(10));
/// # }
/// ```
///
/// An inline limit counts each client's requests by IP address. Every response says where the
/// client stands, with `X-RateLimit-Limit` and `X-RateLimit-Remaining`. Over the limit, the `429`
/// adds `Retry-After`, the seconds to wait, and `X-RateLimit-Reset`, when the client may try again
/// as a Unix timestamp. As any error, it's JSON for API routes.
///
/// Requests count in the [rate limiter's](crate::rate_limiter) cache store, before the route
/// handles them, in one atomic operation per limit, so concurrent requests are counted exactly.
/// Requests over the limit count too, without moving the end of the window.
#[derive(Debug, Clone)]
#[must_use = "a throttle does nothing unless it's added as middleware"]
pub struct Throttle {
    limiting: Limiting,
}

#[derive(Debug, Clone)]
enum Limiting {
    Named(String),
    Inline { max: u64, decay: Duration },
}

impl Throttle {
    /// Limit requests with the [named limiter](crate::rate_limiter::Limiters). A request to a
    /// route whose limiter isn't defined fails with a `500`.
    pub fn using(limiter: impl Into<String>) -> Self {
        Self {
            limiting: Limiting::Named(limiter.into()),
        }
    }

    /// Allow each client `max` requests within `decay` of its first, such as `5.minutes()` with
    /// [`ToSpan`](crate::time::ToSpan) in scope, or a `std::time::Duration`.
    pub fn new(max: u64, decay: impl Into<ZonedArithmetic>) -> Self {
        Self {
            limiting: Limiting::Inline {
                max,
                decay: crate::clock::exact_duration(decay),
            },
        }
    }

    /// Allow each client `max` requests a second.
    pub fn per_second(max: u64) -> Self {
        Self::new(max, Duration::from_secs(1))
    }

    /// Allow each client `max` requests a minute.
    pub fn per_minute(max: u64) -> Self {
        Self::new(max, Duration::from_secs(60))
    }

    /// Allow each client `max` requests an hour.
    pub fn per_hour(max: u64) -> Self {
        Self::new(max, Duration::from_secs(60 * 60))
    }

    /// Allow each client `max` requests a day.
    pub fn per_day(max: u64) -> Self {
        Self::new(max, Duration::from_secs(24 * 60 * 60))
    }

    fn limits(&self, request: &Request) -> Result<(&str, Vec<Limit>)> {
        match &self.limiting {
            Limiting::Inline { max, decay } => Ok(("", vec![Limit::new(*max, *decay)])),
            Limiting::Named(name) => {
                let limiters = crate::container::built::<Limiters>("laravel::http::middleware::Throttle");
                let limits = limiters
                    .limits(name, request)
                    .ok_or_else(|| Error::msg(500, format!("Rate limiter [{name}] is not defined.")))?;

                Ok((name, limits))
            }
        }
    }
}

impl Middleware for Throttle {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let (name, limits) = self.limits(&request)?;
        let limiter = rate_limiter::limiter()?;

        let mut counted = Vec::with_capacity(limits.len());
        for limit in limits {
            let Some(max) = limit.max else {
                continue;
            };
            let hits = limiter.count(&key(name, &limit, max, &request), limit.decay).await?;
            counted.push((limit, max, hits));
        }

        if let Some((limit, max, hits)) = counted.iter().find(|(_, max, hits)| hits.count > *max) {
            return too_many_requests(&request, limit, *max, *hits);
        }

        let mut response = next.run(request).await;
        for (_, max, hits) in &counted {
            add_headers(response.headers_mut(), *max, max - hits.count);
        }

        Ok(response)
    }
}

/// The cache key a limit counts a request under: the limit's own key, or else the client's IP
/// address, with the limiter's name and the limit, so different limits never share a count.
fn key(name: &str, limit: &Limit, max: u64, request: &Request) -> String {
    let client = limit.key.clone().unwrap_or_else(|| signature(request));
    let identity = format!("{name}|{max}|{}|{client}", limit.decay.as_millis());

    format!("throttle:{}", hex::encode(Sha1::digest(identity)))
}

// Only the IP address identifies a client, since a client can vary the host it sends...
fn signature(request: &Request) -> String {
    request.ip().map(|ip| ip.to_string()).unwrap_or_default()
}

fn too_many_requests(request: &Request, limit: &Limit, max: u64, hits: Hits) -> Result<Response> {
    // Whole seconds, rounded up, so the client never retries too early...
    let retry_after = hits.resets_in.as_secs() + u64::from(hits.resets_in.subsec_nanos() > 0);
    let now = crate::clock::system_now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let mut headers = HeaderMap::new();
    add_headers(&mut headers, max, 0);
    headers.insert(RETRY_AFTER, HeaderValue::from(retry_after));
    headers.insert(RESET, HeaderValue::from(now.saturating_add(retry_after)));

    let Some(respond) = &limit.response else {
        let error = headers
            .iter()
            .fold(crate::abort_with(429, "Too Many Attempts."), |error, (name, value)| {
                error.with_header(name.clone(), value.clone())
            });
        return Err(error);
    };

    let mut response = respond(request, &headers);
    for (name, value) in headers {
        if let Some(name) = name {
            response.headers_mut().entry(name).or_insert(value);
        }
    }

    Ok(response)
}

/// Report a limit on a response, unless a tighter limit already has.
fn add_headers(headers: &mut HeaderMap, max: u64, remaining: u64) {
    let tighter = headers
        .get(REMAINING)
        .and_then(|value| value.to_str().ok()?.parse::<u64>().ok())
        .is_some_and(|reported| reported <= remaining);
    if tighter {
        return;
    }

    headers.insert(LIMIT, HeaderValue::from(max));
    headers.insert(REMAINING, HeaderValue::from(remaining));
}
