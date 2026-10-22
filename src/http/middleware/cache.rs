//! Cache control and conditional responses.

use std::time::Duration;

use axum::body::Body;
use http::{HeaderValue, Method, StatusCode, header};
use http_body_util::BodyExt;
use sha2::{Digest, Sha256};

use super::{Middleware, Next};
use crate::error::Result;
use crate::http::{Request, Response};

/// Sets `Cache-Control` on the responses of the routes it's on, and with
/// [`etag`](CacheHeaders::etag), lets browsers and CDNs revalidate them
/// cheaply.
///
/// ```
/// # use std::time::Duration;
/// # use laravel::routing::Router;
/// use laravel::http::middleware::CacheHeaders;
///
/// # async fn pricing() {}
/// # fn routes(route: &mut Router) {
/// route
///     .get("/pricing", pricing)
///     .middleware(CacheHeaders::new().public().max_age(Duration::from_secs(300)).etag());
/// # }
/// ```
///
/// The middleware changes only successful responses to `GET` and `HEAD`
/// requests, so an error page is never cached. A `Cache-Control` the handler
/// set itself wins. With `etag`, a `200` response whose body is already in
/// memory gets an `ETag` of its contents. A request that already has those
/// contents, by `If-None-Match`, gets a `304 Not Modified` without the body.
/// An Inertia page gets its tag once it's rendered. The middleware leaves
/// streamed responses and files alone.
///
/// The `web` group sets cookies on its responses, such as the session's.
/// Shared caches shouldn't keep a response that sets cookies, so use `public`
/// only on routes outside the `web` group.
#[derive(Debug, Clone, Default)]
#[must_use = "cache headers do nothing unless they're added as middleware"]
pub struct CacheHeaders {
    directives: Vec<String>,
    etag: bool,
}

impl CacheHeaders {
    /// No directives yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Shared caches, such as CDNs, may keep the response.
    pub fn public(self) -> Self {
        self.directive("public")
    }

    /// Only the user's own browser may keep the response.
    pub fn private(self) -> Self {
        self.directive("private")
    }

    /// Caches must check with the server before using a kept response.
    pub fn no_cache(self) -> Self {
        self.directive("no-cache")
    }

    /// Caches must not keep the response at all.
    pub fn no_store(self) -> Self {
        self.directive("no-store")
    }

    /// Caches must check with the server once the response is stale.
    pub fn must_revalidate(self) -> Self {
        self.directive("must-revalidate")
    }

    /// The response never changes while it's fresh, such as a versioned asset.
    pub fn immutable(self) -> Self {
        self.directive("immutable")
    }

    /// How long the response stays fresh.
    pub fn max_age(self, age: Duration) -> Self {
        self.directive(&format!("max-age={}", age.as_secs()))
    }

    /// How long the response stays fresh in shared caches, such as CDNs.
    pub fn s_maxage(self, age: Duration) -> Self {
        self.directive(&format!("s-maxage={}", age.as_secs()))
    }

    /// Give responses an `ETag` of their contents, and answer requests
    /// that already have them with a `304 Not Modified`.
    pub const fn etag(mut self) -> Self {
        self.etag = true;
        self
    }

    fn directive(mut self, directive: &str) -> Self {
        self.directives.push(directive.to_owned());
        self
    }
}

const ETAG_LIMIT: u64 = 1024 * 1024;

impl Middleware for CacheHeaders {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let cacheable = matches!(*request.method(), Method::GET | Method::HEAD);
        let if_none_match = request.header(header::IF_NONE_MATCH).map(str::to_owned);

        let mut response = next.run(request).await;
        if !cacheable || !response.status().is_success() {
            return Ok(response);
        }

        if !self.directives.is_empty()
            && !response.headers().contains_key(header::CACHE_CONTROL)
            && let Ok(value) = HeaderValue::try_from(self.directives.join(", "))
        {
            response.headers_mut().insert(header::CACHE_CONTROL, value);
        }

        if !self.etag {
            return Ok(response);
        }

        // Inertia renders its page after the route's middleware, so tag the page after rendering...
        #[cfg(feature = "inertia")]
        if ::inertia::axum::is_render(&response) {
            response.extensions_mut().insert(PendingEtag(if_none_match));
            return Ok(response);
        }

        tag(response, if_none_match.as_deref()).await
    }
}

#[cfg(feature = "inertia")]
#[derive(Debug, Clone)]
struct PendingEtag(Option<String>);

#[cfg(feature = "inertia")]
pub(crate) async fn tag_rendered(mut response: Response) -> Result<Response> {
    match response.extensions_mut().remove::<PendingEtag>() {
        Some(PendingEtag(if_none_match)) => tag(response, if_none_match.as_deref()).await,
        None => Ok(response),
    }
}

async fn tag(response: Response, if_none_match: Option<&str>) -> Result<Response> {
    let in_memory = http_body::Body::size_hint(response.body())
        .exact()
        .is_some_and(|length| length <= ETAG_LIMIT);
    if response.status() != StatusCode::OK || !in_memory || response.headers().contains_key(header::ETAG) {
        return Ok(response);
    }

    let (mut parts, body) = response.into_http().into_parts();
    let bytes = body.collect().await.map(http_body_util::Collected::to_bytes)?;
    let etag = format!("\"{}\"", hex::encode(&Sha256::digest(&bytes)[..16]));
    parts
        .headers
        .insert(header::ETAG, HeaderValue::try_from(etag.as_str())?);

    if if_none_match.is_some_and(|tags| matches_etag(tags, &etag)) {
        parts.status = StatusCode::NOT_MODIFIED;
        for name in [header::CONTENT_LENGTH, header::CONTENT_TYPE, header::CONTENT_ENCODING] {
            parts.headers.remove(name);
        }
        return Ok(Response::from_http(http::Response::from_parts(parts, Body::empty())));
    }

    Ok(Response::from_http(http::Response::from_parts(
        parts,
        Body::from(bytes),
    )))
}

/// Whether an `If-None-Match` list has the tag: `*`, or the tag itself,
/// weak or not, since `If-None-Match` compares weakly.
fn matches_etag(tags: &str, etag: &str) -> bool {
    tags.split(',')
        .map(|tag| tag.trim().trim_start_matches("W/"))
        .any(|tag| tag == "*" || tag == etag)
}
