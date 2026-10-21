//! Reporting and rendering errors.

mod page;
pub(crate) mod panic;

use std::convert::Infallible;
use std::error::Error as StdError;
use std::fmt;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::Body;
use axum::response::{Html, IntoResponse, Response};
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use http::{HeaderMap, HeaderName, header};
use serde_json::{Value, json};
use tower::{Layer, Service};

use crate::error::{Error, abort};
use crate::http::file::PendingFile;
use crate::http::{IntoStatusCode, Request, StatusCode};
use crate::validation::InvalidInput;

/// Give an error type a response status, or give each of an enum's variants one, with
/// `#[status(..)]`. Errors of the type respond with their status when they're converted with
/// `?`, as with [`Exceptions::status`], which takes precedence.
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
///     #[error("The payment provider failed")]
///     Provider,
/// }
/// ```
///
/// On an enum, a `#[status(..)]` on the type is the status of variants without their own. The
/// status is a number or a [`StatusCode`]. Generic types aren't supported.
///
/// ```compile_fail
/// #[derive(Debug, laravel::exceptions::Status)]
/// #[status(42)]
/// struct NotAStatus;
/// ```
pub use laravel_omega_macros::Status;

#[doc(hidden)]
pub use inventory as __inventory;

#[doc(hidden)]
pub struct __Status {
    pub of: fn(&Error) -> Option<StatusCode>,
}
inventory::collect!(__Status);

/// The status that a `#[derive(Status)]` type gives the error, if it's one of those types.
fn derived_status(error: &Error) -> Option<StatusCode> {
    inventory::iter::<__Status>
        .into_iter()
        .find_map(|status| (status.of)(error))
}

type Renderer = Arc<dyn Fn(&Error, &Request, StatusCode) -> Option<Response> + Send + Sync>;
type Reporter = Arc<dyn Fn(&Error) + Send + Sync>;
type Matches = Arc<dyn Fn(&Error) -> bool + Send + Sync>;
type Responder = Arc<dyn Fn(Response, &Error, &Request) -> Response + Send + Sync>;

/// How the application reports and renders errors, configured with
/// [`ApplicationBuilder::with_exceptions`](crate::foundation::ApplicationBuilder::with_exceptions)
/// and service providers' [`Registrar::exceptions`](crate::container::Registrar::exceptions).
///
/// Later registrations take precedence: the application's, which run after
/// every provider's, replace a package's status or renderer for a type.
///
/// By default, server errors are logged, and errors render as JSON for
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
    /// Checked last first, so a later mapping for a type replaces an earlier one.
    statuses: Vec<(Matches, StatusCode)>,
    /// Checked last first, like `statuses`.
    renderers: Vec<Renderer>,
    reporters: Vec<Reporter>,
    ignored: Vec<Matches>,
    responders: Vec<Responder>,
}

impl Default for Exceptions {
    fn default() -> Self {
        let mut exceptions = Self {
            statuses: Vec::new(),
            renderers: Vec::new(),
            reporters: Vec::new(),
            ignored: Vec::new(),
            responders: Vec::new(),
        };
        exceptions.status::<InvalidInput>(StatusCode::UNPROCESSABLE_ENTITY);
        exceptions
    }
}

impl Exceptions {
    /// Respond to errors of a type with a status, as a number or a
    /// [`StatusCode`], when they're converted with `?` rather than created
    /// with one. Errors with a client status, such as a `402`, are expected
    /// outcomes: they aren't reported, and never get the debug page.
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
        self.statuses.push((Arc::new(Error::is::<E>), status));
        self
    }

    /// Render errors of a type with the given function, instead of the
    /// default rendering. It receives the error, the request and the
    /// error's status, and returns a response, or `None` to fall back to
    /// the next renderer for the type, then the default rendering.
    ///
    /// The response is used as it is, so give it the status, and render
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
    /// Renderers registered later are tried first, so the application's
    /// replace a package's.
    pub fn render<E, R>(
        &mut self,
        render: impl Fn(&E, &Request, StatusCode) -> Option<R> + Send + Sync + 'static,
    ) -> &mut Self
    where
        E: StdError + Send + Sync + 'static,
        R: IntoResponse,
    {
        self.renderers.push(Arc::new(move |error, request, status| {
            render(error.downcast_ref::<E>()?, request, status).map(IntoResponse::into_response)
        }));
        self
    }

    /// Report errors of a type with the given function, such as to an error
    /// tracker, in addition to logging them. Only failures are reported:
    /// errors with a client status, such as a `404`, are expected outcomes.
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

    /// Report every failure with the given function, whatever its type.
    ///
    /// Failures are logged at the `error` level too, with the request's
    /// context, so a `tracing` layer added with
    /// [`with_logging`](crate::foundation::ApplicationBuilder::with_logging),
    /// such as Sentry's, receives them without a reporter.
    pub fn report_all(&mut self, report: impl Fn(&Error) + Send + Sync + 'static) -> &mut Self {
        self.reporters.push(Arc::new(report));
        self
    }

    /// Never report errors of a type: they're neither logged nor passed to
    /// the reporters.
    pub fn dont_report<E: StdError + Send + Sync + 'static>(&mut self) -> &mut Self {
        self.ignored.push(Arc::new(Error::is::<E>));
        self
    }

    /// Adjust every rendered error response, such as to render error pages
    /// with Inertia.
    pub fn respond(
        &mut self,
        respond: impl Fn(Response, &Error, &Request) -> Response + Send + Sync + 'static,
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
            .finish_non_exhaustive()
    }
}

/// Reports and renders errors with the application's [`Exceptions`].
#[derive(Debug)]
pub(crate) struct ExceptionHandler {
    exceptions: Exceptions,
    debug: bool,
}

impl ExceptionHandler {
    pub(crate) const fn new(exceptions: Exceptions, debug: bool) -> Self {
        Self { exceptions, debug }
    }

    /// Report the error, then render it as a response, which keeps it as
    /// [`Handled`] for tests.
    pub(crate) fn respond(&self, error: Arc<Error>, request: &Request) -> Response {
        let status = self.status_of(&error);
        let reported = self.report_with(&error, status, false);

        let rendered = self
            .exceptions
            .renderers
            .iter()
            .rev()
            .find_map(|render| render(&error, request, status));
        let mut response = match rendered {
            Some(mut rendered) => match rendered.extensions_mut().remove::<PendingError>() {
                // A renderer that fails, such as with a broken view, gets the built-in page instead...
                Some(PendingError(failed)) => {
                    let status = self.status_of(&failed);
                    self.report_with(&failed, status, false);
                    self.render(&failed, status, request)
                }
                None => rendered,
            },
            None => self.render(&error, status, request),
        };

        if let Some(headers) = error.headers() {
            append_missing(headers, response.headers_mut(), &[]);
        }

        let mut response = self
            .exceptions
            .responders
            .iter()
            .fold(response, |response, respond| respond(response, &error, request));

        response.extensions_mut().insert(Handled { error, reported });
        response
    }

    /// The status the error was given, or else the one configured for its type, or else the one
    /// its type derives, or else a `500`.
    fn status_of(&self, error: &Error) -> StatusCode {
        error
            .given_status()
            .or_else(|| {
                self.exceptions
                    .statuses
                    .iter()
                    .rev()
                    .find_map(|(matches, status)| matches(error).then_some(*status))
            })
            .or_else(|| derived_status(error))
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
    }

    /// Report a failure: log it, and pass it to the reporters. Only errors
    /// with a server status are failures: others, such as a `404` or
    /// invalid input, are expected outcomes, so they aren't reported.
    fn report_with(&self, error: &Error, status: StatusCode, console_rendered: bool) -> bool {
        if !status.is_server_error() || self.exceptions.ignored.iter().any(|ignored| ignored(error)) {
            return false;
        }

        for report in &self.exceptions.reporters {
            report(error);
        }
        log(error, console_rendered);

        true
    }

    /// Report the error, if it's a failure, without rendering it. Returns
    /// whether it was reported.
    pub(crate) fn report(&self, error: &Error) -> bool {
        self.report_with(error, self.status_of(error), false)
    }

    pub(crate) fn report_for_console(&self, error: &Error) -> bool {
        self.report_with(error, self.status_of(error), true)
    }

    fn render(&self, error: &Error, status: StatusCode, request: &Request) -> Response {
        let is_failure = status.is_server_error();
        let message = if is_failure && !self.debug {
            "Server Error".to_owned()
        } else {
            error.to_string()
        };

        if status == StatusCode::UNPROCESSABLE_ENTITY
            && let Some(invalid) = error.downcast_ref::<InvalidInput>()
            && !request.expects_json()
            && request.session().is_ok()
        {
            let input = crate::context::Context::current().and_then(|context| context.form_input());

            return crate::Redirect::back()
                .with_errors(invalid)
                .with_input(input.as_deref().unwrap_or_else(|| request.all()))
                .into_response();
        }

        if request.expects_json() {
            let mut body = json!({ "message": message });

            if let Some(invalid) = error.downcast_ref::<InvalidInput>() {
                body["errors"] = json!(invalid);
            }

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
            |page| (status, page).into_response(),
        )
    }
}

/// Report a failure and carry on: for an error the application can recover
/// from, but someone should know about.
///
/// ```no_run
/// # struct Product;
/// # async fn fetch_recommendations() -> anyhow::Result<Vec<Product>> { Ok(vec![]) }
/// async fn recommendations() -> Vec<Product> {
///     fetch_recommendations().await.unwrap_or_else(|error| {
///         laravel::report(error);
///         Vec::new()
///     })
/// }
/// ```
///
/// It's reported as a failed request's error is: logged, with the request's
/// fields and [context](crate::context::add), and passed to the
/// [reporters](Exceptions::report_all), unless it's an expected outcome,
/// such as a `404`, or of a type the application
/// [doesn't report](Exceptions::dont_report). Outside the application, such
/// as in a task spawned without its [`Context`](crate::context::Context),
/// it's only logged.
#[track_caller]
pub fn report(error: impl Into<Error>) {
    let error = error.into();

    match crate::context::Context::current() {
        Some(context) => context.report(error),
        None => log(&error, false),
    }
}

/// Where the error was made, or else where it panicked: its file, as the
/// compiler recorded it, and line.
fn origin(error: &Error) -> Option<(&str, u32)> {
    if let Some(location) = error.location() {
        return Some((location.file(), location.line()));
    }

    let location = error.downcast_ref::<panic::Panic>()?.location()?;

    Some((&location.file, location.line))
}

/// Log a failure.
fn log(error: &Error, console_rendered: bool) {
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

/// The application's own page for an error: the view
/// `errors.{status}`, such as `resources/views/errors/404.html`, or else
/// `errors.4xx` or `errors.5xx`, given `status` and `message`. A page that
/// fails to render is logged, and the built-in page used instead, rather
/// than one error hiding another.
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

/// Renders the error pages of the requests it's added to, such as Inertia
/// pages: from a status and the message for the user.
#[derive(Clone)]
pub(crate) struct ErrorPages(pub(crate) Arc<RenderPage>);

/// Renders an error page from its status and the message for the user.
pub(crate) type RenderPage = dyn Fn(StatusCode, &str) -> Response + Send + Sync;

/// An error the exception handler handled, kept on its response, so tests
/// can see what went wrong, and whether it was reported.
#[derive(Debug, Clone)]
pub(crate) struct Handled {
    pub(crate) error: Arc<Error>,
    pub(crate) reported: bool,
}

/// Marks a test request, whose context keeps the errors it reports with
/// [`report`], for the test client's report assertions.
#[derive(Debug, Clone, Default)]
pub(crate) struct RecordReports(pub(crate) Arc<std::sync::Mutex<Vec<Arc<Error>>>>);

/// The request an Inertia page's handler got, kept on the page by the
/// nearest [`ResponseBoundary`], so a prop that fails is rendered with it.
#[cfg(feature = "inertia")]
#[derive(Clone)]
pub(crate) struct RenderRequest(pub(crate) Arc<http::request::Parts>);

/// An error waiting to be rendered by the nearest [`ResponseBoundary`].
/// Response extensions must be `Clone`, hence the `Arc`.
#[derive(Clone)]
struct PendingError(Arc<Error>);

/// Returning an error from a handler responds with its status; the error
/// boundary around the handler then reports and renders it.
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let mut response = Response::new(Body::empty());
        *response.status_mut() = self.status();
        response.extensions_mut().insert(PendingError(Arc::new(self)));
        response
    }
}

/// Finishes the responses the service it wraps leaves for it: it renders
/// errors, and serves files, which both need the request.
///
/// Errors are rendered where they happen, and every
/// middleware outside sees the finished response. A route with middleware
/// of its own has one right around its handler, so the handler's errors and
/// files are finished with the request as the handler got it. Every route
/// has one just inside its group's middleware, for what the route's own
/// middleware return, rendered with everything the group's middleware added
/// to the request (such as the session). The kernel has one too, for
/// everything else.
#[derive(Clone)]
pub(crate) struct ResponseBoundary {
    handler: Arc<ExceptionHandler>,
}

impl ResponseBoundary {
    pub(crate) const fn new(handler: Arc<ExceptionHandler>) -> Self {
        Self { handler }
    }
}

impl<S> Layer<S> for ResponseBoundary {
    type Service = ResponseBoundaryService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        ResponseBoundaryService {
            inner,
            handler: Arc::clone(&self.handler),
        }
    }
}

#[derive(Clone)]
pub(crate) struct ResponseBoundaryService<S> {
    inner: S,
    handler: Arc<ExceptionHandler>,
}

impl<S> Service<axum::extract::Request> for ResponseBoundaryService<S>
where
    S: Service<axum::extract::Request, Response = Response, Error = Infallible> + Clone + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = Response;
    type Error = Infallible;
    type Future = BoxFuture<'static, Result<Response, Infallible>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: axum::extract::Request) -> Self::Future {
        let ready = self.inner.clone();
        let mut inner = std::mem::replace(&mut self.inner, ready);
        let handler = Arc::clone(&self.handler);

        Box::pin(async move {
            let (parts, body) = request.into_parts();
            let snapshot = parts.clone();

            // Render panics here so outer middleware see the finished response...
            let request = axum::extract::Request::from_parts(parts, body);
            let handled = AssertUnwindSafe(async move { inner.call(request).await })
                .catch_unwind()
                .await;
            let mut response = match handled {
                Ok(response) => response?,
                Err(panic) => panic::into_error(&*panic).into_response(),
            };

            if let Some(PendingFile(file)) = response.extensions_mut().remove::<PendingFile>() {
                let request = axum::extract::Request::from_parts(snapshot.clone(), Body::empty());

                match file.serve(request).await {
                    Some(mut served) => {
                        keep_headers(response.headers(), served.headers_mut());
                        crate::http::response_headers::apply(served.headers_mut(), file.headers());
                        return Ok(served);
                    }
                    None => {
                        response.extensions_mut().insert(PendingError(Arc::new(abort(404))));
                    }
                }
            }

            let Some(PendingError(error)) = response.extensions_mut().remove::<PendingError>() else {
                // Preserve the handler's request for prop failures rendered later by Inertia middleware...
                #[cfg(feature = "inertia")]
                if ::inertia::axum::is_render(&response) && response.extensions().get::<RenderRequest>().is_none() {
                    response.extensions_mut().insert(RenderRequest(Arc::new(snapshot)));
                }

                return Ok(response);
            };

            let request = Request::from_http(axum::extract::Request::from_parts(snapshot, Body::empty()));
            let mut rendered = handler.respond(error, &request);
            keep_headers(response.headers(), rendered.headers_mut());

            Ok(rendered)
        })
    }
}

/// Keep the headers a placeholder gained on its way to the boundary, such
/// as from the handler's `([("retry-after", "60")], abort(429))`, in the
/// response that replaces it. The response's
/// own headers win, and those describing the placeholder's empty body
/// aren't kept, since it isn't the body that's sent.
fn keep_headers(placeholder: &HeaderMap, response: &mut HeaderMap) {
    const BODY_HEADERS: [HeaderName; 5] = [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::CONTENT_ENCODING,
        header::CONTENT_RANGE,
        header::TRANSFER_ENCODING,
    ];

    append_missing(placeholder, response, &BODY_HEADERS);
}

/// Append every value of each header the response doesn't have of its own,
/// except the skipped ones.
fn append_missing(headers: &HeaderMap, response: &mut HeaderMap, skipped: &[HeaderName]) {
    for name in headers.keys() {
        if !response.contains_key(name) && !skipped.contains(name) {
            for value in headers.get_all(name) {
                response.append(name.clone(), value.clone());
            }
        }
    }
}
