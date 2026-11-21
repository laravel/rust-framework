//! HTTP is stateless, so a session is how your application remembers a user from one request
//! to the next, such as who is signed in or which message to show after a redirect.
//!
//! This module provides the request's [`Session`], its flash data, CSRF helpers, and the
//! [`SessionStore`] trait for drivers of your own. See the
//! [session guide](https://github.com/laravel/rust-framework/blob/1.x/docs/session.md).
//!
//! The `web` middleware group starts a session for every request with [`StartSession`]. Take
//! it as a handler argument:
//!
//! ```no_run
//! use laravel::http::Redirect;
//! use laravel::session::Session;
//!
//! async fn store(session: Session) -> Redirect {
//!     session.put("theme", "dark");
//!     session.flash("status", "Saved!");
//!
//!     Redirect::back()
//! }
//! ```
//!
//! The configured [driver](crate::config::session::Driver) keeps the data in
//! the encrypted session cookie itself, in files, in a database table, in
//! Redis, in memory, or in a store that an application or package registers.
//!
//! Each request reads the session when it starts, and [`StartSession`] saves
//! the whole session when the request finishes. When two requests for the
//! same session overlap, the one that finishes last overwrites the other's
//! changes, so keep data that concurrent requests change in a database.

#[cfg(feature = "database")]
mod database;

pub(crate) use laravel_http::session::*;
#[doc(inline)]
pub use laravel_http::session::{
    Drivers, Identity, MemoryStore, Session, SessionStore, StartSession, Write, csrf_field, csrf_token,
};

/// Register the `database` session driver, which sits above the sessions.
pub(crate) fn register_database_driver(app: &mut crate::container::Bindings) -> crate::Result<()> {
    #[cfg(feature = "database")]
    {
        database::register(app)
    }
    #[cfg(not(feature = "database"))]
    {
        let _ = app;
        Err(crate::error::fail(
            "the `database` session driver needs a database driver feature: `database-sqlite`, \
             `database-postgres` or `database-mysql`",
        ))
    }
}
