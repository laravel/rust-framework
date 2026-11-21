use crate::http::{IntoResponse, Response};
use http::{HeaderValue, StatusCode, header};
use serde::Serialize;
use serde_json::Value;

use super::IntoStatusCode;
use super::response_headers::PendingHeaders;
use crate::context::{Context, Internals};
use crate::error::Result;
use crate::routing::RouteHandler;
use crate::session::{Flash, Session};
use crate::url::{RouteParams, route};
use crate::validation::InvalidInput;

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
    flash: Flash,
    headers: PendingHeaders,
}

impl Redirect {
    super::response_headers::header_methods!(headers);

    /// Redirect to a path or URL. A target that isn't a valid header value responds with a
    /// `500` instead.
    pub fn to(uri: impl Into<String>) -> Self {
        Self {
            target: Ok(uri.into()),
            status: StatusCode::FOUND,
            flash: Flash::default(),
            headers: PendingHeaders::default(),
        }
    }

    /// Redirect to the route a handler handles, with parameters as [`route`] takes them.
    ///
    /// When the URL can't be built, such as when the handler handles no route
    /// or a parameter is missing, the response is that error instead. The
    /// exception handler reports and renders it like an error returned with `?`.
    ///
    /// # Panics
    ///
    /// Panics outside an application context.
    #[track_caller]
    pub fn route<H, T>(handler: H, parameters: impl RouteParams) -> Self
    where
        H: RouteHandler<T>,
    {
        Self {
            target: route(handler, parameters),
            ..Self::to(String::new())
        }
    }

    /// Redirect to the page a guest tried to visit before [`Authenticate`](crate::auth::Authenticate)
    /// sent them to log in, or else to the route a handler handles, with parameters as [`route`]
    /// takes them. Each intended page is used once.
    ///
    /// ```no_run
    /// use laravel::http::Redirect;
    ///
    /// # mod dashboard { pub async fn show() {} }
    /// async fn login() -> Redirect {
    ///     // Log the user in...
    ///     Redirect::intended(dashboard::show, ())
    /// }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics outside an application context.
    #[track_caller]
    pub fn intended<H, T>(fallback: H, parameters: impl RouteParams) -> Self
    where
        H: RouteHandler<T>,
    {
        let intended = Session::of(&Context::expect("Redirect::intended()"))
            .and_then(|session| session.pull::<String>(crate::auth::INTENDED));

        match intended {
            Some(url) => Self::to(url),
            None => Self::route(fallback, parameters),
        }
    }

    /// Redirect back to the previous page: the request's `Referer`, or else the last page the
    /// session saw, or else the application's URL.
    ///
    /// # Panics
    ///
    /// Panics outside an application context.
    #[track_caller]
    pub fn back() -> Self {
        let context = Context::expect("Redirect::back()");

        let previous = context
            .request()
            .and_then(|request| request.referer())
            .map(str::to_owned)
            .or_else(|| Session::of(&context)?.previous_url());

        Self::to(previous.unwrap_or_else(|| format!("{}/", context.origin())))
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
    /// message for the next page.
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
    /// It needs the session, so it's for routes in the `web` group. Elsewhere
    /// the data is dropped, with a warning in the log. A value that can't be
    /// serialized as JSON is logged as an error and not flashed, as with
    /// [`Session::flash`](crate::session::Session::flash).
    pub fn with(mut self, key: impl Into<String>, value: impl Serialize) -> Self {
        self.flash.push(key, value);
        self
    }

    /// Flash validation messages for the next page, which views and Inertia pages read as
    /// `errors`. Requires a session, as [`with`](Self::with) does.
    ///
    /// The messages are kept by their [form](InvalidInput::for_form). Errors for
    /// different forms are flashed together, and errors for the same form replace
    /// the ones before them.
    pub fn with_errors(mut self, errors: impl std::borrow::Borrow<InvalidInput>) -> Self {
        let errors = errors.borrow();
        let messages = serde_json::json!(errors.errors());

        if let Some((_, Value::Object(forms))) = self.flash.0.iter_mut().find(|(key, _)| key == "errors") {
            forms.insert(errors.form().to_owned(), messages);
            return self;
        }
        self.with("errors", serde_json::json!({ errors.form(): messages }))
    }

    /// Flash old form input for the next page's [`old`](crate::http::Request::old), without the
    /// top-level `password`, `password_confirmation`, and `current_password` fields or the fields
    /// given to [`Exceptions::dont_flash`](crate::exceptions::Exceptions::dont_flash).
    pub fn with_input(self, input: &serde_json::Map<String, Value>) -> Self {
        let mut input = input.clone();
        for name in crate::validation::PASSWORD_FIELDS {
            input.remove(name);
        }
        if let Some(context) = crate::context::Context::current() {
            for path in context.part::<crate::exceptions::ExceptionHandler>().dont_flash() {
                crate::http::input::forget(&mut input, path);
            }
        }
        self.with("_old_input", input)
    }

    /// Add a fragment to the target URL, such as `comment-12` for `#comment-12`, replacing any
    /// fragment it has.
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
