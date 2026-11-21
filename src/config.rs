//! Configuration: typed sections read from the environment.
//!
//! Your application needs different settings on your machine and in production, such as the
//! memory cache locally and Redis on the server. [`Config`] holds every setting as a typed
//! field, one section per subsystem, so a misspelled setting doesn't compile. Read it anywhere
//! with [`config()`].
//!
//! Each section's `from_env` reads its variables from an [`Env`] over its [`Default`]. To
//! change a section in code, write a config file: a function marked
//! [`#[config::section]`](macro@section) that returns the section:
//!
//! ```
//! use laravel::config::session::{Driver, Session};
//! use laravel::config::{self, Env};
//!
//! #[config::section]
//! fn session(env: &Env) -> Session {
//!     Session {
//!         driver: env.get("SESSION_DRIVER").unwrap_or(Driver::File),
//!         ..Session::from_env(env)
//!     }
//! }
//! ```
//!
//! The application's own sections, such as the credentials of third-party services, are types
//! that derive [`Section`](derive@Section). Read them with [`Config::section`] or as a
//! [`struct@Section`] handler argument.
//!
//! A variable set to a value that doesn't parse keeps the field's default, and the application
//! refuses to start, listing every invalid variable. See the
//! [configuration guide](https://github.com/laravel/rust-framework/blob/1.x/docs/configuration.md).

#[cfg(feature = "database")]
#[doc(inline)]
pub use laravel_core::config::database;
#[cfg(feature = "inertia")]
#[doc(inline)]
pub use laravel_core::config::inertia;
#[cfg(feature = "opentelemetry")]
#[doc(inline)]
pub use laravel_core::config::opentelemetry;
pub(crate) use laravel_core::config::*;
#[doc(hidden)]
pub use laravel_core::config::{__Builtin, __Minutes, __Registration, __Seconds, __configure, __split};
#[doc(inline)]
pub use laravel_core::config::{
    Config, DriverSettings, Env, InvalidEnv, Section, UnknownValue, app, broadcasting, cache, config, cors, features,
    filesystems, hashing, logging, mail, queue, redis, section, server, session, slack, sms, social, workflow,
};
