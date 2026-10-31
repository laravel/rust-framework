//! # Laravel Omega
//!
//! A full-stack Rust web framework.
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
//!     Ok(Redirect::route(home, ()))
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
//!         .run()
//! }
//! ```
//!
//! Laravel Omega is built on [Axum](https://docs.rs/axum). Handlers are Axum handlers, and any
//! Axum extractor or tower layer works. The crate re-exports [`axum`] for applications that need
//! to use Axum directly.

#![warn(missing_docs)]

extern crate self as laravel;

#[cfg(all(
    feature = "database",
    not(any(
        feature = "database-sqlite",
        feature = "database-postgres",
        feature = "database-mysql"
    ))
))]
compile_error!("enable a database driver feature: `database-sqlite`, `database-postgres` or `database-mysql`");

pub mod auth;
pub mod broadcasting;
pub mod cache;
mod clock;
pub mod config;
pub mod console;
pub mod container;
pub mod context;
pub mod cookie;
pub mod crypt;
#[cfg(feature = "database")]
pub mod db;
pub mod embed;
mod error;
pub mod event;
pub mod exceptions;
pub mod foundation;
pub mod hash;
mod html;
pub mod http;
#[cfg(feature = "inertia")]
pub mod inertia;
pub mod mail;
pub mod notifications;
pub mod numeric;
pub mod prelude;
pub mod process;
pub mod queue;
pub mod rate_limit;
#[cfg(feature = "redis")]
pub mod redis;
pub mod routing;
pub mod schedule;
pub mod session;
pub mod sms;
pub mod storage;
pub mod str;
pub mod stream;
pub mod task;
pub mod testing;
pub mod time;
mod tls;
mod type_map;
pub mod url;
pub mod validation;
pub mod view;

pub use axum;
#[doc(hidden)]
pub use inventory as __inventory;
/// Embed a directory's files in the binary, relative to the crate's
/// `Cargo.toml`: `laravel::embed!("resources/views")`. See [`embed::Embedded`].
pub use laravel_omega_macros::embed;

/// Run a synchronous or asynchronous unit test, or an application test.
///
/// Tests with no arguments run without an application. An `Application`
/// argument creates a fresh application, boots it and scopes the test's helpers.
/// The default factory is `app::testing::create`. Override it with
/// `#[laravel::test(app = path::to::factory)]`.
///
/// Async tests use a current-thread Tokio runtime. Return values and attributes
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

/// Make a notification from the impl holding its `mail` and `sms` methods. See
/// [`notifications`](mod@notifications).
pub use laravel_omega_macros::notification;

pub use crate::clock::now;
pub use crate::config::config;
pub use crate::container::resolve;
pub use crate::context::{once, once_for};
pub use crate::error::{Error, OrAbort, Result, abort, abort_if, abort_unless, abort_with, report};
pub use crate::foundation::Application;
pub use crate::view::view;
/// Remember an async function's result for the rest of the [context](crate::context::Context),
/// keyed by its arguments. A request is one context, and so are a command and each
/// [`Application::scope`](crate::Application::scope).
///
/// The attribute is [`once`](fn@crate::once) and [`once_for`] for a whole function. Later calls with equal
/// arguments get a clone of the first call's result, and calls running at the same time share
/// one computation, even when one of them stops waiting. A result that's an error is remembered
/// too.
///
/// ```no_run
/// # #[derive(Clone)] pub struct Team;
/// # #[derive(Clone)] pub struct User;
/// # pub struct Teams;
/// # impl Teams { async fn current(&self) -> Option<Team> { None } }
/// # pub struct Users;
/// # impl Users { async fn find(&self, id: u64) -> Option<User> { None } }
/// /// The signed-in user's team, looked up at most once per request.
/// #[laravel::once]
/// pub async fn current_team() -> laravel::Result<Option<Team>> {
///     Ok(laravel::resolve::<Teams>().await?.current().await)
/// }
///
/// /// A user by ID, looked up at most once per request for each ID.
/// #[laravel::once]
/// pub async fn find_user(id: u64) -> laravel::Result<Option<User>> {
///     Ok(laravel::resolve::<Users>().await?.find(id).await)
/// }
/// ```
///
/// The function's arguments are its key, so they must be owned values that implement
/// [`Hash`](std::hash::Hash), such as a `u64` or a `String`, and its result must be `Clone`.
/// Return an `Arc` to avoid cloning large values. The function's future must be `Send`. The
/// attribute doesn't support generic functions or methods that take `self`.
///
/// ```compile_fail
/// #[laravel::once]
/// async fn slug(title: &str) -> String {
///     title.to_lowercase()
/// }
/// ```
pub use laravel_omega_macros::once;

/// The framework version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
