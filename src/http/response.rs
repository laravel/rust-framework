//! Laravel Omega's response.

use std::fmt;
use std::ops::{Deref, DerefMut};

use axum::body::Body;
use axum::response::IntoResponse;
use http::HeaderMap;
use serde::Serialize;

use super::response_headers::{HeaderTarget, header_methods};
use super::status::IntoStatusCode;
use crate::error::Error;
use crate::session::Flash;

/// An HTTP response, like PHP Laravel's `Response`: anything a handler
/// returns becomes one, and middleware get one from `next.run(request)`.
///
/// ```
/// use laravel::Response;
/// use laravel::http::StatusCode;
///
/// fn gone() -> Response {
///     Response::new("This page is gone.").with_status(StatusCode::GONE)
/// }
/// ```
///
/// It dereferences to the `http` crate's response, as Axum uses it, for
/// `headers_mut()`, `status()`, `extensions()` and the rest.
#[derive(Default)]
#[must_use = "a response does nothing unless it's returned"]
pub struct Response(http::Response<Body>);

impl Response {
    /// A response from anything that can be one, such as a string, a
    /// `(StatusCode, body)` tuple or a view.
    pub fn new(response: impl IntoResponse) -> Self {
        Self(response.into_response())
    }

    /// Wrap a response from the `http` crate, as Axum and tower use.
    pub fn from_http(response: http::Response<Body>) -> Self {
        Self(response)
    }

    /// The `http` crate's response, as Axum and tower use.
    pub fn into_http(self) -> http::Response<Body> {
        self.0
    }

    header_methods!();

    /// Respond with another status, such as `201` or `StatusCode::CREATED`.
    ///
    /// # Panics
    ///
    /// Panics when the number isn't a status code.
    #[track_caller]
    pub fn with_status(mut self, status: impl IntoStatusCode) -> Self {
        *self.0.status_mut() = status.into_status_code();
        self
    }

    /// Flash data to the session for the next request, as
    /// [`Redirect::with`](super::Redirect::with) does, for responses that
    /// lead to another page without being a redirect. Like a redirect's, it
    /// needs the `web` group's session.
    pub fn with(mut self, key: impl Into<String>, value: impl Serialize) -> Self {
        let key = key.into();

        match serde_json::to_value(value) {
            Ok(value) => match self.0.extensions_mut().get_mut::<Flash>() {
                Some(flash) => flash.0.push((key, value)),
                None => {
                    self.0.extensions_mut().insert(Flash(vec![(key, value)]));
                }
            },
            Err(error) => tracing::error!(%error, key, "failed to serialize data flashed with a response"),
        }
        self
    }
}

impl HeaderTarget for Response {
    fn header_map(&mut self) -> &mut HeaderMap {
        self.0.headers_mut()
    }

    fn cookie_encryption(&self) -> Option<&crate::cookie::CookieEncryption> {
        self.0.extensions().get()
    }

    // A response is built as it goes, so a header that can't be sent makes
    // it the error at once.
    fn fail(&mut self, failure: String) {
        self.0 = Error::msg(500, failure).into_response();
    }
}

impl Deref for Response {
    type Target = http::Response<Body>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for Response {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl IntoResponse for Response {
    fn into_response(self) -> axum::response::Response {
        self.0
    }
}

impl From<http::Response<Body>> for Response {
    fn from(response: http::Response<Body>) -> Self {
        Self(response)
    }
}

impl From<Response> for http::Response<Body> {
    fn from(response: Response) -> Self {
        response.0
    }
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}
