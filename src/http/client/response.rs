use std::any::type_name;
use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;

use bytes::Bytes;
use http::{HeaderMap, StatusCode};
use serde::de::DeserializeOwned;
use url::Url;

use super::Error;
use super::error::{DecodeError, redact, summarize};

/// A response to an outgoing request, with its body already read.
///
/// ```no_run
/// # #[derive(serde::Deserialize)] struct User;
/// # async fn example() -> laravel::Result<()> {
/// let response = laravel::http::client::get("https://example.com/users/1").await?;
///
/// if response.status() == 404 {
///     return Ok(());
/// }
/// let user: User = response.ensure_successful()?.json()?;
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct Response {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
    url: Url,
}

impl Response {
    pub(super) fn new(status: StatusCode, headers: HeaderMap, body: Bytes, url: Url) -> Self {
        Self {
            status,
            headers,
            body,
            url,
        }
    }

    /// The response's status. It compares with numbers: `response.status() == 404`.
    pub fn status(&self) -> StatusCode {
        self.status
    }

    /// Whether the status is `2xx`.
    pub fn successful(&self) -> bool {
        self.status.is_success()
    }

    /// Whether the status is `3xx`. The client follows redirects, so this is rare.
    pub fn redirect(&self) -> bool {
        self.status.is_redirection()
    }

    /// Whether the status is `4xx` or `5xx`.
    pub fn failed(&self) -> bool {
        self.client_error() || self.server_error()
    }

    /// Whether the status is `4xx`.
    pub fn client_error(&self) -> bool {
        self.status.is_client_error()
    }

    /// Whether the status is `5xx`.
    pub fn server_error(&self) -> bool {
        self.status.is_server_error()
    }

    /// A header's value, if it was sent and is text.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }

    /// Every header.
    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// The URL that responded, after any redirects.
    pub fn url(&self) -> &str {
        self.url.as_str()
    }

    /// The raw body.
    pub fn bytes(&self) -> &Bytes {
        &self.body
    }

    /// The body as text, replacing any invalid UTF-8.
    pub fn text(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.body)
    }

    /// The body decoded as JSON, whatever the status. Call
    /// [`ensure_successful`](Self::ensure_successful) first to treat an error response as an
    /// error.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decode`] when the body isn't JSON of this type, with the status and
    /// the start of the body.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, Error> {
        serde_json::from_slice(&self.body).map_err(|error| {
            Error::Decode(DecodeError {
                url: redact(&self.url),
                status: self.status,
                type_name: type_name::<T>(),
                source: Arc::new(error),
                summary: summarize(&self.body),
            })
        })
    }

    /// This response when it was [successful](Self::successful), or [`Error::Status`] holding it
    /// when its status is outside `2xx`.
    ///
    /// # Errors
    ///
    /// Fails when the status isn't `2xx`.
    pub fn ensure_successful(self) -> Result<Self, Error> {
        if !self.successful() {
            return Err(Error::Status(Box::new(self)));
        }

        Ok(self)
    }

    pub(super) fn into_parts(self) -> (StatusCode, HeaderMap, Bytes, Url) {
        (self.status, self.headers, self.body, self.url)
    }

    pub(super) fn redacted_url(&self) -> String {
        redact(&self.url)
    }
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Response")
            .field("status", &self.status)
            .field("url", &self.redacted_url())
            .field("headers", &self.headers)
            .field("body", &summarize(&self.body))
            .finish()
    }
}
