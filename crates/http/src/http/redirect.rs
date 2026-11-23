use crate::http::{IntoResponse, Response};
use http::{HeaderValue, StatusCode, header};
use serde::Serialize;

use super::IntoStatusCode;
use super::flash::Flash;
use super::response_headers::PendingHeaders;
use crate::error::Result;

/// A redirect, with a `302 Found` status by default.
///
/// ```no_run
/// use laravel::http::Redirect;
///
/// # mod users { pub async fn show() {} }
/// async fn store() -> Redirect {
///     // ...
///     Redirect::route(users::show, 1).with("status", "User created!")
/// }
/// ```
#[derive(Debug)]
#[must_use = "a redirect does nothing unless it is returned"]
pub struct Redirect {
    target: Result<String>,
    status: StatusCode,
    pub(crate) flash: Flash,
    headers: PendingHeaders,
}

impl Redirect {
    super::response_headers::header_methods!(headers);

    /// Redirect to a path or URL. If the target isn't a valid header value, the response is a
    /// `500` instead.
    pub fn to(uri: impl Into<String>) -> Self {
        Self::to_built(Ok(uri.into()))
    }

    /// Redirect to a URL, or respond with the error that kept it from being built.
    pub(crate) fn to_built(target: Result<String>) -> Self {
        Self {
            target,
            status: StatusCode::FOUND,
            flash: Flash::default(),
            headers: PendingHeaders::default(),
        }
    }

    /// Respond with the given status, as a number or a [`StatusCode`], such as `303` for See
    /// Other.
    ///
    /// # Panics
    ///
    /// Panics when the number isn't a valid status code.
    #[track_caller]
    pub fn status(mut self, status: impl IntoStatusCode) -> Self {
        self.status = status.into_status_code();
        self
    }

    /// Flash data to the session along with the redirect, such as a status message for the next
    /// page.
    ///
    /// ```no_run
    /// use laravel::http::Redirect;
    ///
    /// async fn update() -> Redirect {
    ///     // ...
    ///     Redirect::back().with("status", "Profile updated!")
    /// }
    /// ```
    ///
    /// Flashing needs the session, so `with` is for routes in the `web` group. On other routes,
    /// the redirect drops the data and logs a warning. A value that can't be serialized as JSON
    /// isn't flashed and is logged as an error, as with
    /// [`Session::flash`](crate::session::Session::flash).
    pub fn with(mut self, key: impl Into<String>, value: impl Serialize) -> Self {
        self.flash.push(key, value);
        self
    }

    /// Add a fragment to the target URL, such as `comment-12` for `#comment-12`, replacing any
    /// fragment the URL already has.
    ///
    /// ```no_run
    /// use laravel::http::Redirect;
    ///
    /// # mod posts { pub async fn show() {} }
    /// async fn comment() -> Redirect {
    ///     // Store the comment...
    ///     Redirect::route(posts::show, 1).with_fragment("comment-12")
    /// }
    /// ```
    pub fn with_fragment(mut self, fragment: impl AsRef<str>) -> Self {
        let fragment = fragment.as_ref();
        if let Ok(target) = &mut self.target {
            target.truncate(target.find('#').unwrap_or(target.len()));
            target.push('#');
            target.push_str(fragment.strip_prefix('#').unwrap_or(fragment));
        }
        self
    }

    /// Respond with `301 Moved Permanently`.
    pub fn permanent(self) -> Self {
        self.status(StatusCode::MOVED_PERMANENTLY)
    }
}

impl IntoResponse for Redirect {
    fn into_response(self) -> Response {
        let target = match self.target {
            Ok(target) => target,
            Err(error) => return error.into_response(),
        };
        match HeaderValue::try_from(&target) {
            Ok(location) => {
                let mut response = self
                    .headers
                    .finish((self.status, [(header::LOCATION, location)]).into_response());
                if !self.flash.0.is_empty() {
                    response.extensions_mut().insert(self.flash);
                }
                response
            }
            Err(_) => crate::error::fail(format!("can't redirect to `{target}`: it isn't a valid header value"))
                .into_response(),
        }
    }
}
