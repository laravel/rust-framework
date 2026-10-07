//! Redirect responses.

use crate::http::response_headers::PendingHeaders;
use axum::response::{IntoResponse, Response};
use http::{HeaderValue, StatusCode, header};
use serde::Serialize;
use serde_json::Value;

use super::IntoStatusCode;
use crate::context::Context;
use crate::error::{Error, Result};
use crate::routing::RouteHandler;
use crate::session::Flash;
use crate::url::RouteParams;
use crate::url::route;
use crate::validation::InvalidInput;

/// A redirect, with a `302 Found` status by default.
///
/// ```no_run
/// use laravel::Redirect;
///
/// # mod users { pub async fn show() {} }
/// async fn store() -> laravel::Result<Redirect> {
///     // ...
///     Redirect::route(users::show, 1)
/// }
/// ```
#[derive(Debug)]
#[must_use = "a redirect does nothing unless it is returned"]
pub struct Redirect {
    target: String,
    status: StatusCode,
    flash: Vec<(String, Value)>,
    headers: PendingHeaders,
}

impl Redirect {
    super::response_headers::header_methods!();

    /// Redirect to a path or URL.
    pub fn to(uri: impl Into<String>) -> Self {
        Self {
            target: uri.into(),
            status: StatusCode::FOUND,
            flash: Vec::new(),
            headers: PendingHeaders::default(),
        }
    }

    /// Redirect to the route a handler handles. Return it from a handler
    /// that returns `laravel::Result<Redirect>`, or use `?`.
    ///
    /// # Errors
    ///
    /// Fails as [`route`] does: when the handler handles no route, or
    /// routes with different URIs, or when a parameter is missing.
    ///
    /// # Panics
    ///
    /// Panics outside of the application: see [`Context`].
    #[track_caller]
    pub fn route<H, T>(handler: H, parameters: impl RouteParams) -> Result<Self>
    where
        H: RouteHandler<T>,
    {
        route(handler, parameters).map(Self::to)
    }

    /// Redirect back to the previous page: the request's `Referer`, or else
    /// the last page the session saw, or else the home page, as PHP
    /// Laravel's `back()` does.
    ///
    /// # Panics
    ///
    /// Panics outside of the application: see [`Context`].
    #[track_caller]
    pub fn back() -> Self {
        let context = Context::expect("Redirect::back()");

        let previous = context
            .referer()
            .map(str::to_owned)
            .or_else(|| context.session()?.previous_url());

        Self::to(previous.unwrap_or_else(|| format!("{}/", context.root())))
    }

    /// Respond with the given status, as a number or a [`StatusCode`],
    /// such as `303` for See Other.
    ///
    /// # Panics
    ///
    /// Panics when the number isn't a status code.
    #[track_caller]
    pub fn status(mut self, status: impl IntoStatusCode) -> Self {
        self.status = status.into_status_code();
        self
    }

    /// Flash data to the session along with the redirect, such as a status
    /// message for the next page: PHP Laravel's `->with(..)`.
    ///
    /// ```no_run
    /// use laravel::Redirect;
    ///
    /// async fn update() -> Redirect {
    ///     // ...
    ///     Redirect::back().with("status", "Profile updated!")
    /// }
    /// ```
    ///
    /// It needs the session, so it's for routes in the `web` group. Elsewhere
    /// the data is dropped, with a warning in the log. A value that can't be
    /// serialized as JSON is logged as an error and not flashed, as with
    /// [`Session::flash`](crate::session::Session::flash).
    pub fn with(mut self, key: impl Into<String>, value: impl Serialize) -> Self {
        let key = key.into();

        match serde_json::to_value(value) {
            Ok(value) => self.flash.push((key, value)),
            Err(error) => tracing::error!(%error, key, "failed to serialize data flashed with a redirect"),
        }
        self
    }

    /// Flash validation messages for the next page, shared by views and Inertia.
    /// Requires a session, as [`with`](Self::with) does.
    pub fn with_errors(self, errors: impl std::borrow::Borrow<InvalidInput>) -> Self {
        self.with("errors", errors.borrow().errors())
    }

    /// Flash old form input, excluding password fields.
    pub fn with_input(self, input: &serde_json::Map<String, Value>) -> Self {
        self.with("_old_input", crate::validation::old_input(input))
    }

    /// Respond with `301 Moved Permanently`.
    pub fn permanent(self) -> Self {
        self.status(StatusCode::MOVED_PERMANENTLY)
    }

    /// The URL being redirected to.
    pub fn target(&self) -> &str {
        &self.target
    }
}

impl IntoResponse for Redirect {
    fn into_response(self) -> Response {
        match HeaderValue::try_from(&self.target) {
            Ok(location) => {
                let mut response = self
                    .headers
                    .finish((self.status, [(header::LOCATION, location)]).into_response());
                if !self.flash.is_empty() {
                    response.extensions_mut().insert(Flash(self.flash));
                }
                response
            }
            Err(_) => Error::msg(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Can't redirect to `{}`: it isn't a valid header value", self.target),
            )
            .into_response(),
        }
    }
}

crate::http::response_headers::pending_headers!(Redirect);
