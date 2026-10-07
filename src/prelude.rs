//! What most applications and packages use, to import at once:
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
//! which would shadow the standard library's: write them as `laravel::Result`.

pub use crate::OrAbort;
pub use crate::config::{Config, Env, Section};
pub use crate::container::{Container, Inject, Registrar};
pub use crate::foundation::{Application, LogLayers, Providers, Routing, ServiceProvider};
pub use crate::htmx::Htmx;
pub use crate::http::{
    IntoResponse, Json, Middleware, MiddlewareConfig, Next, Redirect, Request, Response, ResponseExt, StatusCode,
};
#[cfg(feature = "inertia")]
pub use crate::inertia::{Inertia, props};
pub use crate::routing::{Params, Router};
pub use crate::session::Session;
#[cfg(feature = "inertia")]
pub use crate::typescript::Type;
// What `#[derive(Type)]` refers to.
#[cfg(feature = "inertia")]
#[doc(hidden)]
pub use crate::typescript::specta;
pub use crate::view::{Html, View, data, view};
