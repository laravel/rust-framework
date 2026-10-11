//! Named, lazy SQLx connections with scoped read/write routing.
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

mod backend;
pub(crate) mod callbacks;
mod connection;
mod pools;
mod query;
pub(crate) mod routing;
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

use self::pools::Pools;
use self::routing::RoutingState;

pub use self::backend::Backend;
pub use self::callbacks::{AfterCommitError, after_commit};
pub use self::connection::Connection;
pub use self::query::Query;
pub use self::transaction::Transaction;
/// SQLx, re-exported so applications use the framework's driver and value types.
pub use sqlx;

struct Entry {
    id: u64,
    name: String,
    config: ConnectionConfig,
    base_path: PathBuf,
    pools: Mutex<Arc<Pools>>,
}

impl Entry {
    fn new(name: String, config: ConnectionConfig, base_path: PathBuf) -> Arc<Self> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);

        Arc::new(Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            name,
            config,
            base_path,
            pools: Mutex::new(Arc::new(Pools::default())),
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

    /// Add or replace a definition. Existing handles retain their original identity and configuration.
    /// This is safe in provider boot hooks, `booted` callbacks, and during requests.
    pub fn add_connection(&self, name: impl Into<String>, config: ConnectionConfig) {
        let name = name.into();
        let entry = Entry::new(name.clone(), config, self.base_path.clone());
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

    /// Get a named logical connection without opening it. Clones share lazy reader and writer pools.
    ///
    /// # Errors
    /// Fails when the name is undefined or its URL uses another backend.
    pub fn named<DB: Backend>(&self, name: &str) -> Result<Connection<DB>> {
        Connection::new(self.entry(name)?)
    }

    fn entry(&self, name: &str) -> Result<Arc<Entry>> {
        let entry = self
            .registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .connections
            .get(name)
            .cloned();

        entry.ok_or_else(|| Error::msg(500, format!("Database connection `{name}` is not defined")))
    }

    /// Create an unregistered connection. Keep the handle to reuse its pools; lookup and creation do no I/O.
    ///
    /// # Errors
    /// Fails when the URL uses another backend.
    pub fn connect<DB: Backend>(&self, config: ConnectionConfig) -> Result<Connection<DB>> {
        Connection::new(Entry::new("on-demand".into(), config, self.base_path.clone()))
    }

    /// Retire both pools. Existing logical handles reconnect lazily; checked-out transactions may finish.
    /// Unknown names are ignored. Sticky and forced-reader routing state is retained.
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
    /// Existing handles and transactions remain valid; unknown names are ignored.
    pub fn purge(&self, name: &str) {
        let old = {
            let mut registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
            registry.connections.get_mut(name).map(|entry| {
                let fresh = Entry::new(entry.name.clone(), entry.config.clone(), entry.base_path.clone());
                std::mem::replace(entry, fresh)
            })
        };
        drop(old);
    }

    /// Remove a definition from future lookups. Existing handles and transactions remain valid.
    pub fn remove_connection(&self, name: &str) {
        let old = self
            .registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .connections
            .remove(name);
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
