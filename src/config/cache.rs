//! The `cache` configuration section: named stores and their key prefix.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use jiff::ZonedDateTimeArithmetic;

use super::app::App;
use super::{DriverSettings, Env};
use crate::time::ExactDuration;

/// The cache: any number of named stores, each using a built-in or registered driver.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `default` | `CACHE_STORE` | `memory` |
/// | `prefix` | `CACHE_PREFIX` | the app's name, as `my_app_cache_` |
/// | `stores` | | `memory`, `database`, `redis`, `discard`, and `failover` over `database` then `memory` |
///
/// The `database` store reads `DB_CACHE_CONNECTION`, `DB_CACHE_TABLE`, `DB_CACHE_LOCK_CONNECTION`
/// and `DB_CACHE_LOCK_TABLE`, and the `redis` store reads `REDIS_CACHE_CONNECTION` and
/// `REDIS_CACHE_LOCK_CONNECTION`. Reading configuration opens no store.
///
/// When `default` names no store, the application doesn't start. A store's name isn't part of its
/// keys, so two stores that use one table share their values.
///
/// ```
/// use laravel::config::cache::{Cache, DatabaseStore};
/// use laravel::config::{self, Env};
///
/// #[config::section]
/// fn cache(env: &Env) -> Cache {
///     let mut cache = Cache::from_env(env);
///
///     cache.add_store("reports", DatabaseStore::new().connection("reporting").table("report_cache"));
///
///     cache
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cache {
    /// The name of the store the `laravel::cache` helpers use unless you name another.
    pub default: String,
    /// Prepended to every key, so applications sharing a store don't collide.
    pub prefix: String,
    /// The stores, by name.
    pub stores: BTreeMap<String, StoreConfig>,
}

impl Default for Cache {
    fn default() -> Self {
        let mut cache = Self {
            default: "memory".into(),
            prefix: prefix(&App::default().name),
            stores: BTreeMap::new(),
        };
        cache
            .add_store("memory", StoreConfig::Memory)
            .add_store("database", DatabaseStore::new())
            .add_store("redis", RedisStore::new())
            .add_store("discard", StoreConfig::Discard)
            .add_store("failover", StoreConfig::failover(["database", "memory"]));

        cache
    }
}

impl Cache {
    /// Reads the section from the environment, over its defaults.
    pub fn from_env(env: &Env) -> Self {
        let mut cache = Self::default();
        cache.default = env.get("CACHE_STORE").unwrap_or(cache.default);
        cache.prefix = env
            .get("CACHE_PREFIX")
            .or_else(|| env.get::<String>("APP_NAME").map(|name| prefix(&name)))
            .unwrap_or(cache.prefix);
        cache.add_store("database", DatabaseStore::from_env(env));
        cache.add_store("redis", RedisStore::from_env(env));

        cache
    }

    /// Adds a named store, replacing any store with the same name.
    ///
    /// ```
    /// use laravel::config::cache::{Cache, DatabaseStore, StoreConfig};
    ///
    /// let mut cache = Cache::default();
    /// cache.add_store("local", StoreConfig::Memory);
    /// cache.add_store("reports", DatabaseStore::new().table("report_cache"));
    /// ```
    pub fn add_store(&mut self, name: impl Into<String>, store: impl Into<StoreConfig>) -> &mut Self {
        self.stores.insert(name.into(), store.into());

        self
    }
}

/// How a named store keeps its values.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum StoreConfig {
    /// In the application's memory, for as long as the application runs. Each
    /// application has its own memory store, so tests never share cached values.
    Memory,
    /// In a database table, which the application creates with the cache table schema.
    Database(DatabaseStore),
    /// In Redis, through a named Redis connection. Needs the `redis` feature. Without it, every
    /// operation on the store fails, so a failover store moves on to its next store.
    Redis(RedisStore),
    /// Nowhere: every read misses. Use it to turn caching off.
    Discard,
    /// In the first of several other stores that works. See [`StoreConfig::failover`].
    Failover(FailoverStore),
    /// With a driver an application or package registered by name. See [`StoreConfig::custom`].
    Custom(CustomStore),
}

impl StoreConfig {
    /// A store using a driver registered with [`Drivers::extend`](crate::cache::Drivers::extend).
    ///
    /// ```
    /// use laravel::config::cache::{Cache, StoreConfig};
    ///
    /// let mut cache = Cache::default();
    /// cache.add_store("dynamodb", StoreConfig::custom("dynamodb"));
    /// ```
    ///
    /// When several stores use one driver differently, give each its own
    /// [settings](CustomStore::settings).
    pub fn custom(driver: impl Into<String>) -> CustomStore {
        CustomStore {
            driver: driver.into(),
            settings: None,
        }
    }

    /// A store using other stores, by name, in order. Each operation uses the first store that
    /// doesn't fail, so the cache keeps working while one store is down.
    ///
    /// When a store fails, operations skip it for the next 10 seconds, then try it again. The last
    /// store is never skipped, and when every store fails, the operation returns the last store's
    /// error. An error about the value, such as incrementing a value that isn't an integer, comes
    /// back from the store that holds the value rather than failing over.
    ///
    /// Values aren't copied between stores. A value written to a later store during an outage is
    /// hidden while the first store works, and can reappear during a later outage, even after it's
    /// forgotten or flushed. Locks always use the first store, so while it's down, lock operations
    /// return its error. Each name must be a configured store, and the stores can't lead back to
    /// this one, or the application doesn't start.
    ///
    /// ```
    /// use laravel::config::cache::{Cache, StoreConfig};
    ///
    /// let mut cache = Cache::default();
    /// cache.add_store("resilient", StoreConfig::failover(["database", "memory"]));
    /// ```
    pub fn failover(stores: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::Failover(FailoverStore {
            stores: stores.into_iter().map(Into::into).collect(),
        })
    }

    /// The name of the driver that keeps the store's values.
    #[must_use]
    pub fn driver(&self) -> &str {
        match self {
            Self::Memory => "memory",
            Self::Database(_) => "database",
            Self::Redis(_) => "redis",
            Self::Discard => "discard",
            Self::Failover(_) => "failover",
            Self::Custom(store) => &store.driver,
        }
    }
}

/// A store using other stores, in order, with the `failover` driver. See [`StoreConfig::failover`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailoverStore {
    /// The names of the stores to use, first to last.
    pub stores: Vec<String>,
}

/// A store using a driver that an application or package registered by name.
/// [`StoreConfig::custom`] returns one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomStore {
    /// The driver's name, matched case-insensitively.
    pub driver: String,
    /// The store's own settings, which the driver's factory reads with
    /// [`StoreDefinition::settings`](crate::cache::StoreDefinition::settings).
    pub settings: Option<DriverSettings>,
}

impl CustomStore {
    /// Gives the store settings of the driver's own type, for a driver that several stores
    /// use differently.
    ///
    /// ```
    /// use laravel::config::cache::{Cache, StoreConfig};
    ///
    /// #[derive(Debug)]
    /// struct DynamoDbSettings { table: String }
    ///
    /// let mut cache = Cache::default();
    /// cache.add_store(
    ///     "reports",
    ///     StoreConfig::custom("dynamodb").settings(DynamoDbSettings { table: "reports".into() }),
    /// );
    /// ```
    #[must_use]
    pub fn settings<T: fmt::Debug + Send + Sync + 'static>(mut self, settings: T) -> Self {
        self.settings = Some(DriverSettings::new(settings));
        self
    }
}

impl From<CustomStore> for StoreConfig {
    fn from(store: CustomStore) -> Self {
        Self::Custom(store)
    }
}

/// A store keeping values in a database table and locks in another, with the `database` driver.
///
/// Keys include the cache prefix and must fit the table's `key` column. Table names may contain
/// only letters, digits, and underscores, optionally qualified by a schema. A store without a
/// `connection` uses the default connection at the time of each operation, including a scoped
/// default from [`db::using_connection`](crate::db::using_connection).
///
/// Inside a transaction on the store's connection, cache operations join the transaction. A
/// rollback discards their writes, and other processes see them only after the commit. A
/// [memo](crate::cache::Repository::memo) doesn't roll back, so it can return a discarded value
/// until its scope ends. Reads may use a read replica unless the connection is sticky, but `add`
/// and counters read from the writer. On PostgreSQL and MySQL, locks stay outside any transaction,
/// so other processes see them at once and a rollback doesn't release them. On SQLite, which allows
/// one writer, a lock joins the transaction.
///
/// The store prunes expired values and locks in the background after a write, at most once per
/// [`prune_every`](Self::prune_every) interval. Requests never wait for the prune. A failed prune
/// logs a warning and runs again later.
///
/// ```
/// use laravel::config::cache::DatabaseStore;
///
/// let store = DatabaseStore::new().connection("reporting").table("report_cache");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseStore {
    /// The database connection's name, or `None` for the default connection.
    pub connection: Option<String>,
    /// The table, optionally qualified by its schema, as `cache.entries`.
    pub table: String,
    /// The database connection for locks, or `None` for the store's connection.
    pub lock_connection: Option<String>,
    /// The table for locks, optionally qualified by its schema.
    pub lock_table: String,
    /// How often the store deletes expired values and locks in the background, or `None` to
    /// never delete them automatically. Defaults to an hour.
    pub prune_every: Option<ExactDuration>,
}

impl DatabaseStore {
    /// A store using the default database connection, the `cache` table and the `cache_locks` table.
    #[must_use]
    pub fn new() -> Self {
        Self {
            connection: None,
            table: "cache".into(),
            lock_connection: None,
            lock_table: "cache_locks".into(),
            prune_every: Some(Duration::from_hours(1).into()),
        }
    }

    /// A store using `DB_CACHE_CONNECTION`, `DB_CACHE_TABLE`, `DB_CACHE_LOCK_CONNECTION` and
    /// `DB_CACHE_LOCK_TABLE`, when they're set.
    pub fn from_env(env: &Env) -> Self {
        let store = Self::new();

        Self {
            connection: env.get("DB_CACHE_CONNECTION").or(store.connection),
            table: env.get("DB_CACHE_TABLE").unwrap_or(store.table),
            lock_connection: env.get("DB_CACHE_LOCK_CONNECTION").or(store.lock_connection),
            lock_table: env.get("DB_CACHE_LOCK_TABLE").unwrap_or(store.lock_table),
            ..store
        }
    }

    /// Uses a named database connection rather than the default one.
    #[must_use]
    pub fn connection(mut self, name: impl Into<String>) -> Self {
        self.connection = Some(name.into());
        self
    }

    /// Uses another table, optionally qualified by its schema.
    #[must_use]
    pub fn table(mut self, table: impl Into<String>) -> Self {
        self.table = table.into();
        self
    }

    /// Keeps locks on a named database connection rather than the store's.
    #[must_use]
    pub fn lock_connection(mut self, name: impl Into<String>) -> Self {
        self.lock_connection = Some(name.into());
        self
    }

    /// Keeps locks in another table.
    #[must_use]
    pub fn lock_table(mut self, table: impl Into<String>) -> Self {
        self.lock_table = table.into();
        self
    }

    /// Deletes expired values and locks in the background at most this often, such as
    /// `30.minutes()` with [`ToSpan`](crate::time::ToSpan) in scope. The processes sharing the
    /// tables prune once per interval between them. After one process prunes, the others skip
    /// pruning until the interval passes. A zero interval turns pruning off.
    ///
    /// ```
    /// use laravel::config::cache::DatabaseStore;
    /// use laravel::time::ToSpan;
    ///
    /// let store = DatabaseStore::new().prune_every(30.minutes());
    /// ```
    #[must_use]
    pub fn prune_every(mut self, interval: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.prune_every =
            Some(ExactDuration::from(crate::clock::exact_duration(interval))).filter(|interval| !interval.is_zero());
        self
    }

    /// Turns off deleting expired values and locks in the background. Run `cache:prune` yourself,
    /// such as from the scheduler, to delete them.
    #[must_use]
    pub const fn without_pruning(mut self) -> Self {
        self.prune_every = None;
        self
    }
}

impl Default for DatabaseStore {
    fn default() -> Self {
        Self::new()
    }
}

impl From<DatabaseStore> for StoreConfig {
    fn from(store: DatabaseStore) -> Self {
        Self::Database(store)
    }
}

/// A store keeping values and locks in Redis, with the `redis` driver.
///
/// Flushing the store runs `FLUSHDB` on its connection's database, which removes every key in it.
/// Keep locks on another connection's database, as the default does, so flushing keeps them.
/// When both connections use one database, a value and a lock with the same name are one key.
///
/// ```
/// use laravel::config::cache::RedisStore;
///
/// let store = RedisStore::new().connection("reports");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedisStore {
    /// The Redis connection's name, `cache` by default.
    pub connection: String,
    /// The Redis connection for locks, `default` by default.
    pub lock_connection: String,
}

impl RedisStore {
    /// A store using the `cache` Redis connection, with locks on the `default` connection.
    #[must_use]
    pub fn new() -> Self {
        Self {
            connection: "cache".into(),
            lock_connection: "default".into(),
        }
    }

    /// A store using `REDIS_CACHE_CONNECTION` and `REDIS_CACHE_LOCK_CONNECTION`, when they're set.
    pub fn from_env(env: &Env) -> Self {
        let store = Self::new();

        Self {
            connection: env.get("REDIS_CACHE_CONNECTION").unwrap_or(store.connection),
            lock_connection: env.get("REDIS_CACHE_LOCK_CONNECTION").unwrap_or(store.lock_connection),
        }
    }

    /// Uses another Redis connection.
    #[must_use]
    pub fn connection(mut self, name: impl Into<String>) -> Self {
        self.connection = name.into();
        self
    }

    /// Keeps locks on another Redis connection.
    #[must_use]
    pub fn lock_connection(mut self, name: impl Into<String>) -> Self {
        self.lock_connection = name.into();
        self
    }
}

impl Default for RedisStore {
    fn default() -> Self {
        Self::new()
    }
}

impl From<RedisStore> for StoreConfig {
    fn from(store: RedisStore) -> Self {
        Self::Redis(store)
    }
}

fn prefix(app_name: &str) -> String {
    format!("{}_cache_", super::app::slug(app_name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_define_every_built_in_store() {
        let cache = Cache::default();

        assert_eq!(cache.default, "memory");
        assert_eq!(cache.prefix, "laravel_cache_");
        assert_eq!(
            cache.stores.keys().collect::<Vec<_>>(),
            ["database", "discard", "failover", "memory", "redis"]
        );
        assert_eq!(cache.stores["failover"], StoreConfig::failover(["database", "memory"]));
        assert_eq!(cache.stores["database"], DatabaseStore::new().into());
        assert_eq!(
            cache.stores["redis"],
            RedisStore::new().connection("cache").lock_connection("default").into()
        );
    }

    #[test]
    fn the_environment_selects_the_store_and_its_table() {
        let env = Env::from_iter([
            ("CACHE_STORE", "database"),
            ("DB_CACHE_CONNECTION", "cache"),
            ("DB_CACHE_TABLE", "cache_entries"),
            ("DB_CACHE_LOCK_CONNECTION", "locks"),
            ("DB_CACHE_LOCK_TABLE", "cache_entry_locks"),
            ("REDIS_CACHE_CONNECTION", "values"),
            ("REDIS_CACHE_LOCK_CONNECTION", "locks"),
        ]);
        let cache = Cache::from_env(&env);

        assert_eq!(cache.default, "database");
        assert_eq!(
            cache.stores["database"],
            DatabaseStore::new()
                .connection("cache")
                .table("cache_entries")
                .lock_connection("locks")
                .lock_table("cache_entry_locks")
                .into()
        );
        assert_eq!(
            cache.stores["redis"],
            RedisStore::new().connection("values").lock_connection("locks").into()
        );
    }

    #[test]
    fn database_stores_prune_hourly_unless_told_otherwise() {
        use crate::time::ToSpan;

        assert_eq!(DatabaseStore::new().prune_every, Some(1.hours().into()));
        assert_eq!(
            DatabaseStore::new().prune_every(30.minutes()).prune_every,
            Some(30.minutes().into())
        );
        assert_eq!(DatabaseStore::new().prune_every(Duration::ZERO).prune_every, None);
        assert_eq!(DatabaseStore::new().without_pruning().prune_every, None);
    }

    #[test]
    fn the_prefix_follows_the_app_name_unless_set() {
        let named = Cache::from_env(&Env::from_iter([("APP_NAME", "My App")]));
        let prefixed = Cache::from_env(&Env::from_iter([("APP_NAME", "My App"), ("CACHE_PREFIX", "shared:")]));

        assert_eq!(named.prefix, "my_app_cache_");
        assert_eq!(prefixed.prefix, "shared:");
    }
}
