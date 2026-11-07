//! Reporting and rendering errors.
//!
//! When a handler returns an error, the exception handler logs it if it's a failure and renders
//! it as a response: JSON for requests that expect JSON, and an error page otherwise. Configure
//! it with [`Exceptions`], and give your own error types a status with the [`Status`] derive.
//! See [Error handling](https://github.com/laravel/rust-framework/blob/main/docs/errors.md).
//!
//! # Rendering
//!
//! The exception handler renders an error where it happens, with the request as the
//! route's handler received it, so a renderer can use what middleware set up,
//! such as the session. The response then passes back out through the route's
//! middleware. Headers returned alongside an error, such as
//! `([(header::RETRY_AFTER, "60")], abort(429))`, stay on the response.
//!
//! A client error's message is the message of the error that set its status:
//! the `abort` message, or the message of the error whose type has the status.
//! [Context](crate::Error::context) is left out. A failure's message is
//! "Server Error" outside debug mode.
//!
//! An error view for the status, such as `errors/404`, takes precedence over
//! one for its class, such as `errors/4xx`. When no view matches, or the view
//! fails to render, the built-in page renders instead.
//!
//! # The debug page
//!
//! With `APP_DEBUG` on, failures render a page with the error, its type and
//! location, the errors that caused it, the route, and the request. Expected
//! outcomes, such as a `404`, render as usual. The page highlights the first
//! frame of the application's own code in the stack trace, skipping framework
//! code and the `vendor` and `target` directories, and shows a failed
//! template's source.
//!
//! Some errors point to the code that caused them: a missing view to its
//! `view(..)` or `route.view(..)` call, an unregistered service to the route
//! registration for an `Inject<T>` argument or to the `resolve::<T>()` call,
//! and an undefined database connection to the connection lookup. The stack
//! trace is the current thread's, so an error in a spawned task can't point
//! back to the code that spawned it, and a release build without debug
//! symbols may have no frames to show. Without a frame of the application's
//! own, the page shows where the error was converted, or where a panic
//! happened.
//!
//! # Panicking handlers
//!
//! A handler's panic renders as a `500`, as a returned failure does, and is
//! reported with the file and line where it happened. A panic in an error
//! renderer or error page is reported too, and answered with a built-in
//! `500`: JSON with the panic message in debug mode, whatever the request
//! accepts, and a plain "Server Error" otherwise. A panic while a streamed
//! response body is sent comes after the status, so the exception handler
//! reports it and ends the response abruptly instead.

mod boundary;
mod page;
pub(crate) mod panic;

use std::error::Error as StdError;
use std::fmt;
use std::sync::Arc;

use axum::response::{Html, IntoResponse, Response};
use http::{HeaderMap, HeaderName};
use serde_json::{Value, json};

use self::boundary::PendingError;
use crate::error::Error;
use crate::http::{IntoStatusCode, Request, StatusCode};
use crate::rate_limit::TooManyAttempts;

#[cfg(feature = "inertia")]
pub(crate) use self::boundary::RenderRequest;
pub(crate) use self::boundary::ResponseBoundary;

/// Give an error type a response status, or give each of an enum's variants one, with
/// `#[status(..)]`. When `?` converts an error of the type, the error responds with its status,
/// as with [`Exceptions::status`]. A status from [`Exceptions::status`] takes precedence.
///
/// ```
/// use laravel::exceptions::Status;
///
/// #[derive(Debug, thiserror::Error, Status)]
/// #[error("This time slot is already booked")]
/// #[status(409)]
/// pub struct BookingConflict;
///
/// #[derive(Debug, thiserror::Error, Status)]
/// pub enum PaymentError {
///     #[error("The card was declined: {reason}")]
///     #[status(402)]
///     Declined { reason: String },
///
///     #[error("The amount {0} is below the minimum")]
///     #[status(422)]
///     BelowMinimum(u64),
///
///     // No status, so a `500`...
///     #[error("the payment provider failed")]
///     Provider,
/// }
/// ```
///
/// On an enum, a `#[status(..)]` on the type is the status of variants without their own. The
/// status is a number or a [`StatusCode`]. The derive doesn't support generic types.
///
/// ```compile_fail
/// #[derive(Debug, laravel::exceptions::Status)]
/// #[status(42)]
/// struct NotAStatus;
/// ```
pub use laravel_rust_macros::Status;

#[doc(hidden)]
#[derive(Debug)]
pub struct __Status {
    pub of: fn(&Error) -> Option<(StatusCode, &(dyn StdError + 'static))>,
}
inventory::collect!(__Status);

/// A type that `#[derive(Status)]` can give a status: an error that `?` converts.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't an error type, so it can't have a status",
    label = "`Status` goes on an error type",
    note = "derive the error alongside it, as in `#[derive(Debug, thiserror::Error, Status)]` with an `#[error(\"..\")]` \
            message"
)]
pub trait __StatusError: StdError + Send + Sync + 'static {}

impl<E: StdError + Send + Sync + 'static> __StatusError for E {}

/// The status that `status` gives an error of type `E`, and the error, if `error` holds one.
#[doc(hidden)]
pub fn __status_of<E: __StatusError>(
    error: &Error,
    status: fn(&E) -> Option<StatusCode>,
) -> Option<(StatusCode, &(dyn StdError + 'static))> {
    let error = error.downcast_ref::<E>()?;

    Some((status(error)?, error))
}

/// The status an error's type derives with `#[status(..)]`, and the error of that type.
pub(crate) fn derived_status(error: &Error) -> Option<(StatusCode, &(dyn StdError + 'static))> {
    inventory::iter::<__Status>
        .into_iter()
        .find_map(|status| (status.of)(error))
}

type Renderer = Arc<dyn Fn(&Error, &Request, StatusCode) -> Option<Response> + Send + Sync>;
type Reporter = Arc<dyn Fn(&Error) + Send + Sync>;
/// Whether an error is of a type, as [`Error::is`] tells.
type Matches = fn(&Error) -> bool;
/// The error of a type inside an error, as [`Error::downcast_ref`] finds it.
type Find = fn(&Error) -> Option<&(dyn StdError + 'static)>;
type Responder = Arc<dyn Fn(crate::http::Response, &Error, &Request) -> crate::http::Response + Send + Sync>;

/// How the application reports and renders errors, configured with
/// [`ApplicationBuilder::with_exceptions`](crate::foundation::ApplicationBuilder::with_exceptions)
/// and service providers' [`Registrar::exceptions`](crate::container::Registrar::exceptions).
///
/// Later registrations take precedence. The application's registrations run
/// after every provider's, so they replace a package's status or renderer
/// for a type.
///
/// By default, the exception handler logs server errors. Errors render as JSON for
/// requests that expect JSON and as an HTML page otherwise, with full
/// details when `APP_DEBUG` is on.
///
/// ```
/// use laravel::exceptions::Exceptions;
/// use laravel::http::{IntoResponse, StatusCode};
///
/// #[derive(Debug)]
/// struct PaymentFailed;
///
/// impl std::fmt::Display for PaymentFailed {
///     fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
///         f.write_str("The payment failed")
///     }
/// }
///
/// impl std::error::Error for PaymentFailed {}
///
/// fn configure(exceptions: &mut Exceptions) {
///     exceptions
///         .status::<PaymentFailed>(StatusCode::PAYMENT_REQUIRED)
///         .render(|_: &PaymentFailed, _request, status| Some((status, "Please update your card")));
/// }
/// ```
#[derive(Clone)]
pub struct Exceptions {
    statuses: Vec<(Find, StatusCode)>,
    renderers: Vec<Renderer>,
    reporters: Vec<Reporter>,
    ignored: Vec<Matches>,
    responders: Vec<Responder>,
    dont_flash: Vec<String>,
}

impl Default for Exceptions {
    fn default() -> Self {
        let mut exceptions = Self {
            statuses: Vec::new(),
            renderers: Vec::new(),
            reporters: Vec::new(),
            ignored: Vec::new(),
            responders: Vec::new(),
            dont_flash: Vec::new(),
        };
        exceptions.renderers.push(Arc::new(crate::auth::redirect_guest));
        exceptions
            .renderers
            .push(Arc::new(crate::validation::invalid_input::render));
        exceptions.respond(|mut response, error, _request| {
            if let Some(limited) = error.downcast_ref::<TooManyAttempts>() {
                append_missing(&limited.headers(), response.headers_mut(), &[]);
            }
            response
        });
        exceptions
    }
}

impl Exceptions {
    /// Respond to errors of a type with a status, as a number or a
    /// [`StatusCode`], when `?` converts them. A status given when the error is
    /// created, such as with [`Error::new`], takes precedence. Errors with a client
    /// status, such as a `402`, are expected outcomes. They aren't reported, and they
    /// never get the debug page.
    ///
    /// ```
    /// # use laravel::exceptions::Exceptions;
    /// # #[derive(Debug)] struct PaymentFailed;
    /// # impl std::fmt::Display for PaymentFailed {
    /// #     fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("The payment failed") }
    /// # }
    /// # impl std::error::Error for PaymentFailed {}
    /// fn configure(exceptions: &mut Exceptions) {
    ///     exceptions.status::<PaymentFailed>(402);
    /// }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when the number isn't a status code.
    #[track_caller]
    pub fn status<E: StdError + Send + Sync + 'static>(&mut self, status: impl IntoStatusCode) -> &mut Self {
        let status = status.into_status_code();
        self.statuses.push((
            |error| {
                error
                    .downcast_ref::<E>()
                    .map(|error| error as &(dyn StdError + 'static))
            },
            status,
        ));
        self
    }

    /// Render errors of a type with the given function, instead of the
    /// default rendering. The function receives the error, the request, and
    /// the error's status. It returns a response, or `None` to fall back to
    /// the next renderer for the type and then the default rendering.
    ///
    /// The exception handler uses the response as it is, so give it the status, and render
    /// JSON when the request [expects it](Request::expects_json). With
    /// Inertia, render a page with `request.inertia()?.render(..)`.
    ///
    /// ```
    /// # use laravel::exceptions::Exceptions;
    /// # use laravel::http::{IntoResponse, Json};
    /// # #[derive(Debug)] struct CardDeclined;
    /// # impl std::fmt::Display for CardDeclined {
    /// #     fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("Your card was declined") }
    /// # }
    /// # impl std::error::Error for CardDeclined {}
    /// fn configure(exceptions: &mut Exceptions) {
    ///     exceptions.status::<CardDeclined>(402).render(|error: &CardDeclined, request, status| {
    ///         if request.expects_json() {
    ///             return Some((status, Json(serde_json::json!({ "message": error.to_string() }))).into_response());
    ///         }
    ///
    ///         Some((status, "Please use another card").into_response())
    ///     });
    /// }
    /// ```
    ///
    /// The exception handler tries renderers registered later first, so the
    /// application's renderers replace a package's.
    pub fn render<E, R>(
        &mut self,
        render: impl Fn(&E, &Request, StatusCode) -> Option<R> + Send + Sync + 'static,
    ) -> &mut Self
    where
        E: StdError + Send + Sync + 'static,
        R: crate::http::IntoResponse,
    {
        self.renderers.push(Arc::new(move |error, request, status| {
            render(error.downcast_ref::<E>()?, request, status).map(|response| response.into_response().into_http())
        }));
        self
    }

    /// Report errors of a type with the given function, such as to an error
    /// tracker, in addition to logging them. The function receives only failures,
    /// errors with a `5xx` status. Errors with a client status, such as a `404`,
    /// are expected outcomes and aren't reported.
    ///
    /// A reporter that panics doesn't stop the request. The exception handler logs the panic
    /// and still sends the error response.
    pub fn report<E: StdError + Send + Sync + 'static>(
        &mut self,
        report: impl Fn(&E) + Send + Sync + 'static,
    ) -> &mut Self {
        self.reporters.push(Arc::new(move |error| {
            if let Some(error) = error.downcast_ref::<E>() {
                report(error);
            }
        }));
        self
    }

    /// Report every failure with the given function, whatever its type. A reporter that
    /// panics doesn't stop the request, as with [`report`](Self::report).
    ///
    /// Failures are logged at the `error` level too, with the request's
    /// context, so a `tracing` layer added with
    /// [`with_logging`](crate::foundation::ApplicationBuilder::with_logging),
    /// such as Sentry's, receives them without a reporter.
    pub fn report_all(&mut self, report: impl Fn(&Error) + Send + Sync + 'static) -> &mut Self {
        self.reporters.push(Arc::new(report));
        self
    }

    /// Never report errors of a type. The exception handler neither logs them nor
    /// passes them to the reporters. They still render as usual.
    pub fn dont_report<E: StdError + Send + Sync + 'static>(&mut self) -> &mut Self {
        self.ignored.push(Error::is::<E>);
        self
    }

    /// Never flash these input fields as old input, by dot-notation path, in
    /// addition to `password`, `password_confirmation`, and `current_password`,
    /// which are never flashed. This applies when invalid browser forms redirect
    /// back, and to [`Redirect::with_input`](crate::http::Redirect::with_input).
    ///
    /// ```
    /// # use laravel::exceptions::Exceptions;
    /// fn configure(exceptions: &mut Exceptions) {
    ///     exceptions.dont_flash(["ssn", "card.cvc"]);
    /// }
    /// ```
    pub fn dont_flash<I, S>(&mut self, fields: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.dont_flash.extend(fields.into_iter().map(Into::into));
        self
    }

    /// Adjust every rendered error response, such as to render error pages
    /// with Inertia. The function receives the response, the error, and the
    /// request, and returns the response to send. Functions run in the order
    /// they're registered, each with the previous one's response.
    ///
    /// ```
    /// # use laravel::exceptions::Exceptions;
    /// use laravel::http::header;
    ///
    /// fn configure(exceptions: &mut Exceptions) {
    ///     exceptions.respond(|mut response, _error, _request| {
    ///         response.headers_mut().insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    ///         response
    ///     });
    /// }
    /// ```
    pub fn respond(
        &mut self,
        respond: impl Fn(crate::http::Response, &Error, &Request) -> crate::http::Response + Send + Sync + 'static,
    ) -> &mut Self {
        self.responders.push(Arc::new(respond));
        self
    }
}

impl fmt::Debug for Exceptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Exceptions")
            .field("statuses", &self.statuses.len())
            .field("renderers", &self.renderers.len())
            .field("reporters", &self.reporters.len())
            .field("ignored", &self.ignored.len())
            .field("responders", &self.responders.len())
            .field("dont_flash", &self.dont_flash)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub(crate) struct ExceptionHandler {
    exceptions: Exceptions,
    debug: bool,
}

impl ExceptionHandler {
    pub(crate) const fn new(exceptions: Exceptions, debug: bool) -> Self {
        Self { exceptions, debug }
    }

    pub(crate) fn dont_flash(&self) -> &[String] {
        &self.exceptions.dont_flash
    }

    pub(crate) fn respond(&self, error: Error, request: &Request) -> Response {
        let (status, cause) = self.status_of(&error);
        record_status(status);
        let reported = self.report_with(&error, status, false);

        let rendered = self
            .exceptions
            .renderers
            .iter()
            .rev()
            .find_map(|render| render(&error, request, status));
        let mut response = match rendered {
            Some(mut rendered) => match rendered.extensions_mut().remove::<PendingError>() {
                Some(PendingError(failed)) => self.render_failed_renderer(&failed, request),
                None => rendered,
            },
            None => self.render(&error, status, cause, request),
        };

        if let Some(headers) = error.headers() {
            append_missing(headers, response.headers_mut(), &[]);
        }

        let mut response = self
            .exceptions
            .responders
            .iter()
            .fold(crate::http::Response::from_http(response), |response, respond| {
                respond(response, &error, request)
            })
            .into_http();

        response.extensions_mut().insert(Handled {
            error: Arc::new(error),
            reported,
        });
        response
    }

    pub(super) fn render_failed_renderer(&self, failed: &Error, request: &Request) -> Response {
        let (status, cause) = self.status_of(failed);
        record_status(status);
        self.report_with(failed, status, false);

        self.render(failed, status, cause, request)
    }

    pub(crate) fn render_panic(&self, panic: Error, request: &Request) -> Response {
        let status = StatusCode::INTERNAL_SERVER_ERROR;
        let reported = self.report_with(&panic, status, false);

        let mut response = if self.debug {
            (status, axum::Json(json!({ "message": panic.to_string() }))).into_response()
        } else if request.expects_json() {
            (status, axum::Json(json!({ "message": "Server Error" }))).into_response()
        } else {
            (status, Html(page::simple(status, "Server Error"))).into_response()
        };
        response.extensions_mut().insert(Handled {
            error: Arc::new(panic),
            reported,
        });
        response
    }

    /// The status the error responds with, and the error whose type gave it, when its type did.
    fn status_of<'e>(&self, error: &'e Error) -> (StatusCode, Option<&'e (dyn StdError + 'static)>) {
        if let Some(status) = error.given_status() {
            return (status, None);
        }

        self.exceptions
            .statuses
            .iter()
            .rev()
            .find_map(|(find, status)| Some((*status, find(error)?)))
            .or_else(|| derived_status(error))
            .map_or((StatusCode::INTERNAL_SERVER_ERROR, None), |(status, cause)| {
                (status, Some(cause))
            })
    }

    fn report_with(&self, error: &Error, status: StatusCode, console_rendered: bool) -> bool {
        if !status.is_server_error() || self.exceptions.ignored.iter().any(|ignored| ignored(error)) {
            return false;
        }

        for report in &self.exceptions.reporters {
            // A reporter's panic would escape every error boundary, so log it instead...
            if let Err(panicked) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| report(error))) {
                log(&panic::into_error(&*panicked), false);
            }
        }
        log(error, console_rendered);

        true
    }

    pub(crate) fn report(&self, error: &Error) -> bool {
        self.report_with(error, self.status_of(error).0, false)
    }

    pub(crate) fn report_for_console(&self, error: &Error) {
        self.report_with(error, self.status_of(error).0, true);
    }

    fn render(
        &self,
        error: &Error,
        status: StatusCode,
        cause: Option<&(dyn StdError + 'static)>,
        request: &Request,
    ) -> Response {
        let is_failure = status.is_server_error();
        // Context is for developers, so a client error shows the message of the error that set its status...
        let message = match (is_failure, cause) {
            (true, _) if !self.debug => "Server Error".to_owned(),
            (true, _) => error.to_string(),
            (false, Some(cause)) => cause.to_string(),
            (false, None) => error.without_context().to_string(),
        };

        if request.expects_json() {
            let mut body = json!({ "message": message });

            if self.debug && is_failure {
                body["exception"] = Value::from(error.type_name());
                if let Some((file, line)) = origin(error) {
                    body["file"] = Value::from(file);
                    body["line"] = Value::from(line);
                }
                body["causes"] = error
                    .chain()
                    .skip(1)
                    .map(|cause| Value::from(cause.to_string()))
                    .collect();
            }

            return (status, axum::Json(body)).into_response();
        }

        if self.debug && is_failure {
            return (status, Html(page::debug(error, status, request))).into_response();
        }

        if let Some(pages) = request.extension::<ErrorPages>() {
            return (pages.0)(status, &message);
        }

        error_view(status, &message).map_or_else(
            || (status, Html(page::simple(status, &message))).into_response(),
            |page| crate::http::IntoResponse::into_response((status, page)).into_http(),
        )
    }
}

/// Give the request's head the error page's metadata, whichever renderer draws the page.
fn record_status(status: StatusCode) {
    if let Some(context) = crate::context::Context::current() {
        context.change_head(|request| request.status = Some(status));
    }
}

fn origin(error: &Error) -> Option<(&str, u32)> {
    if let Some(location) = error.location() {
        return Some((location.file(), location.line()));
    }

    let location = error.downcast_ref::<panic::Panic>()?.location()?;

    Some((&location.file, location.line))
}

pub(crate) fn log(error: &Error, console_rendered: bool) {
    let causes: Vec<String> = error.chain().skip(1).map(ToString::to_string).collect();
    tracing::error!(
        error = %error,
        r#type = error.type_name(),
        location = error.location().map(tracing::field::display),
        ?causes,
        console_rendered,
        "error reported"
    );
}

fn error_view(status: StatusCode, message: &str) -> Option<crate::view::Html> {
    crate::context::Context::current()?;

    let class = if status.is_server_error() { "5xx" } else { "4xx" };
    let name = [format!("errors.{}", status.as_u16()), format!("errors.{class}")]
        .into_iter()
        .find(|name| crate::view::exists(name))?;

    let data = crate::view::data! { status => status.as_u16(), message => message };
    match crate::view::view(name.as_str(), data).render() {
        Ok(page) => Some(page),
        Err(error) => {
            tracing::error!(%error, view = name, "the error page couldn't be rendered");
            None
        }
    }
}

#[derive(Clone)]
pub(crate) struct ErrorPages(pub(crate) Arc<RenderPage>);

pub(crate) type RenderPage = dyn Fn(StatusCode, &str) -> Response + Send + Sync;

#[derive(Debug, Clone)]
pub(crate) struct Handled {
    pub(crate) error: Arc<Error>,
    pub(crate) reported: bool,
}

// Not `Debug`, since formatting the reports under their lock would format application errors...
#[derive(Clone, Default)]
pub(crate) struct RecordReports(pub(crate) Arc<std::sync::Mutex<Vec<Arc<Error>>>>);

pub(super) fn append_missing(headers: &HeaderMap, response: &mut HeaderMap, skipped: &[HeaderName]) {
    for name in headers.keys() {
        if !response.contains_key(name) && !skipped.contains(name) {
            for value in headers.get_all(name) {
                response.append(name.clone(), value.clone());
            }
        }
    }
}
