//! Reporting and rendering errors.
//!
//! When a handler returns an error, the exception handler logs it if it's a failure and renders
//! it as a response: JSON for requests that expect JSON, and an error page otherwise. Configure
//! it with [`Exceptions`], and give your own error types a status with the [`Status`] derive.
//! See [Error handling](https://github.com/laravel/rust-framework/blob/1.x/docs/errors.md).
//!
//! # Rendering
//!
//! The exception handler renders an error where it happens, with the request as the
//! route's handler received it, so a renderer can use what middleware set up,
//! such as the session. The response then passes back out through the route's
//! middleware. Headers returned alongside an error, such as
//! `([(header::RETRY_AFTER, "60")], abort(429))`, stay on the response.
//!
//! Responses follow Laravel Classic. A JSON client error's message is the
//! message of the error that set its status: the `abort` message, or the
//! message of the error whose type has the status.
//! [Context](crate::Error::context) is left out. Outside debug mode, a
//! failure's message is "Server Error", unless `abort_with` raised it. An
//! error page shows the status's reason, such as "Not Found", and a `403`
//! shows its message.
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

#[doc(hidden)]
pub use laravel_http::exceptions::__Status;
pub(crate) use laravel_http::exceptions::*;
#[doc(inline)]
pub use laravel_http::exceptions::{Exceptions, Status};
