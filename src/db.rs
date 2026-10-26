//! Named, lazy `SQLx` connections with scoped read and write routing.
//!
//! ```no_run
//! # #[cfg(feature = "database-sqlite")]
//! # async fn example() -> laravel::Result<()> {
//! use laravel::db::{self, sqlx::{Row, Sqlite}};
//! let connection = db::default_connection_for::<Sqlite>()?;
//! let users = connection.query("SELECT name FROM users WHERE active = ?")
//!     .bind(true).select().await?;
//! for user in users {
//!     let name: String = user.try_get("name")?;
//! }
//! # Ok(()) }
//! ```

mod backend;
pub(crate) mod callbacks;
mod connection;
pub(crate) mod defaults;
mod diagnostics;
mod literal;
#[cfg(feature = "database")]
mod neutral;
mod pools;
mod query;
pub(crate) mod routing;
#[cfg(feature = "database")]
pub(crate) mod template;
mod transaction;

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crate::config::database::{ConnectionConfig, Database as DatabaseConfig};
use crate::container::{Inject, Registrar};
use crate::foundation::ServiceProvider;
use crate::{Error, Result};

use self::diagnostics::Diagnostics;
use self::pools::{Lifecycle, Pools};
use self::routing::RoutingState;

pub use self::backend::Backend;
pub use self::callbacks::{AfterCommitError, after_commit};
pub use self::connection::Connection;
pub use self::diagnostics::{Binding, QueryInfo, is_lost_connection, is_unique_violation};
pub use self::literal::Literal;
#[doc(hidden)]
#[cfg(feature = "database")]
pub use self::neutral::Nullable as __Nullable;
#[doc(hidden)]
#[cfg(feature = "database")]
pub use self::neutral::{__DecodeSealed, __decode_enum};
#[cfg(feature = "database")]
pub use self::neutral::{
    AnyConnection, AnyQuery, AnyQueryResult, AnyResultSet, AnyRow, AnyTransaction, ColumnIndex, Decode, Driver,
    EncodedJson, FromRow, JsonElement, Value,
};
pub use self::query::{Query, ResultSet};
pub use self::transaction::Transaction;
/// Bind and decode fieldless enums as text on driver-neutral queries.
/// The type must implement Serde `Serialize` and `Deserialize`. The derive uses their string
/// representation, renames, and aliases. Non-string serialization fails before query execution.
/// Use `db::Json` for enums with associated data or structured representations.
///
/// ```no_run
/// # #[cfg(feature = "database")]
/// # async fn example() -> laravel::Result<()> {
/// use laravel::db;
/// #[derive(serde::Serialize, serde::Deserialize, db::Enum)]
/// #[serde(rename_all = "snake_case")]
/// enum Status { Pending, Active }
/// let status = Status::Active;
/// let ip: std::net::IpAddr = "2001:db8::42".parse()?;
/// db::query!("INSERT INTO users (status, ip) VALUES ({status}, {ip})").insert().await?;
/// let row = db::query!("SELECT status, ip FROM users LIMIT 1").select_one().await?.unwrap();
/// let status: Status = row.try_get("status")?;
/// let ip: std::net::IpAddr = row.try_get("ip")?;
/// # Ok(()) }
/// ```
///
/// ```compile_fail
/// #[derive(serde::Serialize, serde::Deserialize, laravel::db::Enum)]
/// enum Status { Active { id: i64 } }
/// ```
pub use laravel_omega_macros::Enum;
/// Map named struct fields from database columns, with optional `#[db(rename = "column")]` attributes.
/// The derive uses the driver-neutral codecs. Missing columns and incompatible values return errors.
pub use laravel_omega_macros::FromRow;
/// Derive direct JSON binding for serializable application types.
///
/// ```no_run
/// # #[cfg(feature = "database")]
/// # async fn example() -> laravel::Result<()> {
/// use laravel::db;
/// #[derive(serde::Serialize, db::Json)]
/// struct Preferences { theme: String }
/// let preferences = Preferences { theme: "dark".into() };
/// db::query!("INSERT INTO users (preferences) VALUES ({preferences})").insert().await?;
/// # Ok(()) }
/// ```
pub use laravel_omega_macros::Json;
/// Build a raw query with borrowed captured values and driver-specific placeholders.
///
/// `{value}` or `{user.id}` binds a borrowed value. `{...values}` or `{...user.roles}`
/// binds each item of a borrowed collection. `{...users(name, email)}` expands rows
/// using those borrowed fields, with parentheses around each row.
/// Empty expansions fail before the query acquires a connection. Use `{{` and `}}` for literal
/// braces, including inside quoted SQL or comments. The macro rejects bindings inside quotes or comments.
/// `--`, `/* */` and `#` start comments, except that `#>`, `#>>` and `#-` are JSON operators.
/// The macro evaluates the connection expression once and does not consume it. A transaction
/// stays mutably borrowed until the returned query is executed or dropped.
/// Without a receiver, the macro resolves the effective default connection at construction. If
/// that fails, running the query returns the error, so the caller doesn't need to return a
/// `Result`. The query never implicitly joins an active transaction.
/// The database checks the SQL at execution. Nothing checks it against a schema at compilation.
/// The macro rejects manual `?` and `$1` parameters. Use ordinary `query().bind()` for SQL
/// containing `?` operators or dialect syntax outside the template lexer.
///
/// ```no_run
/// # #[cfg(feature = "database-sqlite")]
/// # async fn example() -> laravel::Result<()> {
/// use laravel::db::{self, sqlx::Sqlite};
/// let connection = db::default_connection_for::<Sqlite>()?;
/// let email = String::from("taylor@example.com");
/// let roles = vec!["admin", "editor"];
/// let users = db::query!(connection,
///     "SELECT * FROM users WHERE email = {email} AND role IN ({...roles})"
/// ).select().await?;
/// let mut transaction = connection.begin().await?;
/// let active = true;
/// db::query!(transaction, "UPDATE users SET active = {active} WHERE email = {email}")
///     .update().await?;
/// transaction.commit().await?;
/// println!("{email}: {} roles", roles.len());
/// # Ok(()) }
/// ```
///
/// ```no_run
/// # #[cfg(feature = "database")]
/// # async fn example() -> laravel::Result<()> {
/// let email = "taylor@example.com";
/// let user = laravel::db::query!("SELECT id FROM users WHERE email = {email}")
///     .select_one().await?;
/// if let Some(user) = user {
///     let id: i64 = user.try_get("id")?;
/// }
/// # Ok(()) }
/// ```
///
/// ```no_run
/// # struct NewUser { name: String, email: String }
/// # #[cfg(feature = "database")]
/// # async fn bulk(users: Vec<NewUser>) -> laravel::Result<()> {
/// use laravel::db;
/// let inserted = db::query!("INSERT INTO users (name, email) VALUES {...users(name, email)}")
///     .insert().await?;
/// println!("{} users inserted", inserted.rows_affected());
/// # Ok(()) }
/// ```
///
/// ```compile_fail
/// use laravel::db::{self, Connection, sqlx::Sqlite};
/// fn invalid(connection: Connection<Sqlite>, email: String) {
///     db::query!(connection, "SELECT '{email}'");
/// }
/// ```
pub use laravel_omega_macros::query;
#[doc(hidden)]
pub use serde::Serialize as __Serialize;
/// `SQLx`, re-exported so applications use the framework's driver and value types.
pub use sqlx;
/// Explicit JSON binding and decoding, including arbitrary serializable structs.
/// `Json(None::<i64>)` represents JSON null; `None::<Json<i64>>` represents SQL NULL.
pub use sqlx::types::Json;

struct Entry {
    id: u64,
    name: String,
    config: ConnectionConfig,
    base_path: PathBuf,
    pools: Mutex<Arc<Pools>>,
    diagnostics: Arc<Diagnostics>,
    global_diagnostics: Arc<Diagnostics>,
    lifecycle: Arc<Lifecycle>,
}

impl Entry {
    fn new(
        name: String,
        config: ConnectionConfig,
        base_path: PathBuf,
        global_diagnostics: Arc<Diagnostics>,
        lifecycle: Arc<Lifecycle>,
    ) -> Arc<Self> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);

        Arc::new(Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            name,
            config,
            base_path,
            pools: Mutex::new(Arc::new(Pools::default())),
            diagnostics: Arc::default(),
            global_diagnostics,
            lifecycle,
        })
    }

    fn pools(&self) -> Arc<Pools> {
        Arc::clone(&self.pools.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn disconnect(&self) {
        let old = {
            let mut pools = self.pools.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::replace(&mut *pools, Arc::new(Pools::default()))
        };
        old.retire();
    }

    fn routing(&self) -> Option<Arc<RoutingState>> {
        crate::context::Context::current().map(|context| context.database_routing(self.id))
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        let pools = self.pools.get_mut().unwrap_or_else(PoisonError::into_inner);
        pools.release(&self.lifecycle);
    }
}

struct Registry {
    default: String,
    connections: BTreeMap<String, Arc<Entry>>,
}

/// Application-owned connection definitions. Registration and lookup never open a database.
pub struct DatabaseManager {
    id: u64,
    base_path: PathBuf,
    registry: Mutex<Registry>,
    diagnostics: Arc<Diagnostics>,
    lifecycle: Arc<Lifecycle>,
}

impl DatabaseManager {
    /// Build a manager from configuration, without parsing URLs or constructing pools.
    pub fn new(config: &DatabaseConfig, base_path: impl Into<PathBuf>) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);

        let manager = Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            base_path: base_path.into(),
            diagnostics: Arc::default(),
            lifecycle: Arc::default(),
            registry: Mutex::new(Registry {
                default: config.default.clone(),
                connections: BTreeMap::new(),
            }),
        };
        for (name, config) in &config.connections {
            manager.add_connection(name, config.clone());
        }

        manager
    }

    /// Add or replace a definition. Existing handles retain their original identity and configuration.
    /// A replaced definition's pools close once no handle, query or transaction still uses them.
    /// Call it safely in provider boot hooks, in `booted` callbacks, and during requests.
    pub fn add_connection(&self, name: impl Into<String>, config: ConnectionConfig) {
        let name = name.into();
        let entry = Entry::new(
            name.clone(),
            config,
            self.base_path.clone(),
            Arc::clone(&self.diagnostics),
            Arc::clone(&self.lifecycle),
        );
        let old = self
            .registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .connections
            .insert(name, entry);
        drop(old);
    }

    /// Choose the default for future lookups. The default is application-wide, not a per-request setting.
    pub fn set_default_connection(&self, name: impl Into<String>) {
        let name = name.into();
        self.registry.lock().unwrap_or_else(PoisonError::into_inner).default = name;
    }

    /// Return the effective default name, including this task's scoped override.
    ///
    /// ```no_run
    /// # async fn example() {
    /// let name = laravel::db::manager().default_connection_name();
    /// # }
    /// ```
    pub fn default_connection_name(&self) -> String {
        defaults::name(self.id).unwrap_or_else(|| {
            self.registry
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .default
                .clone()
        })
    }

    /// Return registered names in sorted order, including definitions never opened.
    ///
    /// ```no_run
    /// # async fn example() {
    /// let names = laravel::db::manager().connection_names();
    /// # }
    /// ```
    pub fn connection_names(&self) -> Vec<String> {
        self.registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .connections
            .keys()
            .cloned()
            .collect()
    }

    /// Return a copy of a named definition without parsing URLs or opening pools.
    /// Mutating the copy does not change the registered definition.
    ///
    /// # Errors
    /// Fails when the name is undefined.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let config = laravel::db::manager().configuration("reporting")?;
    /// # Ok(()) }
    /// ```
    pub fn configuration(&self, name: &str) -> Result<ConnectionConfig> {
        Ok(self.entry(name)?.config.clone())
    }

    /// Return the drivers supported by the framework, independently of Cargo features.
    ///
    /// ```no_run
    /// # async fn example() {
    /// assert_eq!(laravel::db::manager().supported_drivers(), ["sqlite", "mysql", "postgres"]);
    /// # }
    /// ```
    pub fn supported_drivers(&self) -> Vec<&'static str> {
        vec!["sqlite", "mysql", "postgres"]
    }

    /// Return supported drivers enabled by this build's Cargo features.
    ///
    /// ```no_run
    /// # async fn example() {
    /// let drivers = laravel::db::manager().available_drivers();
    /// # }
    /// ```
    pub fn available_drivers(&self) -> Vec<&'static str> {
        vec![
            #[cfg(feature = "database-sqlite")]
            "sqlite",
            #[cfg(feature = "database-mysql")]
            "mysql",
            #[cfg(feature = "database-postgres")]
            "postgres",
        ]
    }

    /// Run a future with a task-local default for this manager, without changing its shared default.
    /// Nested scopes restore the previous name even on panic or cancellation. Concurrent futures
    /// are isolated. Captured contexts and framework-spawned tasks inherit the override. Raw Tokio
    /// tasks and fresh application scopes do not. Connection lookup resolves the name lazily.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let manager = laravel::db::manager();
    /// manager.using_connection("reporting", async {
    ///     assert_eq!(laravel::db::manager().default_connection_name(), "reporting");
    /// }).await;
    /// # Ok(()) }
    /// ```
    pub async fn using_connection<F: Future>(&self, name: impl Into<String>, future: F) -> F::Output {
        defaults::using(self.id, name.into(), future).await
    }

    /// Get the default connection without opening it.
    ///
    /// # Errors
    /// Fails when the default name is undefined or its source uses another backend.
    #[track_caller]
    pub fn default_connection_for<DB: Backend>(&self) -> Result<Connection<DB>> {
        Connection::new(self.default_entry()?)
    }

    /// Get a named logical connection without opening it. Clones share lazy reader and writer pools.
    ///
    /// # Errors
    /// Fails when the name is undefined or its source uses another backend.
    #[track_caller]
    pub fn connection_for<DB: Backend>(&self, name: &str) -> Result<Connection<DB>> {
        Connection::new(self.entry(name)?)
    }

    #[track_caller]
    fn default_entry(&self) -> Result<Arc<Entry>> {
        let scoped = defaults::name(self.id);
        let (name, entry) = {
            let registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
            let name = scoped.as_deref().unwrap_or(&registry.default);
            (name.to_owned(), registry.connections.get(name).cloned())
        };

        match entry {
            Some(entry) => Ok(entry),
            None => Err(Error::msg(500, format!("database connection `{name}` isn't defined"))),
        }
    }

    #[track_caller]
    fn entry(&self, name: &str) -> Result<Arc<Entry>> {
        let entry = self
            .registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .connections
            .get(name)
            .cloned();

        match entry {
            Some(entry) => Ok(entry),
            None => Err(Error::msg(500, format!("database connection `{name}` isn't defined"))),
        }
    }

    /// Create an unregistered connection. Keep the handle to reuse its pools. Creation does no I/O.
    /// Dropping the last handle closes its pools. A native pool taken from the handle closes with its
    /// own last clone instead.
    ///
    /// # Errors
    /// Fails when the source uses another backend.
    pub fn connect_for<DB: Backend>(&self, config: ConnectionConfig) -> Result<Connection<DB>> {
        Connection::new(Entry::new(
            "on-demand".into(),
            config,
            self.base_path.clone(),
            Arc::clone(&self.diagnostics),
            Arc::clone(&self.lifecycle),
        ))
    }

    /// Retire both pools. Existing logical handles reconnect lazily, and checked-out transactions may finish.
    /// Unknown names are ignored. The connection keeps its sticky and forced-writer routing state.
    pub fn disconnect(&self, name: &str) {
        if let Ok(entry) = self.entry(name) {
            entry.disconnect();
        }
    }

    /// Refresh both pools without connecting eagerly. Existing logical handles use the fresh pools.
    ///
    /// # Errors
    /// Fails when the name is undefined.
    pub fn reconnect(&self, name: &str) -> Result<()> {
        self.entry(name)?.disconnect();
        Ok(())
    }

    /// Forget the logical identity, retaining its definition for future lookups.
    /// Existing handles and transactions remain valid, and the old identity's pools close once they are
    /// released. Call `disconnect` first to retire them immediately. Unknown names are ignored.
    pub fn purge(&self, name: &str) {
        let old = {
            let mut registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
            registry.connections.get_mut(name).map(|entry| {
                let fresh = Entry::new(
                    entry.name.clone(),
                    entry.config.clone(),
                    entry.base_path.clone(),
                    Arc::clone(&self.diagnostics),
                    Arc::clone(&self.lifecycle),
                );
                std::mem::replace(entry, fresh)
            })
        };
        drop(old);
    }

    /// Remove a definition from future lookups. Existing handles and transactions remain valid,
    /// and the definition's pools close once they are released.
    pub fn remove_connection(&self, name: &str) {
        let old = self
            .registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .connections
            .remove(name);
        drop(old);
    }

    /// Permanently close this manager's initialized pools and wait for checked-out connections.
    /// Closing begins immediately, even if the returned future is dropped. Existing transactions may
    /// finish, but no handle can acquire or reopen a pool afterward. Unused definitions stay unopened.
    /// Shutdown covers pools that handles can still reach, their native clones, and retired generations.
    /// A native pool that outlived every handle to its connection belongs to the application and stays open.
    /// Do not await the shutdown while you hold a connection yourself. Custom runtimes should bound the wait.
    ///
    /// ```no_run
    /// # async fn example(manager: &laravel::db::DatabaseManager) {
    /// let closing = manager.shutdown();
    /// let _ = tokio::time::timeout(std::time::Duration::from_secs(5), closing).await;
    /// # }
    /// ```
    pub fn shutdown(&self) -> impl Future<Output = ()> + Send + use<> {
        self.lifecycle.shutdown()
    }
}

impl fmt::Debug for DatabaseManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (default, names) = {
            let registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
            (
                registry.default.clone(),
                registry.connections.keys().cloned().collect::<Vec<_>>(),
            )
        };
        f.debug_struct("DatabaseManager")
            .field("default", &default)
            .field("connections", &names)
            .finish()
    }
}

/// Resolve the application's database manager from its context.
///
/// # Panics
/// Panics outside an application context, or when the manager has not been registered.
#[track_caller]
#[must_use]
pub fn manager() -> Inject<DatabaseManager> {
    crate::container::built("laravel::db::manager()")
}

/// Resolve the effective default driver-neutral connection, without opening it.
///
/// # Errors
/// Fails for missing definitions, or for drivers that are unsupported or disabled.
/// # Panics
/// Panics outside an application context.
#[cfg(feature = "database")]
#[track_caller]
pub fn default_connection() -> Result<AnyConnection> {
    manager().default_connection()
}

/// An empty query on the default connection, for `db::query!` without a connection. When the
/// default connection can't be resolved, running the query returns the error, so the macro works
/// in code that doesn't return a `Result`.
#[doc(hidden)]
#[cfg(feature = "database")]
#[track_caller]
pub fn __query_default_connection() -> neutral::AnyQuery<'static> {
    match default_connection() {
        Ok(connection) => connection.query(""),
        Err(error) => neutral::AnyQuery::Failed(error),
    }
}

/// Resolve a named driver-neutral connection, without opening it.
///
/// # Errors
/// Fails for missing definitions, or for drivers that are unsupported or disabled.
/// # Panics
/// Panics outside an application context.
#[cfg(feature = "database")]
#[track_caller]
pub fn connection(name: &str) -> Result<AnyConnection> {
    manager().connection(name)
}

/// Get the default connection from the application context, without opening it.
///
/// # Errors
/// Fails when the default is undefined or its source uses another backend.
/// # Panics
/// Panics outside an application context.
#[track_caller]
pub fn default_connection_for<DB: Backend>() -> Result<Connection<DB>> {
    manager().default_connection_for()
}

/// Get a named connection from the application context, without opening it.
///
/// # Errors
/// Fails when the name is undefined or its source uses another backend.
/// # Panics
/// Panics outside an application context.
#[track_caller]
pub fn connection_for<DB: Backend>(name: &str) -> Result<Connection<DB>> {
    manager().connection_for(name)
}

/// Begin a writer transaction on the default connection.
///
/// # Errors
/// Fails on connection lookup, writer acquisition or transaction startup.
/// # Panics
/// Panics outside an application context.
#[cfg(feature = "database")]
#[track_caller]
pub fn begin() -> impl Future<Output = Result<AnyTransaction<'static>>> {
    let connection = default_connection();
    async move { connection?.begin().await }
}

/// Run a callback in a writer transaction on the default connection.
/// Commit when the callback succeeds, and roll back when it returns an error.
///
/// # Errors
/// Returns connection lookup, startup, callback, commit, rollback or deferred callback failures.
/// # Panics
/// Panics outside an application context.
///
/// ```no_run
/// # #[cfg(feature = "database")]
/// # async fn example() -> laravel::Result<()> {
/// use laravel::db;
///
/// let order_id = db::transaction(async |tx| {
///     let order = db::query!(tx, "INSERT INTO orders (total) VALUES (100)").insert().await?;
///     db::query!(tx, "INSERT INTO audits (subject) VALUES ('order')").insert().await?;
///     Ok(order.last_insert_id()?)
/// })
/// .await?;
/// # Ok(()) }
/// ```
#[cfg(feature = "database")]
#[track_caller]
pub fn transaction<T, F>(callback: F) -> impl Future<Output = Result<T>>
where
    F: AsyncFnOnce(&mut AnyTransaction<'_>) -> Result<T>,
{
    let connection = default_connection();
    async move { connection?.transaction(callback).await }
}

/// Retry a complete transaction on the default connection after a classified concurrency failure.
/// See [`AnyConnection::transaction_with_attempts`] for the retry rules.
///
/// # Errors
/// Returns connection lookup failures, invalid attempt counts, exhaustion or non-retryable errors.
/// # Panics
/// Panics outside an application context.
#[cfg(feature = "database")]
#[track_caller]
pub fn transaction_with_attempts<T, F>(attempts: u32, callback: F) -> impl Future<Output = Result<T>>
where
    F: AsyncFnOnce(&mut AnyTransaction<'_>) -> Result<T> + Clone,
{
    let connection = default_connection();
    async move { connection?.transaction_with_attempts(attempts, callback).await }
}

/// Call `callback` after each successful managed query on every connection.
/// The callback receives redacted binding values by default.
///
/// # Panics
/// Panics outside an application context, or when the manager isn't registered.
///
/// ```no_run
/// laravel::db::listen(|query| {
///     tracing::debug!(connection = %query.connection, sql = %query.sql, elapsed = ?query.elapsed);
/// });
/// ```
#[track_caller]
pub fn listen(callback: impl Fn(&QueryInfo) + Send + Sync + 'static) {
    manager().listen(callback);
}

/// Run a future with a task-local default connection in the application context.
/// See [`DatabaseManager::using_connection`] for inheritance and restoration behavior.
///
/// # Panics
/// Panics outside an application context, or when the manager isn't registered.
///
/// ```no_run
/// # async fn example() {
/// laravel::db::using_connection("reporting", async {
///     assert_eq!(laravel::db::manager().default_connection_name(), "reporting");
/// }).await;
/// # }
/// ```
pub async fn using_connection<F: Future>(name: impl Into<String>, future: F) -> F::Output {
    manager().using_connection(name, future).await
}

pub(crate) struct DatabaseServiceProvider;

impl ServiceProvider for DatabaseServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.instance(DatabaseManager::new(
            &app.config().database,
            &app.config().app.base_path,
        ));
    }
}
