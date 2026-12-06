//! Events dispatched during database operations.
//!
//! Listen for them in an application's [`with_events`](crate::foundation::ApplicationBuilder::with_events)
//! hook or a package [service provider](crate::foundation::ServiceProvider::register):
//!
//! ```
//! use laravel::Application;
//! use laravel::db::events::DatabaseRefreshing;
//! use laravel::event::Event;
//!
//! Application::configure().with_events(|events, _| {
//!     events.listen(|event: Event<DatabaseRefreshing>| async move {
//!         if !event.default {
//!             return Ok(());
//!         }
//!
//!         // Clean up tenant databases or schemas before `migrate:fresh` drops central tables...
//!         Ok(())
//!     });
//! });
//! ```

/// Dispatched by `migrate:fresh` before dropping all tables on the target connection.
///
/// The task-local default connection is already switched to [`connection`](Self::connection) when
/// listeners run, so connection-free queries target it. Returning an error aborts `migrate:fresh`
/// before any tables are dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DatabaseRefreshing {
    /// The name of the connection being refreshed.
    pub connection: String,
    /// Whether [`connection`](Self::connection) is the application's configured default connection.
    pub default: bool,
}

/// Dispatched by `migrate:fresh` after dropping all tables, running migrations, and running any
/// `--seed` seeder.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DatabaseRefreshed {
    /// The name of the connection that was refreshed.
    pub connection: String,
    /// Whether [`connection`](Self::connection) is the application's configured default connection.
    pub default: bool,
}
