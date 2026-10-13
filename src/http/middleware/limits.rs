//! Limits on handling a request: how large its body may be, and how long
//! it may take.
//!
//! Each is a middleware value that can go anywhere middleware go: on every
//! request, a group, or a single route. The one closest to the route wins,
//! and is enforced around the route's handler.

use std::fmt;
use std::time::Duration;

use axum::body::Body;
use axum::extract::Request as HttpRequest;
use axum::middleware::Next as HttpNext;
use axum::response::{IntoResponse, Response as HttpResponse};
use http_body_util::Limited;

use super::{Middleware, Next};
use crate::error::{Error, Result};
use crate::http::{Request, Response};

/// How large a request's body may be: 16 MB unless a `BodyLimit` says
/// otherwise. A larger body is a `413 Payload Too Large`, whether it's read
/// as input or by an extractor such as `Json`.
///
/// ```
/// # use laravel::routing::Router;
/// use laravel::http::middleware::BodyLimit;
///
/// # async fn store() {}
/// # fn routes(route: &mut Router) {
/// route.post("/uploads", store).middleware(BodyLimit::megabytes(100));
/// # }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BodyLimit(Option<usize>);

impl BodyLimit {
    /// The limit when nothing sets one.
    pub(crate) const DEFAULT: Self = Self::megabytes(16);

    /// Bodies up to this many bytes.
    #[must_use]
    pub const fn bytes(bytes: usize) -> Self {
        Self(Some(bytes))
    }

    /// Bodies up to this many megabytes.
    #[must_use]
    pub const fn megabytes(megabytes: usize) -> Self {
        Self::bytes(megabytes * 1024 * 1024)
    }

    /// Bodies of any size, such as for a route that streams uploads itself.
    #[must_use]
    pub const fn none() -> Self {
        Self(None)
    }

    /// The limit, in bytes.
    #[must_use]
    pub const fn max(&self) -> Option<usize> {
        self.0
    }

    /// The limit for a request: the closest one set, or the default.
    pub(crate) fn of(extensions: &http::Extensions) -> Self {
        extensions
            .get::<RouteBodyLimit>()
            .map(|limit| limit.0)
            .or_else(|| extensions.get().copied())
            .unwrap_or(Self::DEFAULT)
    }
}

/// The body limit closest to a request's route, known once it's routed.
/// It's kept apart from the limits middleware record as the request passes
/// them, so a group's limit can't replace the route's own before the
/// group's middleware read the body.
#[derive(Debug, Clone, Copy)]
pub struct RouteBodyLimit(pub(crate) BodyLimit);

impl Middleware for BodyLimit {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        request.extensions_mut().insert(*self);
        Ok(next.run(request).await)
    }
}

/// How long handling a request may take: 30 seconds unless a `Timeout`
/// says otherwise. A slower request is a `503 Service Unavailable`, and
/// reported as [`TimedOut`].
///
/// The time is the handler's, until it returns its response: a streamed
/// response keeps streaming after that.
///
/// ```
/// # use std::time::Duration;
/// # use laravel::routing::Router;
/// use laravel::http::middleware::Timeout;
///
/// # async fn export() {}
/// # fn routes(route: &mut Router) {
/// route.get("/reports/export", export).middleware(Timeout::after(Duration::from_secs(120)));
/// # }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeout(Option<Duration>);

impl Timeout {
    /// The timeout when nothing sets one.
    pub(crate) const DEFAULT: Self = Self::after(Duration::from_secs(30));

    /// Time out after the given duration.
    #[must_use]
    pub const fn after(duration: Duration) -> Self {
        Self(Some(duration))
    }

    /// Never time out, such as for a long poll.
    #[must_use]
    pub const fn none() -> Self {
        Self(None)
    }

    /// The timeout.
    #[must_use]
    pub const fn duration(&self) -> Option<Duration> {
        self.0
    }
}

impl Middleware for Timeout {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        request.extensions_mut().insert(*self);
        Ok(next.run(request).await)
    }
}

/// A request took longer than its [`Timeout`].
#[derive(Debug, Clone, Copy, thiserror::Error)]
pub struct TimedOut {
    after: Duration,
}

impl TimedOut {
    /// How long the request was given.
    #[must_use]
    pub const fn after(&self) -> Duration {
        self.after
    }
}

impl fmt::Display for TimedOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "The request took longer than {:?} to handle", self.after)
    }
}

/// Enforce the request's limits around its route's handler.
pub async fn enforce(request: HttpRequest, next: HttpNext) -> HttpResponse {
    let request = match BodyLimit::of(request.extensions()).max() {
        Some(max) => request.map(|body| Body::new(Limited::new(body, max))),
        None => request,
    };

    let timeout = request.extensions().get().copied().unwrap_or(Timeout::DEFAULT);

    match timeout.duration() {
        Some(after) => tokio::time::timeout(after, next.run(request))
            .await
            .unwrap_or_else(|_| Error::new(503, TimedOut { after }).into_response()),
        None => next.run(request).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_are_in_bytes() {
        assert_eq!(BodyLimit::megabytes(2).max(), Some(2 * 1024 * 1024));
        assert_eq!(BodyLimit::bytes(10).max(), Some(10));
        assert_eq!(BodyLimit::none().max(), None);
        assert_eq!(
            TimedOut {
                after: Duration::from_secs(3)
            }
            .after(),
            Duration::from_secs(3)
        );
    }
}
