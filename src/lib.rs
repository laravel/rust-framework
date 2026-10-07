//! # Laravel Omega
//!
//! A full-stack Rust web framework, inspired by PHP Laravel.
//!
//! ```no_run
//! use std::process::ExitCode;
//!
//! use laravel::prelude::*;
//!
//! async fn home() -> &'static str {
//!     "Welcome to Laravel Omega"
//! }
//!
//! async fn store(request: Request) -> laravel::Result<Redirect> {
//!     let name = request.string("name").or_abort(422)?;
//!     // ...
//!     Redirect::route(home, ())
//! }
//!
//! fn web(route: &mut Router) {
//!     route.get("/", home);
//!     route.post("/users", store);
//! }
//!
//! fn main() -> ExitCode {
//!     Application::configure()
//!         .with_routing(|routing, _| {
//!             routing.web(web);
//!         })
//!         .create()
//!         .run()
//! }
//! ```
//!
//! Laravel Omega is built on [Axum](https://docs.rs/axum), the way PHP Laravel is built
//! on Symfony's HTTP components: handlers are Axum handlers, any Axum
//! extractor or tower layer works, and [`axum`] is re-exported for when an
//! application needs to reach underneath.

#![warn(missing_docs)]

extern crate self as laravel;

mod clock;
pub mod config;
pub mod console;
pub mod container;
pub mod context;
pub mod cookie;
pub mod crypt;
pub mod embed;
mod error;
pub mod event;
pub mod exceptions;
pub mod foundation;
mod html;
pub mod htmx;
pub mod http;
#[cfg(feature = "inertia")]
pub mod inertia;
pub mod prelude;
pub mod routing;
pub mod session;
pub mod stream;
pub mod testing;
mod type_map;
pub mod url;
pub mod validation;
pub mod view;

pub use axum;
/// Embed a directory's files in the binary, relative to the crate's
/// `Cargo.toml`: `laravel::embed!("resources/views")`. See [`embed::Embedded`].
pub use laravel_omega_macros::embed;

/// Run a synchronous or asynchronous unit test, or an application test.
///
/// Tests with no arguments run without an application. An `Application`
/// argument creates a fresh application, boots it and scopes the test's helpers.
/// The factory defaults to `app::testing::create`; override it with
/// `#[laravel::test(app = path::to::factory)]`.
///
/// `#[laravel::test(browser)]` serves the application to a real browser, for
/// [browser tests](crate::testing::browser). It combines with `app = ..`.
///
/// Async tests use a current-thread Tokio runtime, and browser tests a
/// multi-thread one, so the application keeps serving while a step waits.
/// Return values and attributes
/// such as `#[should_panic]` and `#[ignore]` work as in ordinary Rust tests.
///
/// ```
/// #[laravel::test]
/// fn arithmetic() {
///     assert_eq!(2 + 2, 4);
/// }
///
/// #[laravel::test]
/// async fn asynchronous_work() -> laravel::Result<()> {
///     Ok(())
/// }
/// ```
///
/// ```no_run
/// use laravel::Application;
/// use laravel::testing::MakesHttpRequests;
/// # fn create() -> Application { Application::configure().create() }
///
/// #[laravel::test(app = create)]
/// async fn health_check(app: Application) {
///     app.get("/up").await.assert_ok();
/// }
/// ```
///
/// ```compile_fail
/// #[laravel::test]
/// async fn too_many_arguments(a: laravel::Application, b: laravel::Application) {}
/// ```
///
/// ```compile_fail
/// #[laravel::test(app = create)]
/// async fn missing_application_argument() {}
/// ```
pub use laravel_omega_macros::test;

pub use crate::clock::now;
pub use crate::config::{Config, config};
pub use crate::container::resolve;
pub use crate::context::{once, once_for};
pub use crate::error::{Error, HttpError, OrAbort, Result, abort, abort_if, abort_unless, abort_with};
pub use crate::exceptions::report;
pub use crate::foundation::Application;
pub use crate::http::{IntoResponse, Redirect, Request, Response};
pub use crate::view::view;
/// Dates and times: [Jiff](https://docs.rs/jiff), re-exported, so applications
/// use the same version as Laravel Omega without depending on it. See
/// [`now`].
pub use jiff as time;

/// The framework version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
