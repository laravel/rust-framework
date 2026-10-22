//! Limits on handling a request: how large its body may be, with a separate
//! limit for a form's uploads, and how long it may take.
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
use http::{HeaderMap, header};
use http_body_util::Limited;

use super::{Middleware, Next};
use crate::error::{Error, Result};
use crate::http::{Request, Response};

/// How large a body read into memory may be: JSON, a URL-encoded form, or
/// a raw body. The limit is 2 MB unless a `LimitBody` says otherwise, since
/// parsed JSON takes many times its size in memory. A larger body is a `413 Payload Too
/// Large`, whether it's read as input or by an extractor such as `Json`.
///
/// Multipart forms, whose files stream to disk, have a [`LimitUploads`]
/// instead.
///
/// ```
/// # use laravel::routing::Router;
/// use laravel::http::middleware::LimitBody;
///
/// # async fn store() {}
/// # fn routes(route: &mut Router) {
/// route.post("/imports", store).middleware(LimitBody::megabytes(10));
/// # }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimitBody(Option<usize>);

impl LimitBody {
    /// The limit when nothing sets one.
    pub(crate) const DEFAULT: Self = Self::megabytes(2);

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

    /// Bodies of any size, such as for a route that streams a body itself.
    #[must_use]
    pub const fn none() -> Self {
        Self(None)
    }

    /// The limit, in bytes.
    #[must_use]
    pub const fn max(&self) -> Option<usize> {
        self.0
    }
}

impl Middleware for LimitBody {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        request.extensions_mut().insert(*self);
        Ok(next.run(request).await)
    }
}

/// How large a multipart form, whose files stream to disk, may be. The limit
/// is 16 MB unless a `LimitUploads` says otherwise. A larger form is a `413 Payload
/// Too Large`.
///
/// ```
/// # use laravel::routing::Router;
/// use laravel::http::middleware::LimitUploads;
///
/// # async fn store() {}
/// # fn routes(route: &mut Router) {
/// route.post("/videos", store).middleware(LimitUploads::megabytes(500));
/// # }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimitUploads(Option<usize>);

impl LimitUploads {
    /// The limit when nothing sets one.
    pub(crate) const DEFAULT: Self = Self::megabytes(16);

    /// Forms up to this many bytes.
    #[must_use]
    pub const fn bytes(bytes: usize) -> Self {
        Self(Some(bytes))
    }

    /// Forms up to this many megabytes.
    #[must_use]
    pub const fn megabytes(megabytes: usize) -> Self {
        Self::bytes(megabytes * 1024 * 1024)
    }

    /// Forms of any size.
    #[must_use]
    pub const fn none() -> Self {
        Self(None)
    }

    /// The limit, in bytes.
    #[must_use]
    pub const fn max(&self) -> Option<usize> {
        self.0
    }
}

impl Middleware for LimitUploads {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        request.extensions_mut().insert(*self);
        Ok(next.run(request).await)
    }
}

/// The body limits a group of middleware sets, if any.
#[derive(Debug, Clone, Copy, Default)]
pub struct Limits {
    pub(crate) body: Option<LimitBody>,
    pub(crate) upload: Option<LimitUploads>,
}

impl Limits {
    /// The limits a middleware sets, if it's one of them.
    pub(crate) fn of(middleware: &dyn std::any::Any) -> Self {
        Self {
            body: middleware.downcast_ref().copied(),
            upload: middleware.downcast_ref().copied(),
        }
    }

    /// These limits, with an outer group's limit wherever these don't set one.
    pub(crate) fn or(self, outer: Self) -> Self {
        Self {
            body: self.body.or(outer.body),
            upload: self.upload.or(outer.upload),
        }
    }

    /// Whether neither limit is set.
    pub(crate) const fn is_empty(&self) -> bool {
        self.body.is_none() && self.upload.is_none()
    }

    /// Record the limits on a request, as their middleware would.
    pub(crate) fn publish(self, extensions: &mut http::Extensions) {
        if let Some(body) = self.body {
            extensions.insert(body);
        }
        if let Some(upload) = self.upload {
            extensions.insert(upload);
        }
    }
}

/// The most bytes a request's body may have: its route's limit for its kind
/// of body, or else the closest middleware's, or else the default.
pub fn max_body(extensions: &http::Extensions, headers: &HeaderMap) -> Option<usize> {
    if is_multipart(headers) {
        max_upload(extensions)
    } else {
        max_in_memory(extensions)
    }
}

/// The most bytes a request may stream to disk, such as a multipart form or a storage upload.
pub(crate) fn max_upload(extensions: &http::Extensions) -> Option<usize> {
    let route = extensions.get::<RouteLimits>().map(|route| route.0).unwrap_or_default();

    route
        .upload
        .or_else(|| extensions.get().copied())
        .unwrap_or(LimitUploads::DEFAULT)
        .max()
}

/// The most bytes a request may read into memory, including a multipart form's text fields.
pub(crate) fn max_in_memory(extensions: &http::Extensions) -> Option<usize> {
    let route = extensions.get::<RouteLimits>().map(|route| route.0).unwrap_or_default();

    route
        .body
        .or_else(|| extensions.get().copied())
        .unwrap_or(LimitBody::DEFAULT)
        .max()
}

/// Whether a request's body is a multipart form.
fn is_multipart(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|media_type| media_type.trim().eq_ignore_ascii_case("multipart/form-data"))
}

/// The body limits closest to a request's route, known once it's routed.
/// They're kept apart from the limits that middleware record as the request
/// passes them. So a group's limit can't replace the route's own limit
/// before the group's middleware read the body.
#[derive(Debug, Clone, Copy)]
pub struct RouteLimits(pub(crate) Limits);

/// How long handling a request may take. The limit is 30 seconds unless a
/// `Timeout` says otherwise. A slower request gets a `503 Service Unavailable`
/// and is reported as [`TimedOut`].
///
/// The timeout covers the handler until it returns its response. A streamed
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
    let request = match max_body(request.extensions(), request.headers()) {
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
