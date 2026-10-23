//! The items most applications and packages use, to import at once:
//!
//! ```
//! use laravel::prelude::*;
//!
//! async fn show(request: Request) -> laravel::Result<Redirect> {
//!     let name = request.string("name").or_abort(422)?;
//!     # let _ = name;
//!     Ok(Redirect::back())
//! }
//! ```
//!
//! It leaves out [`Result`](crate::Result) and [`Error`](crate::Error),
//! which would shadow the standard library's. Write them as `laravel::Result`
//! and `laravel::Error`.
//!
//! Tests get the test clients' traits too, so requests and commands need no other import:
//!
//! ```
//! use laravel::prelude::*;
//!
//! # laravel::testing::__run(async {
//! let app = Application::configure().replace_env(Env::default()).create();
//!
//! app.get("/missing").await.assert_not_found();
//! app.command("list").await.assert_successful();
//! # });
//! ```

pub use crate::OrAbort;
pub use crate::config::{Config, Env};

pub use crate::config::section::Section;
pub use crate::container::{Container, Inject, Registrar};
pub use crate::foundation::{Application, LogLayers, Providers, Routing, ServiceProvider};
pub use crate::http::{
    Created, IntoResponse, Json, Middleware, MiddlewareConfig, Next, NoContent, Redirect, Request, Response,
    ResponseExt, StatusCode,
};
#[cfg(feature = "inertia")]
pub use crate::inertia::{Inertia, props};
pub use crate::routing::{Params, Router};
pub use crate::session::Session;
pub use crate::str::Str;
#[cfg(feature = "database")]
pub use crate::testing::InteractsWithDatabase;
pub use crate::testing::{MakesConsoleRequests, MakesHttpRequests};
pub use crate::time::{Dates, ToSpan};
pub use crate::view::{Html, View, data, view};
