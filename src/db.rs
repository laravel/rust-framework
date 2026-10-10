//! Named, lazy SQLx connections for raw SQL.
//!
//! ```no_run
//! # #[cfg(feature = "database-sqlite")]
//! # async fn example() -> laravel::Result<()> {
//! use laravel::db::{self, sqlx::{Row, Sqlite}};
//! let connection = db::connection::<Sqlite>()?;
//! let users = connection.query("SELECT name FROM users WHERE active = ?")
//!     .bind(true).select().await?;
//! for user in users {
//!     let name: String = user.try_get("name")?;
//! }
//! # Ok(()) }
//! ```

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use sqlx::pool::{PoolConnection, PoolOptions};
use sqlx::{Database, Encode, Executor, Pool, Transaction, Type};
use tokio::sync::OnceCell;

use crate::config::database::{ConnectionConfig, Database as DatabaseConfig};
use crate::container::{Inject, Registrar};
use crate::foundation::ServiceProvider;
use crate::{Error, Result};

/// SQLx, re-exported so applications use the framework's driver and value types.
pub use sqlx;

/// The supported SQLx backends. Driver implementations are enabled by database features.
pub trait Backend: Database + private::Sealed {
    #[doc(hidden)]
    fn accepts(url: &str) -> bool;
    #[doc(hidden)]
    fn options(config: &ConnectionConfig, base_path: &Path) -> Result<<Self::Connection as sqlx::Connection>::Options>;
    #[doc(hidden)]
    fn rows_affected(result: &Self::QueryResult) -> u64;
}

mod private {
    pub trait Sealed {}
}

#[cfg(feature = "database-postgres")]
impl private::Sealed for sqlx::Postgres {}
#[cfg(feature = "database-postgres")]
impl Backend for sqlx::Postgres {
    fn accepts(url: &str) -> bool {
        url.starts_with("postgres://") || url.starts_with("postgresql://")
    }
    fn options(config: &ConnectionConfig, _: &Path) -> Result<sqlx::postgres::PgConnectOptions> {
        Ok(config.url.parse()?)
    }
    fn rows_affected(result: &Self::QueryResult) -> u64 {
        result.rows_affected()
    }
}

#[cfg(feature = "database-mysql")]
impl private::Sealed for sqlx::MySql {}
#[cfg(feature = "database-mysql")]
impl Backend for sqlx::MySql {
    fn accepts(url: &str) -> bool {
        url.starts_with("mysql://")
    }
    fn options(config: &ConnectionConfig, _: &Path) -> Result<sqlx::mysql::MySqlConnectOptions> {
        Ok(config.url.parse()?)
    }
    fn rows_affected(result: &Self::QueryResult) -> u64 {
        result.rows_affected()
    }
}

#[cfg(feature = "database-sqlite")]
impl private::Sealed for sqlx::Sqlite {}
#[cfg(feature = "database-sqlite")]
impl Backend for sqlx::Sqlite {
    fn accepts(url: &str) -> bool {
        url.starts_with("sqlite:")
    }
    fn options(config: &ConnectionConfig, base_path: &Path) -> Result<sqlx::sqlite::SqliteConnectOptions> {
        let options: sqlx::sqlite::SqliteConnectOptions = config.url.parse()?;
        let path = options.get_filename();
        if path == Path::new(":memory:") || path.is_absolute() {
            return Ok(options);
        }

        let path = base_path.join(path);
        Ok(options.filename(path))
    }
    fn rows_affected(result: &Self::QueryResult) -> u64 {
        result.rows_affected()
    }
}

struct Entry {
    name: String,
    config: ConnectionConfig,
    base_path: PathBuf,
    pool: OnceCell<Arc<dyn Any + Send + Sync>>,
}

struct Registry {
    default: String,
    connections: BTreeMap<String, Arc<Entry>>,
}

/// Application-owned connection definitions. Registration and lookup never open a database.
pub struct DatabaseManager {
    base_path: PathBuf,
    registry: Mutex<Registry>,
}

impl DatabaseManager {
    /// Build a manager from configuration, without parsing URLs or constructing pools.
    pub fn new(config: &DatabaseConfig, base_path: impl Into<PathBuf>) -> Self {
        let manager = Self {
            base_path: base_path.into(),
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

    /// Add or replace a definition. Existing handles retain their original pool and configuration.
    /// This is safe in provider boot hooks, `booted` callbacks, and during requests.
    pub fn add_connection(&self, name: impl Into<String>, config: ConnectionConfig) {
        let name = name.into();
        let entry = Arc::new(Entry {
            name: name.clone(),
            config,
            base_path: self.base_path.clone(),
            pool: OnceCell::new(),
        });
        let old = self
            .registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .connections
            .insert(name, entry);
        drop(old);
    }

    /// Choose the default for future lookups. This is application-wide, not a per-request setting.
    pub fn set_default_connection(&self, name: impl Into<String>) {
        let name = name.into();
        self.registry.lock().unwrap_or_else(PoisonError::into_inner).default = name;
    }

    /// Get the default connection without opening it.
    ///
    /// # Errors
    /// Fails when the default name is undefined or its URL uses another backend.
    pub fn connection<DB: Backend>(&self) -> Result<Connection<DB>> {
        let name = self
            .registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .default
            .clone();
        self.named(&name)
    }

    /// Get a named connection without opening it. Clones share one lazily initialized pool.
    ///
    /// # Errors
    /// Fails when the name is undefined or its URL uses another backend.
    pub fn named<DB: Backend>(&self, name: &str) -> Result<Connection<DB>> {
        let entry = self
            .registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .connections
            .get(name)
            .cloned();
        let entry = entry.ok_or_else(|| Error::msg(500, format!("Database connection `{name}` is not defined")))?;
        if !DB::accepts(&entry.config.url) {
            return Err(Error::msg(
                500,
                format!("Database connection `{name}` does not use {}", DB::NAME),
            ));
        }

        Ok(Connection {
            entry,
            backend: std::marker::PhantomData,
        })
    }

    /// Forget a cached pool, retaining its definition for a fresh lazy pool on the next lookup.
    /// Existing handles and transactions remain valid; unknown names are ignored.
    pub fn purge(&self, name: &str) {
        let old = {
            let mut registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
            registry.connections.get_mut(name).map(|entry| {
                let fresh = Arc::new(Entry {
                    name: entry.name.clone(),
                    config: entry.config.clone(),
                    base_path: entry.base_path.clone(),
                    pool: OnceCell::new(),
                });
                std::mem::replace(entry, fresh)
            })
        };
        drop(old);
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

/// A cheap, cloneable handle to one named, backend-specific connection pool.
pub struct Connection<DB: Backend> {
    entry: Arc<Entry>,
    backend: std::marker::PhantomData<DB>,
}

impl<DB: Backend> Clone for Connection<DB> {
    fn clone(&self) -> Self {
        Self {
            entry: Arc::clone(&self.entry),
            backend: std::marker::PhantomData,
        }
    }
}

impl<DB: Backend> fmt::Debug for Connection<DB> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connection")
            .field("name", &self.entry.name)
            .field("backend", &DB::NAME)
            .finish()
    }
}

impl<DB: Backend> Connection<DB> {
    /// The name this handle was registered under.
    pub fn name(&self) -> &str {
        &self.entry.name
    }

    /// Get the native SQLx pool, constructing it lazily. No physical connection is opened until acquired.
    ///
    /// # Errors
    /// Fails when the URL or pool settings are invalid.
    pub async fn pool(&self) -> Result<&Pool<DB>> {
        let pool = self
            .entry
            .pool
            .get_or_try_init(|| async {
                if self.entry.config.max_connections == 0 {
                    return Err(Error::msg(500, "Database max_connections must be greater than zero"));
                }
                let options = DB::options(&self.entry.config, &self.entry.base_path)?;
                let pool = PoolOptions::<DB>::new()
                    .max_connections(self.entry.config.max_connections)
                    .min_connections(0)
                    .acquire_timeout(self.entry.config.acquire_timeout)
                    .idle_timeout(self.entry.config.idle_timeout)
                    .max_lifetime(self.entry.config.max_lifetime)
                    .connect_lazy_with(options);
                Ok::<_, Error>(Arc::new(pool) as Arc<dyn Any + Send + Sync>)
            })
            .await?;

        pool.downcast_ref::<Pool<DB>>()
            .ok_or_else(|| Error::msg(500, "Database pool backend mismatch"))
    }

    /// Acquire one physical connection, opening it on first use.
    ///
    /// # Errors
    /// Fails on invalid configuration, connection failure, timeout, or a closed pool.
    pub async fn acquire(&self) -> Result<PoolConnection<DB>> {
        Ok(self.pool().await?.acquire().await?)
    }

    /// Begin a transaction. Execute its queries against `&mut *transaction`, not the pool.
    ///
    /// # Errors
    /// Fails when acquiring a connection or starting the transaction fails.
    pub async fn begin(&self) -> Result<Transaction<'static, DB>> {
        Ok(self.pool().await?.begin().await?)
    }

    /// Close an initialized pool, waiting for checked-out connections. Does not initialize unused pools.
    /// The pool remains closed for every clone of this handle; register a new definition to reconnect.
    pub async fn close(&self) {
        if let Some(pool) = self.entry.pool.get().and_then(|pool| pool.downcast_ref::<Pool<DB>>()) {
            pool.close().await;
        }
    }

    /// Prepare raw SQL with positional bindings. Nothing executes until a terminal method is awaited.
    /// Dynamic SQL requires SQLx's `AssertSqlSafe` after auditing it for injection vulnerabilities.
    pub fn query(&self, sql: impl sqlx::SqlSafeStr) -> Query<DB> {
        Query {
            connection: self.clone(),
            query: sqlx::query(sql),
        }
    }
}

/// A raw SQL query bound to a connection. Values use SQLx's native encoders.
#[must_use = "a query does nothing until it is executed"]
pub struct Query<DB: Backend> {
    connection: Connection<DB>,
    query: sqlx::query::Query<'static, DB, DB::Arguments>,
}

impl<DB: Backend> Query<DB> {
    /// Bind a value. Use bindings for user input, never string interpolation.
    pub fn bind<'t, T: Encode<'t, DB> + Type<DB>>(mut self, value: T) -> Self {
        self.query = self.query.bind(value);
        self
    }
}

impl<DB: Backend> Query<DB>
where
    for<'c> &'c Pool<DB>: Executor<'c, Database = DB>,
    DB::Arguments: sqlx::IntoArguments<DB>,
{
    /// Fetch all rows of a select query.
    ///
    /// # Errors
    /// Fails on connection, binding, or SQL execution errors.
    pub async fn select(self) -> Result<Vec<DB::Row>> {
        Ok(self.query.fetch_all(self.connection.pool().await?).await?)
    }

    /// Fetch an optional single row.
    ///
    /// # Errors
    /// Fails on connection, binding, or SQL execution errors.
    pub async fn select_one(self) -> Result<Option<DB::Row>> {
        Ok(self.query.fetch_optional(self.connection.pool().await?).await?)
    }

    /// Execute a statement and return the native result, including affected rows and driver-specific metadata.
    ///
    /// # Errors
    /// Fails on connection, binding, or SQL execution errors.
    pub async fn statement(self) -> Result<DB::QueryResult> {
        Ok(self.query.execute(self.connection.pool().await?).await?)
    }

    /// Execute an insert, returning the native result (including last insert ID where supported).
    ///
    /// # Errors
    /// Fails on connection, binding, or SQL execution errors.
    pub async fn insert(self) -> Result<DB::QueryResult> {
        self.statement().await
    }

    /// Execute an update and return the affected row count.
    ///
    /// # Errors
    /// Fails on connection, binding, or SQL execution errors.
    pub async fn update(self) -> Result<u64> {
        Ok(DB::rows_affected(&self.statement().await?))
    }

    /// Execute a delete and return the affected row count.
    ///
    /// # Errors
    /// Fails on connection, binding, or SQL execution errors.
    pub async fn delete(self) -> Result<u64> {
        self.update().await
    }
}

/// Resolve the application's database manager from its context.
///
/// # Panics
/// Panics outside an application context or when the manager has not been registered.
#[track_caller]
pub fn manager() -> Inject<DatabaseManager> {
    crate::resolve()
}

/// Get the default connection from the application context, without opening it.
///
/// # Errors
/// Fails when the default is undefined or uses another backend.
/// # Panics
/// Panics outside an application context.
#[track_caller]
pub fn connection<DB: Backend>() -> Result<Connection<DB>> {
    manager().connection()
}

/// Get a named connection from the application context, without opening it.
///
/// # Errors
/// Fails when the name is undefined or uses another backend.
/// # Panics
/// Panics outside an application context.
#[track_caller]
pub fn named<DB: Backend>(name: &str) -> Result<Connection<DB>> {
    manager().named(name)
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
