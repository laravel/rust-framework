//! Errors and helpers for returning HTTP failures.

use std::any::type_name;
use std::backtrace::{Backtrace, BacktraceStatus};
use std::error::Error as StdError;
use std::fmt;
use std::panic::Location;
use std::sync::Arc;

use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};

use crate::http::IntoStatusCode;

/// A `Result` whose error renders as an HTTP response.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// An error that can be returned from handlers and middleware.
///
/// Any error converts into it with `?`, as a `500 Internal Server Error`,
/// unless the application [maps its type to a status](crate::exceptions::Exceptions::status).
/// That includes [`anyhow::Error`], so context added with anyhow's
/// `Context` trait shows on the debug page and in the logs:
///
/// ```no_run
/// use anyhow::Context;
///
/// async fn license() -> laravel::Result<String> {
///     let license = tokio::fs::read_to_string("license.txt")
///         .await
///         .context("The license can't be read")?;
///
///     Ok(license)
/// }
/// ```
///
/// HTTP errors with another status come from [`abort`] and friends. Errors
/// are reported and rendered by the application's
/// [exception handler](crate::exceptions::Exceptions).
///
/// An error does nothing until it's returned.
/// `laravel::abort(403);` on its own doesn't stop the handler, so it's a
/// warning. The [`abort!`](crate::abort!) macro returns it for you:
///
/// ```compile_fail
/// #![deny(unused_must_use)]
///
/// fn update(authorized: bool) -> laravel::Result<()> {
///     if !authorized {
///         laravel::abort(403); // Use `laravel::abort!(403);` to return the error...
///     }
///     Ok(())
/// }
/// ```
#[must_use = "an error does nothing unless it's returned: use `laravel::abort!(403)`, or `return Err(..)`"]
#[derive(Clone)]
pub struct Error {
    inner: Arc<anyhow::Error>,
    /// Boot context is separate so shared failures retain the original cause.
    boot_context: Vec<Message>,
    type_name: &'static str,
    /// `None` for errors converted with `?`, whose status comes from their type.
    status: Option<StatusCode>,
    headers: Option<Box<HeaderMap>>,
    /// `None` for panics, whose message says where they happened.
    location: Option<&'static Location<'static>>,
    pub(crate) trace: Option<Arc<backtrace::Backtrace>>,
}

impl Error {
    /// Wrap an error, responding with the given status, as a number or a
    /// [`StatusCode`]: `Error::new(402, PaymentFailed)`.
    ///
    /// # Panics
    ///
    /// Panics when the number isn't a status code.
    #[track_caller]
    pub fn new<E>(status: impl IntoStatusCode, error: E) -> Self
    where
        E: Into<anyhow::Error>,
    {
        Self {
            status: Some(status.into_status_code()),
            ..Self::from_error(error)
        }
    }

    #[track_caller]
    fn from_error<E>(error: E) -> Self
    where
        E: Into<anyhow::Error>,
    {
        Self {
            inner: Arc::new(error.into()),
            boot_context: Vec::new(),
            type_name: type_name::<E>(),
            status: None,
            headers: None,
            location: Some(Location::caller()),
            // Capture before the caller unwinds; resolve symbols only when rendering a debug page...
            trace: crate::context::Context::current()
                .filter(|context| context.config().app.debug)
                .map(|_| Arc::new(backtrace::Backtrace::new_unresolved())),
        }
    }

    /// An error with a message, responding with the given status.
    ///
    /// # Panics
    ///
    /// Panics when the number isn't a status code.
    #[track_caller]
    pub fn msg(status: impl IntoStatusCode, message: impl Into<String>) -> Self {
        Self::new(status, Message(message.into()))
    }

    /// Send a header with the error's response, such as `Retry-After` with
    /// a `429`, or `WWW-Authenticate` with a `401`:
    ///
    /// ```
    /// use laravel::http::header;
    ///
    /// # fn limit() -> laravel::Result<()> {
    /// return Err(laravel::abort(429).with_header(header::RETRY_AFTER, "60"));
    /// # }
    /// ```
    ///
    /// The header is sent however the error is rendered, unless the
    /// response already has one of its own.
    ///
    /// # Panics
    ///
    /// Panics when the name or value isn't a valid header.
    #[track_caller]
    pub fn with_header<K, V>(mut self, name: K, value: V) -> Self
    where
        K: TryInto<HeaderName>,
        K::Error: fmt::Debug,
        V: TryInto<HeaderValue>,
        V::Error: fmt::Debug,
    {
        let name = name.try_into().expect("a valid header name");
        let value = value.try_into().expect("a valid header value");

        self.headers.get_or_insert_default().append(name, value);

        self
    }

    /// The status the error was given, such as by [`abort`] or [`Error::new`],
    /// or else a `500`. A status the application maps the error's type to
    /// applies when the error is rendered, so the response has it, not this.
    #[must_use]
    pub fn status(&self) -> StatusCode {
        self.status.unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
    }

    /// The status the error was given, if any.
    pub(crate) const fn given_status(&self) -> Option<StatusCode> {
        self.status
    }

    /// The headers to send with the error's response.
    pub(crate) fn headers(&self) -> Option<&HeaderMap> {
        self.headers.as_deref()
    }

    /// Whether this contains an [`HttpError`] from an abort helper.
    /// Reporting depends on the status: `abort(500)` is still a failure.
    #[must_use]
    pub fn is_http(&self) -> bool {
        self.is::<HttpError>()
    }

    /// The error's diagnostic type name as it was converted: an error from
    /// anyhow is an `anyhow::Error`. As with [`std::any::type_name`], the exact
    /// spelling can change between Rust versions; use [`Self::is`] for identity.
    #[must_use]
    pub const fn type_name(&self) -> &'static str {
        self.type_name
    }

    /// Whether the error is of the given type. Context added with anyhow
    /// doesn't hide it: an `io::Error` with context is still an `io::Error`.
    #[must_use]
    pub fn is<E>(&self) -> bool
    where
        E: fmt::Display + fmt::Debug + Send + Sync + 'static,
    {
        self.inner.is::<E>()
    }

    /// The error as the given type, if it is one, as with [`is`](Self::is).
    #[must_use]
    pub fn downcast_ref<E>(&self) -> Option<&E>
    where
        E: fmt::Display + fmt::Debug + Send + Sync + 'static,
    {
        self.inner.downcast_ref()
    }

    /// The error and the errors that caused it, outermost first, starting
    /// with startup context or any context added with anyhow.
    pub fn chain(&self) -> impl Iterator<Item = &(dyn StdError + 'static)> {
        self.boot_context
            .iter()
            .rev()
            .map(|context| context as &(dyn StdError + 'static))
            .chain(self.inner.chain())
    }

    /// Add startup context without replacing the cause or its location.
    pub(crate) fn for_boot(mut self, context: String) -> Self {
        self.boot_context.push(Message(context));
        self.status = Some(StatusCode::INTERNAL_SERVER_ERROR);
        self.headers = None;

        self
    }

    /// Where the error was made: the `?` that converted it, or the call to
    /// [`abort`] or [`Error::new`]. Unlike a [backtrace](Self::backtrace),
    /// it costs nothing to keep. A handler's panic has none, since its
    /// message says where it happened.
    #[must_use]
    pub const fn location(&self) -> Option<&'static Location<'static>> {
        self.location
    }

    /// An error with no location of its own.
    pub(crate) fn without_location(mut self) -> Self {
        self.location = None;
        self.trace = None;

        self
    }

    /// Where the error was created, when backtraces are enabled with the
    /// `RUST_BACKTRACE` or `RUST_LIB_BACKTRACE` environment variables.
    #[must_use]
    pub fn backtrace(&self) -> Option<&Backtrace> {
        let backtrace = self.inner.backtrace();

        (backtrace.status() == BacktraceStatus::Captured).then_some(backtrace)
    }
}

/// Anything anyhow converts converts with `?`: every error type, and
/// `anyhow::Error` itself.
impl<E> From<E> for Error
where
    E: Into<anyhow::Error>,
{
    // `?` passes its own location to `from`, so the error points to the conversion site...
    #[track_caller]
    fn from(error: E) -> Self {
        Self::from_error(error)
    }
}

/// An error boxed for a library that takes any error, such as a fallible
/// Inertia prop, which comes back out whole: its status, headers and
/// location are kept.
impl From<Error> for Box<dyn StdError + Send + Sync> {
    fn from(error: Error) -> Self {
        Box::new(Boxed(error))
    }
}

#[cfg(feature = "inertia")]
impl Error {
    /// The error a boxed error was boxed from, or a new one.
    pub(crate) fn from_boxed(error: Box<dyn StdError + Send + Sync>) -> Self {
        match error.downcast::<Boxed>() {
            Ok(boxed) => boxed.0,
            // A library's error location says nothing about the application...
            Err(error) => Self::from_error(anyhow::Error::from_boxed(error)).without_location(),
        }
    }
}

/// An [`Error`] as a standard error, which it can't be itself: its blanket
/// `From` would then include `From<Error> for Error`.
#[derive(Debug)]
struct Boxed(Error);

impl fmt::Display for Boxed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl StdError for Boxed {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.0.inner.source()
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for context in self.boot_context.iter().rev() {
            write!(f, "{context}: ")?;
        }
        fmt::Display::fmt(&self.inner, f)
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Error")
            .field("status", &self.status())
            .field("type", &self.type_name)
            .field("boot_context", &self.boot_context)
            .field("error", &self.inner)
            .finish()
    }
}

/// The cause inside an [`Error`] created by an abort helper: an HTTP status
/// and optional message.
#[derive(Debug)]
pub struct HttpError {
    status: StatusCode,
    message: Option<String>,
}

impl HttpError {
    /// The status code.
    #[must_use]
    pub const fn status(&self) -> StatusCode {
        self.status
    }

    /// The custom message, if any.
    #[must_use]
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.message {
            Some(message) => f.write_str(message),
            None => f.write_str(self.status.canonical_reason().unwrap_or("Error")),
        }
    }
}

impl StdError for HttpError {}

/// A plain message error.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
struct Message(String);

/// Return an HTTP error from the current function.
/// The status is a number or a [`StatusCode`], and a message
/// takes `format!` arguments:
///
/// ```
/// fn update(authorized: bool) -> laravel::Result<&'static str> {
///     if !authorized {
///         laravel::abort!(403);
///     }
///
///     Ok("updated")
/// }
///
/// fn store(name: &str, taken: bool) -> laravel::Result<String> {
///     if taken {
///         laravel::abort!(409, "The name `{name}` is taken.");
///     }
///
///     Ok(name.to_owned())
/// }
/// ```
///
/// It's shorthand for `return Err(laravel::abort(403).into())`. To use the
/// error as a value, such as to add [headers](Error::with_header) to it,
/// build it with the [`abort`](fn@abort) function instead.
///
/// # Panics
///
/// Panics when the number isn't a status code, such as `abort!(42)`.
#[macro_export]
macro_rules! abort {
    ($status:expr $(,)?) => {
        return ::core::result::Result::Err(::core::convert::From::from($crate::abort($status)))
    };
    ($status:expr, $message:literal $(,)?) => {
        return ::core::result::Result::Err(::core::convert::From::from($crate::abort_with(
            $status,
            ::std::format!($message),
        )))
    };
    ($status:expr, $format:literal, $($argument:tt)+) => {
        return ::core::result::Result::Err(::core::convert::From::from($crate::abort_with(
            $status,
            ::std::format!($format, $($argument)+),
        )))
    };
    ($status:expr, $message:expr $(,)?) => {
        return ::core::result::Result::Err(::core::convert::From::from($crate::abort_with($status, $message)))
    };
}

/// An HTTP error with the given status, as a number or a [`StatusCode`]. To return it right away, use
/// the [`abort!`](crate::abort!) macro.
///
/// ```
/// # fn find(id: u64) -> Option<String> { None }
/// fn show(id: u64) -> laravel::Result<String> {
///     let user = find(id).ok_or_else(|| laravel::abort(404))?;
///     Ok(user)
/// }
/// ```
///
/// # Panics
///
/// Panics when the number isn't a status code, such as `abort(42)`.
#[track_caller]
pub fn abort(status: impl IntoStatusCode) -> Error {
    http_error(status.into_status_code(), None)
}

/// An HTTP error with the given status and message.
///
/// # Panics
///
/// Panics when the number isn't a status code.
#[track_caller]
pub fn abort_with(status: impl IntoStatusCode, message: impl Into<String>) -> Error {
    http_error(status.into_status_code(), Some(message.into()))
}

/// Fail with the given status when the condition holds.
///
/// # Errors
///
/// An HTTP error with the status, when the condition holds.
///
/// ```
/// # fn update(is_owner: bool) -> laravel::Result<()> {
/// laravel::abort_if(!is_owner, 403)?;
/// # Ok(())
/// # }
/// ```
///
/// # Panics
///
/// Panics when the number isn't a status code, even when the condition
/// doesn't hold, so the mistake shows up on the first run.
#[track_caller]
pub fn abort_if(condition: bool, status: impl IntoStatusCode) -> Result<()> {
    let status = status.into_status_code();

    if condition {
        Err(http_error(status, None))
    } else {
        Ok(())
    }
}

/// Fail with the given status unless the condition holds.
///
/// # Errors
///
/// An HTTP error with the status, unless the condition holds.
///
/// # Panics
///
/// Panics when the number isn't a status code, even when the condition
/// holds.
#[track_caller]
pub fn abort_unless(condition: bool, status: impl IntoStatusCode) -> Result<()> {
    abort_if(!condition, status)
}

#[track_caller]
fn http_error(status: StatusCode, message: Option<String>) -> Error {
    Error::new(status, HttpError { status, message })
}

/// Turn a missing value into an HTTP error.
///
/// ```
/// use laravel::OrAbort;
///
/// # fn find(id: u64) -> Option<String> { Some("Taylor".into()) }
/// fn show(id: u64) -> laravel::Result<String> {
///     find(id).or_abort(404)
/// }
/// ```
pub trait OrAbort<T> {
    /// The value, or an HTTP error with the given status.
    ///
    /// # Errors
    ///
    /// An HTTP error with the status, when there's no value.
    ///
    /// # Panics
    ///
    /// Panics when the number isn't a status code, even when there's a
    /// value.
    fn or_abort(self, status: impl IntoStatusCode) -> Result<T>;
}

impl<T> OrAbort<T> for Option<T> {
    #[track_caller]
    fn or_abort(self, status: impl IntoStatusCode) -> Result<T> {
        let status = status.into_status_code();

        // Keep the caller's location when the closure creates the error...
        let location = Location::caller();
        self.map_or_else(
            || {
                Err(Error {
                    location: Some(location),
                    ..http_error(status, None)
                })
            },
            Ok,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn io_error() -> Error {
        std::io::Error::other("disk full").into()
    }

    #[test]
    fn any_error_converts_into_a_server_error() {
        assert_eq!(io_error().status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn converted_errors_keep_their_message() {
        assert_eq!(io_error().to_string(), "disk full");
    }

    #[test]
    fn converted_errors_keep_their_type() {
        assert_eq!(io_error().type_name(), type_name::<std::io::Error>());
    }

    #[test]
    fn converted_errors_can_be_downcast() {
        assert!(io_error().is::<std::io::Error>());
    }

    #[test]
    fn converted_errors_are_not_http_errors() {
        assert!(!io_error().is_http());
    }

    #[test]
    fn abort_responds_with_the_status() {
        assert_eq!(abort(404).status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn abort_is_an_http_error() {
        assert!(abort(404).is_http());
    }

    #[test]
    fn abort_without_a_message_says_the_status_reason() {
        assert_eq!(abort(404).to_string(), "Not Found");
    }

    #[test]
    fn abort_with_says_the_message() {
        assert_eq!(abort_with(403, "Nope").to_string(), "Nope");
    }

    fn authorize(authorized: bool) -> Result<&'static str> {
        if !authorized {
            crate::abort!(403);
        }
        Ok("authorized")
    }

    #[test]
    fn the_abort_macro_returns_the_error() {
        assert_eq!(authorize(true).unwrap(), "authorized");
        assert_eq!(authorize(false).unwrap_err().status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn the_abort_macro_formats_messages() {
        fn store(name: &str) -> Result<()> {
            crate::abort!(409, "The name `{name}` is taken.");
        }
        fn store_with_arguments(name: &str) -> Result<()> {
            crate::abort!(409, "The name `{}` is taken.", name);
        }
        fn store_with_a_message(message: String) -> Result<()> {
            crate::abort!(StatusCode::CONFLICT, message);
        }

        for error in [
            store("taylor").unwrap_err(),
            store_with_arguments("taylor").unwrap_err(),
            store_with_a_message("The name `taylor` is taken.".to_owned()).unwrap_err(),
        ] {
            assert_eq!(error.status(), StatusCode::CONFLICT);
            assert_eq!(error.to_string(), "The name `taylor` is taken.");
        }
    }

    #[test]
    fn the_abort_macro_converts_into_the_functions_error_type() {
        #[derive(Debug)]
        struct AppError(Error);

        impl From<Error> for AppError {
            fn from(error: Error) -> Self {
                Self(error)
            }
        }

        fn update() -> std::result::Result<(), AppError> {
            crate::abort!(404);
        }

        assert_eq!(update().unwrap_err().0.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn abort_if_fails_when_the_condition_holds() {
        assert!(abort_if(true, 403).is_err());
    }

    #[test]
    fn abort_unless_passes_when_the_condition_holds() {
        assert!(abort_unless(true, 403).is_ok());
    }

    #[test]
    fn abort_takes_status_codes_too() {
        assert_eq!(abort(StatusCode::CONFLICT).status(), StatusCode::CONFLICT);
    }

    #[test]
    #[should_panic(expected = "`42` isn't an HTTP status code")]
    fn abort_if_checks_the_status_even_when_it_passes() {
        let _ = abort_if(false, 42);
    }

    #[test]
    fn errors_know_where_they_were_made() {
        fn read() -> Result<()> {
            std::fs::read("/no/such/file")?;
            Ok(())
        }

        let line = line!();
        let errors = [
            (read().unwrap_err(), line - 4),
            (abort(404), line + 3),
            (None::<u8>.or_abort(404).unwrap_err(), line + 4),
            (Error::msg(500, "broken"), line + 5),
        ];

        for (error, line) in errors {
            let location = error.location().unwrap();
            assert_eq!((location.file(), location.line()), (file!(), line), "{error}");
        }
    }

    #[test]
    fn or_abort_turns_none_into_the_status() {
        assert_eq!(None::<u8>.or_abort(410).unwrap_err().status(), StatusCode::GONE);
    }
}
