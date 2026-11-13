//! Talk to Redis for counters, queues, pub/sub, and anything else you keep in memory across processes.
//!
//! This module gives you named Redis connections from `config.redis`. A [`Connection`] runs any
//! command of the [`client`] crate: its typed [`Commands`], pipelines, and scripts. Looking up a
//! connection never opens it. The connection's first command opens it.
//!
//! TLS connections use rustls. Building the application installs rustls's `ring` crypto provider
//! for the whole process, unless the application installed one first. To use another provider,
//! such as `aws-lc-rs`, install it in `main` before the application starts.
//!
//! ```no_run
//! # async fn example() -> laravel::Result<()> {
//! use laravel::redis::{self, Commands};
//!
//! redis::default_connection()?.set_ex("user:1:name", "Taylor", 60).await?;
//! let name = redis::default_connection()?.get("user:1:name").await?;
//! let visits = redis::connection("cache")?.incr("visits", 1).await?;
//! # Ok(()) }
//! ```
//!
//! The [Redis guide](https://github.com/laravel/rust-framework/blob/main/docs/redis.md) covers
//! configuration, clusters, pipelines, scripts, and pub/sub.

mod connection;
mod message;
mod pending;
mod subscription;

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use crate::Result;
use crate::config::redis::{ConnectionConfig, Redis as RedisConfig};
use crate::container::{Inject, Registrar};
use crate::foundation::ServiceProvider;

pub use self::connection::Connection;
pub use self::message::Message;
pub use self::pending::{PendingCommand, PendingScript};
pub use self::subscription::Subscription;
/// The `redis` crate, re-exported so applications use the framework's version of its pipelines, scripts, values
/// and errors.
pub use ::redis as client;
/// Typed methods for Redis commands, such as `get`, `set_ex`, `incr` and `hgetall`, on any [`Connection`].
///
/// Each method returns a fixed type. For example, `get` returns `Option<String>`. For other return types, such as
/// bytes, use [`client::AsyncCommands`].
pub use ::redis::AsyncTypedCommands as Commands;

/// The application's Redis connections, by name. Registration and lookup never open a connection.
///
/// Resolve it with [`manager`] or inject it with `Inject<RedisManager>`.
pub struct RedisManager {
    default: String,
    registry: Mutex<Registry>,
}

struct Registry {
    definitions: BTreeMap<String, ConnectionConfig>,
    connections: BTreeMap<String, Connection>,
}

impl RedisManager {
    /// Build a manager from configuration, without connecting.
    pub fn new(config: &RedisConfig) -> Self {
        Self {
            default: config.default.clone(),
            registry: Mutex::new(Registry {
                definitions: config.connections.clone(),
                connections: BTreeMap::new(),
            }),
        }
    }

    /// Get the default connection, named by `config.redis.default`, without opening it.
    ///
    /// # Errors
    ///
    /// Fails when the default connection isn't defined, or its configuration is invalid.
    pub fn default_connection(&self) -> Result<Connection> {
        self.connection(&self.default)
    }

    /// Get a connection by name, without opening it. Every lookup of a name shares one connection.
    ///
    /// # Errors
    ///
    /// Fails when the name isn't defined, or its configuration is invalid, such as a URL that doesn't parse or a
    /// cluster with a database other than 0.
    pub fn connection(&self, name: &str) -> Result<Connection> {
        let mut registry = self.lock();
        if let Some(connection) = registry.connections.get(name) {
            return Ok(connection.clone());
        }

        let config = registry
            .definitions
            .get(name)
            .ok_or_else(|| crate::error::fail(format!("Redis connection `{name}` isn't defined")))?;
        let connection = Connection::new(name, config)?;
        registry.connections.insert(name.to_owned(), connection.clone());

        Ok(connection)
    }

    /// Add or replace a connection for future lookups. Handles to a replaced connection keep working, and the
    /// replaced connection closes once they're dropped.
    ///
    /// ```no_run
    /// # async fn example() {
    /// use laravel::config::redis::ConnectionConfig;
    ///
    /// laravel::redis::manager().add_connection("reports", ConnectionConfig::new("redis://reports.internal:6379"));
    /// # }
    /// ```
    pub fn add_connection(&self, name: impl Into<String>, config: ConnectionConfig) {
        let name = name.into();
        let mut registry = self.lock();
        registry.connections.remove(&name);
        registry.definitions.insert(name, config);
    }

    /// Give future lookups of a connection a fresh connection. Existing handles keep working, and the old
    /// connection closes once they're dropped. Unknown names are ignored.
    pub fn purge(&self, name: &str) {
        self.lock().connections.remove(name);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl std::fmt::Debug for RedisManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<String> = self.lock().definitions.keys().cloned().collect();
        f.debug_struct("RedisManager")
            .field("default", &self.default)
            .field("connections", &names)
            .finish()
    }
}

/// Resolve the application's Redis manager from its context.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
#[must_use]
pub fn manager() -> Inject<RedisManager> {
    crate::container::built("laravel::redis::manager()")
}

/// Get the default connection, named by `config.redis.default`, without opening it.
///
/// # Errors
///
/// Fails when the default connection isn't defined, or its configuration is invalid.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn default_connection() -> Result<Connection> {
    manager().default_connection()
}

/// Get a connection by name, without opening it. See [`RedisManager::connection`].
///
/// # Errors
///
/// Fails when the name isn't defined, or its configuration is invalid.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn connection(name: &str) -> Result<Connection> {
    manager().connection(name)
}

/// A lifetime in whole milliseconds, as `PX` and `PEXPIRE` take it. It's at least one, since Redis rejects zero.
pub(crate) fn milliseconds(lifetime: std::time::Duration) -> u64 {
    // Redis rejects lifetimes that overflow a signed 64-bit time once added to now, so cap them at millions of years...
    const LONGEST: u64 = i64::MAX as u64 / 2;

    u64::try_from(lifetime.as_millis())
        .unwrap_or(u64::MAX)
        .clamp(1, LONGEST)
}

pub(crate) struct RedisServiceProvider;

impl ServiceProvider for RedisServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.instance(RedisManager::new(&app.config().redis));
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::milliseconds;

    #[test]
    fn lifetimes_are_whole_milliseconds_redis_accepts() {
        assert_eq!(milliseconds(Duration::ZERO), 1);
        assert_eq!(milliseconds(Duration::from_micros(1_500)), 1);
        assert_eq!(milliseconds(Duration::from_secs(60)), 60_000);
        assert_eq!(milliseconds(Duration::MAX), i64::MAX as u64 / 2);
    }
}
