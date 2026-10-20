//! The `cache` configuration section: named stores and their key prefix.

use std::any::{Any, type_name};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use jiff::ZonedArithmetic;

use super::{App, Env};

/// The cache: any number of named stores, each using a built-in or registered driver.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `default` | `CACHE_STORE` | `memory` |
/// | `prefix` | `CACHE_PREFIX` | the app's name, as `my_app_cache_` |
/// | `stores` | | `memory`, `database`, `redis`, `null`, and `failover` over `database` then `memory` |
///
/// The `database` store reads `DB_CACHE_CONNECTION`, `DB_CACHE_TABLE`, `DB_CACHE_LOCK_CONNECTION`
/// and `DB_CACHE_LOCK_TABLE`, and the `redis` store reads `REDIS_CACHE_CONNECTION` and
/// `REDIS_CACHE_LOCK_CONNECTION`. No store is opened while reading configuration.
///
/// ```
/// use laravel::config::Env;
/// use laravel::config::cache::{Cache, DatabaseStore};
///
/// pub fn config(env: &Env) -> Cache {
///     let mut cache = Cache::from_env(env);
///
///     cache.add_store("reports", DatabaseStore::new().connection("reporting").table("report_cache"));
///
///     cache
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cache {
    /// The name of the store the `laravel::cache` helpers use.
    pub default: String,
    /// Prepended to every key, so applications sharing a store don't collide.
    pub prefix: String,
    /// Store definitions, keyed by arbitrary application-defined names.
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
            .add_store("null", StoreConfig::Null)
            .add_store("failover", StoreConfig::failover(["database", "memory"]));

        cache
    }
}

impl Cache {
    /// Read the section from the environment, over its defaults.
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

    /// Add a named store, replacing any store with the same name.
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
    /// application has its own, so tests never share cached values.
    Memory,
    /// In a database table, which the application creates with the cache table schema.
    Database(DatabaseStore),
    /// In Redis, through a named Redis connection. Needs the `redis` feature.
    Redis(RedisStore),
    /// Nowhere: every read misses. Useful for turning caching off.
    Null,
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

    /// A store using other stores, by name, in order: each operation uses the first that
    /// doesn't fail, so the cache keeps working while one is down.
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
            Self::Null => "null",
            Self::Failover(_) => "failover",
            Self::Custom(store) => &store.driver,
        }
    }
}

/// A store using other stores, in order: the `failover` driver. See [`StoreConfig::failover`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailoverStore {
    /// The names of the stores to use, first to last.
    pub stores: Vec<String>,
}

/// A store using a driver an application or package registered by name: what
/// [`StoreConfig::custom`] returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomStore {
    /// The driver's name, matched case-insensitively.
    pub driver: String,
    /// The store's own settings, which the driver's factory reads with
    /// [`StoreDefinition::settings`](crate::cache::StoreDefinition::settings).
    pub settings: Option<DriverSettings>,
}

impl CustomStore {
    /// Give the store settings of the driver's own type, for a driver that several stores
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

/// A custom driver's settings, of the driver's own type. Clones share them.
#[derive(Clone)]
pub struct DriverSettings {
    value: Arc<dyn Settings>,
    type_name: &'static str,
}

/// Settings that can be read back as their own type, and shown in debug output.
trait Settings: Any + fmt::Debug + Send + Sync {}

impl<T: Any + fmt::Debug + Send + Sync> Settings for T {}

impl DriverSettings {
    fn new<T: fmt::Debug + Send + Sync + 'static>(settings: T) -> Self {
        Self {
            value: Arc::new(settings),
            type_name: type_name::<T>(),
        }
    }

    /// The settings as a `T`, or `None` when they're of another type.
    #[must_use]
    pub fn get<T: 'static>(&self) -> Option<&T> {
        let value: &dyn Any = &*self.value;

        value.downcast_ref()
    }

    /// The name of the settings' type, for error messages.
    #[must_use]
    pub const fn type_name(&self) -> &'static str {
        self.type_name
    }
}

impl fmt::Debug for DriverSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.value.fmt(f)
    }
}

impl PartialEq for DriverSettings {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.value, &other.value)
    }
}

impl Eq for DriverSettings {}

/// A store keeping values in a database table, and locks in another: the `database` driver.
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
    /// How often expired values and locks are deleted in the background, or `None` to never
    /// delete them automatically. Defaults to an hour.
    pub prune_every: Option<Duration>,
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
            prune_every: Some(Duration::from_hours(1)),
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

    /// Use a named database connection rather than the default one.
    #[must_use]
    pub fn connection(mut self, name: impl Into<String>) -> Self {
        self.connection = Some(name.into());
        self
    }

    /// Use another table.
    #[must_use]
    pub fn table(mut self, table: impl Into<String>) -> Self {
        self.table = table.into();
        self
    }

    /// Keep locks on a named database connection rather than the store's.
    #[must_use]
    pub fn lock_connection(mut self, name: impl Into<String>) -> Self {
        self.lock_connection = Some(name.into());
        self
    }

    /// Keep locks in another table.
    #[must_use]
    pub fn lock_table(mut self, table: impl Into<String>) -> Self {
        self.lock_table = table.into();
        self
    }

    /// Delete expired values and locks in the background at most this often, such as
    /// `30.minutes()` with [`ToSpan`](crate::time::ToSpan) in scope. Every process sharing the
    /// tables counts as one: a prune in one process skips the rest until the interval passes.
    /// A zero interval turns pruning off.
    ///
    /// ```
    /// use laravel::config::cache::DatabaseStore;
    /// use laravel::time::ToSpan;
    ///
    /// let store = DatabaseStore::new().prune_every(30.minutes());
    /// ```
    #[must_use]
    pub fn prune_every(mut self, interval: impl Into<ZonedArithmetic>) -> Self {
        self.prune_every = Some(crate::clock::exact_duration(interval)).filter(|interval| !interval.is_zero());
        self
    }

    /// Never delete expired values and locks in the background. Run `cache:prune` yourself,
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

/// A store keeping values and locks in Redis: the `redis` driver.
///
/// Flushing the store runs `FLUSHDB` on its connection's database, which removes every key in it.
/// Keep locks on another connection's database, as the default does, so flushing keeps them.
///
/// ```
/// use laravel::config::cache::RedisStore;
///
/// let store = RedisStore::new().connection("reports");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedisStore {
    /// The Redis connection's name: `cache` by default.
    pub connection: String,
    /// The Redis connection for locks: `default` by default.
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

    /// Use another Redis connection.
    #[must_use]
    pub fn connection(mut self, name: impl Into<String>) -> Self {
        self.connection = name.into();
        self
    }

    /// Keep locks on another Redis connection.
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

/// The key prefix named after the application: `My App` uses `my_app_cache_`.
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
            ["database", "failover", "memory", "null", "redis"]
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

        assert_eq!(DatabaseStore::new().prune_every, Some(Duration::from_hours(1)));
        assert_eq!(
            DatabaseStore::new().prune_every(30.minutes()).prune_every,
            Some(Duration::from_mins(30))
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
