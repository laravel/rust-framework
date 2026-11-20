//! Store slow results, such as a report or an API response, and read them back on later requests.
//!
//! The cache keeps typed values in named stores, each backed by a driver: `memory`, `database`,
//! `redis`, `failover`, `discard`, or one you register with [`Drivers::extend`]. The functions in
//! this module use the default store, which `CACHE_STORE` names, and [`store`] picks another store
//! by name. [`lock`] gives you an atomic lock that every process using the store shares.
//!
//! ```no_run
//! # #[derive(serde::Serialize, serde::Deserialize)] struct User;
//! # #[derive(serde::Serialize, serde::Deserialize)] struct Report;
//! # async fn generate_report() -> laravel::Result<Report> { Ok(Report) }
//! use laravel::cache;
//! use laravel::time::ToSpan;
//!
//! # async fn example(user: User) -> laravel::Result<()> {
//! cache::put("user:42", &user, 5.minutes()).await?;
//! let user: Option<User> = cache::get("user:42").await?;
//!
//! let report: Report = cache::store("reports")?
//!     .remember("monthly", 10.minutes(), || async { generate_report().await })
//!     .await?;
//! # Ok(()) }
//! ```
//!
//! The cache manager creates each store on first use. A store connects to its backend only when
//! it first reads or writes a value, so an unreachable database never stops the application from
//! booting.
//!
//! The [cache guide](https://github.com/laravel/rust-framework/blob/1.x/docs/cache.md) covers
//! configuration, locks, and testing.

#[cfg(feature = "database")]
mod database;
mod drivers;
mod failover;
mod lazy;
mod lock;
mod memo;
mod memory;
#[cfg(feature = "redis")]
mod redis;
mod repository;
mod store;

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use jiff::ZonedDateTimeArithmetic;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::Result;
use crate::config::cache::{Cache as CacheConfig, StoreConfig};
use crate::console::{Console, clap};
use crate::container::{Container, Inject, Registrar};
use crate::foundation::ServiceProvider;

use self::store::ErasedStore;

pub(crate) use self::drivers::Factories;
pub use self::drivers::{Drivers, StoreDefinition};
pub use self::lock::{Block, Lock, LockTimeout};
pub(crate) use self::memo::Memos;
pub use self::memory::MemoryStore;
pub use self::repository::Repository;
pub use self::store::{DiscardStore, Store};

/// The application's cache stores, by name. Looking a store up never opens its backend.
///
/// Resolve it with [`manager`] or inject it with `Inject<CacheManager>`.
pub struct CacheManager {
    default: String,
    prefix: Arc<str>,
    stores: Mutex<BTreeMap<String, Slot>>,
    drivers: Factories,
    /// Gives drivers' factories, and the database store, the application's services.
    services: Container,
}

enum Slot {
    Defined(StoreConfig),
    Created { id: u64, store: Arc<dyn ErasedStore> },
}

impl Slot {
    fn created(store: Arc<dyn ErasedStore>) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);

        Self::Created {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            store,
        }
    }
}

impl CacheManager {
    pub(crate) fn new(config: &CacheConfig, drivers: Factories, services: Container) -> Self {
        let stores = config
            .stores
            .iter()
            .map(|(name, store)| (name.clone(), Slot::Defined(store.clone())))
            .collect();

        Self {
            default: config.default.clone(),
            prefix: config.prefix.as_str().into(),
            stores: Mutex::new(stores),
            drivers,
            services,
        }
    }

    /// A store by name. The first lookup creates the store, and later lookups share it.
    ///
    /// ```no_run
    /// # async fn example(cache: laravel::container::Inject<laravel::cache::CacheManager>) -> laravel::Result<()> {
    /// let visits: Option<i64> = cache.store("database")?.get("visits").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when no store has the name, or when its configuration is invalid, such as a database
    /// store whose table name isn't an identifier. A store whose driver needs a Cargo feature that
    /// isn't enabled fails on its first operation instead.
    pub fn store(&self, name: &str) -> Result<Repository> {
        let (id, store) = self.resolve(name)?;

        Ok(Repository::new(name, Arc::clone(&self.prefix), store, id))
    }

    fn resolve(&self, name: &str) -> Result<(u64, Arc<dyn ErasedStore>)> {
        let config = match self.stores.lock().unwrap_or_else(PoisonError::into_inner).get(name) {
            None => return Err(crate::error::fail(format!("cache store `{name}` isn't defined"))),
            Some(Slot::Created { id, store }) => return Ok((*id, Arc::clone(store))),
            Some(Slot::Defined(config)) => config.clone(),
        };

        // Create outside the lock, since a failover store resolves the stores it uses...
        let created = self.create(name, &config)?;

        let mut stores = self.stores.lock().unwrap_or_else(PoisonError::into_inner);
        let slot = stores.entry(name.to_owned()).or_insert(Slot::Defined(config));
        if let Slot::Defined(_) = slot {
            *slot = Slot::created(created);
        }
        let Slot::Created { id, store } = slot else {
            unreachable!("the store was just created");
        };

        let resolved = (*id, Arc::clone(store));
        drop(stores);

        Ok(resolved)
    }

    /// The default store, named by `config.cache.default`.
    ///
    /// # Errors
    ///
    /// Fails when no store has the default name, or its configuration is invalid.
    pub fn default_store(&self) -> Result<Repository> {
        self.store(&self.default)
    }

    /// The default store's name.
    pub fn default_store_name(&self) -> &str {
        &self.default
    }

    /// The names of every store, sorted, including stores not yet used.
    pub fn store_names(&self) -> Vec<String> {
        self.stores
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
            .cloned()
            .collect()
    }

    pub(crate) fn check_default_store(&self) -> Result<()> {
        let defined = self
            .stores
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&self.default);
        if defined {
            return Ok(());
        }

        let message = match self.default.as_str() {
            "array" => "default cache store `array` isn't defined; use `memory` for the in-memory store".to_owned(),
            name => format!("default cache store `{name}` isn't defined"),
        };

        Err(crate::error::fail(message))
    }

    /// Adds a store under `name`, or replaces the store with that name. Repositories already
    /// handed out keep the store they had.
    ///
    /// ```
    /// use laravel::{Application, cache::{MemoryStore, CacheManager}};
    ///
    /// Application::configure().booted(|app| async move {
    ///     app.resolve::<CacheManager>().await?.add_store("sessions", MemoryStore::default());
    ///     Ok(())
    /// });
    /// ```
    pub fn add_store(&self, name: impl Into<String>, store: impl Store) {
        let name = name.into();
        let slot = Slot::created(Arc::new(store));
        let replaced = self
            .stores
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name, slot);

        // Drop the replaced store outside the lock...
        drop(replaced);
    }

    fn create(&self, name: &str, config: &StoreConfig) -> Result<Arc<dyn ErasedStore>> {
        if let Some(factory) = self.drivers.0.get(&config.driver().to_ascii_lowercase()) {
            return Ok(Arc::new(lazy::LazyStore::new(
                format!("cache store `{name}`"),
                StoreDefinition::new(name, config.clone()),
                Arc::clone(factory),
                self.services.clone(),
            )));
        }

        match config {
            StoreConfig::Memory => Ok(Arc::new(MemoryStore::default())),
            StoreConfig::Discard => Ok(Arc::new(DiscardStore)),
            #[cfg(feature = "database")]
            StoreConfig::Database(store) => self.create_database_store(store),
            #[cfg(not(feature = "database"))]
            StoreConfig::Database(_) => Ok(self.unavailable(
                name,
                config,
                "the database cache store needs a database driver feature: `database-sqlite`, \
                 `database-postgres` or `database-mysql`",
            )),
            #[cfg(feature = "redis")]
            StoreConfig::Redis(store) => self.create_redis_store(store),
            #[cfg(not(feature = "redis"))]
            StoreConfig::Redis(_) => {
                Ok(self.unavailable(name, config, "the redis cache store needs the `redis` feature"))
            }
            StoreConfig::Failover(failover) => {
                let stores = failover
                    .stores
                    .iter()
                    .map(|store| Ok((store.clone(), self.resolve(store)?.1)))
                    .collect::<Result<_>>()?;

                Ok(Arc::new(failover::FailoverStore::new(name, stores)))
            }
            StoreConfig::Custom(store) => Err(crate::error::fail(format!(
                "cache store `{name}` uses driver `{}`, which isn't registered",
                store.driver
            ))),
            _ => unreachable!("every cache store the configuration defines is handled above"),
        }
    }

    #[cfg(feature = "database")]
    fn create_database_store(&self, config: &crate::config::cache::DatabaseStore) -> Result<Arc<dyn ErasedStore>> {
        let Some(database) = self.services.built::<crate::db::DatabaseManager>() else {
            return Err(crate::error::fail(
                "the database cache store needs the database manager",
            ));
        };

        Ok(database::DatabaseStore::new(database, config)?)
    }

    #[cfg(feature = "redis")]
    fn create_redis_store(&self, config: &crate::config::cache::RedisStore) -> Result<Arc<dyn ErasedStore>> {
        let Some(redis) = self.services.built::<crate::redis::RedisManager>() else {
            return Err(crate::error::fail("the redis cache store needs the Redis manager"));
        };

        Ok(Arc::new(redis::RedisStore::new(redis, config)))
    }

    #[cfg(not(all(feature = "database", feature = "redis")))]
    fn unavailable(&self, name: &str, config: &StoreConfig, message: &'static str) -> Arc<dyn ErasedStore> {
        Arc::new(lazy::LazyStore::new(
            format!("cache store `{name}`"),
            StoreDefinition::new(name, config.clone()),
            Arc::new(move |_, _| Box::pin(std::future::ready(Err(crate::error::fail(message))))),
            self.services.clone(),
        ))
    }
}

impl fmt::Debug for CacheManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CacheManager")
            .field("default", &self.default)
            .field("prefix", &self.prefix)
            .field("stores", &self.store_names())
            .finish()
    }
}

/// Resolve the application's cache manager from its context.
///
/// # Panics
///
/// Panics outside an application context.
#[must_use]
#[track_caller]
pub fn manager() -> Inject<CacheManager> {
    crate::container::built("laravel::cache::manager()")
}

/// A store by name, from the application context. See [`CacheManager::store`].
///
/// # Errors
///
/// Fails when no store has the name, or its configuration is invalid.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn store(name: &str) -> Result<Repository> {
    manager().store(name)
}

/// The default store, remembering the values it reads for the rest of the request.
/// See [`Repository::memo`].
///
/// # Errors
///
/// Fails when the default store isn't defined, or its configuration is invalid.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn memo() -> Result<Repository> {
    Ok(manager().default_store()?.memo())
}

/// The value of a key in the default store. See [`Repository::get`].
///
/// # Errors
///
/// Fails when the store can't be read, or when the value can't be read as a `T`.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn get<T: DeserializeOwned>(key: &str) -> Result<Option<T>> {
    default_store()?.get(key).await
}

/// Whether a key has a value in the default store. See [`Repository::has`].
///
/// # Errors
///
/// Fails when the store can't be read.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn has(key: &str) -> Result<bool> {
    default_store()?.has(key).await
}

/// The values of several keys in the default store. See [`Repository::many`].
///
/// # Errors
///
/// Fails when the store can't be read, or when a value can't be read as a `T`.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn many<T: DeserializeOwned>(keys: impl IntoIterator<Item = impl AsRef<str>>) -> Result<Vec<Option<T>>> {
    default_store()?.many(keys).await
}

/// The value of a key in the default store, removing it. See [`Repository::pull`].
///
/// # Errors
///
/// Fails when the store can't be read or written, or when the value can't be read as a `T`.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn pull<T: DeserializeOwned>(key: &str) -> Result<Option<T>> {
    default_store()?.pull(key).await
}

/// Store a value in the default store for `ttl`. See [`Repository::put`].
///
/// # Errors
///
/// Fails when the value can't be serialized, or the store can't be written.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn put(key: &str, value: impl Serialize, ttl: impl Into<ZonedDateTimeArithmetic>) -> Result<()> {
    default_store()?.put(key, value, ttl).await
}

/// Store several values in the default store for `ttl`. See [`Repository::put_many`].
///
/// # Errors
///
/// Fails when a value can't be serialized, or the store can't be written.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn put_many<K: AsRef<str>, V: Serialize>(
    values: impl IntoIterator<Item = (K, V)>,
    ttl: impl Into<ZonedDateTimeArithmetic>,
) -> Result<()> {
    default_store()?.put_many(values, ttl).await
}

/// Store a value in the default store when the key has none. See [`Repository::add`].
///
/// # Errors
///
/// Fails when the value can't be serialized, or the store can't be written.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn add(key: &str, value: impl Serialize, ttl: impl Into<ZonedDateTimeArithmetic>) -> Result<bool> {
    default_store()?.add(key, value, ttl).await
}

/// Add to an integer in the default store. See [`Repository::increment`].
///
/// # Errors
///
/// Fails when the store can't be written, when the value isn't an integer, or on overflow.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn increment(key: &str, by: i64) -> Result<Option<i64>> {
    default_store()?.increment(key, by).await
}

/// Add to an integer in the default store, or add it for `ttl` when it's missing. See
/// [`Repository::increment_or_add`].
///
/// # Errors
///
/// Fails when the store can't be written, when the value isn't an integer, or on overflow.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn increment_or_add(key: &str, by: i64, ttl: impl Into<ZonedDateTimeArithmetic>) -> Result<i64> {
    default_store()?.increment_or_add(key, by, ttl).await
}

/// Subtract from an integer in the default store. See [`Repository::decrement`].
///
/// # Errors
///
/// Fails when the store can't be written, when the value isn't an integer, or on overflow.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn decrement(key: &str, by: i64) -> Result<Option<i64>> {
    default_store()?.decrement(key, by).await
}

/// Remove a key from the default store. See [`Repository::forget`].
///
/// # Errors
///
/// Fails when the store can't be written.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn forget(key: &str) -> Result<bool> {
    default_store()?.forget(key).await
}

/// Give a value in the default store a new lifetime. See [`Repository::touch`].
///
/// # Errors
///
/// Fails when the store can't be read or written.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn touch(key: &str, ttl: impl Into<ZonedDateTimeArithmetic>) -> Result<bool> {
    default_store()?.touch(key, ttl).await
}

/// The cached value of a key in the default store, or the callback's. See [`Repository::remember`].
///
/// # Errors
///
/// Fails when the store can't be read or written, or with the callback's error.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn remember<T, F, Fut>(key: &str, ttl: impl Into<ZonedDateTimeArithmetic>, callback: F) -> Result<T>
where
    T: Serialize + DeserializeOwned,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    default_store()?.remember(key, ttl, callback).await
}

/// The cached value of a key in the default store, served while it's stale and refreshed in
/// the background. See [`Repository::flexible`].
///
/// # Errors
///
/// Fails when the store can't be read or written, or with the callback's error when it runs
/// before returning.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn flexible<T, F, Fut>(
    key: &str,
    fresh: impl Into<ZonedDateTimeArithmetic>,
    stale: impl Into<ZonedDateTimeArithmetic>,
    callback: F,
) -> Result<T>
where
    T: Serialize + DeserializeOwned + Send + 'static,
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<T>> + Send + 'static,
{
    default_store()?.flexible(key, fresh, stale, callback).await
}

/// A lock in the default store, held for `ttl` once it's taken. See [`Lock`].
///
/// # Errors
///
/// Fails when the default store isn't defined, or its configuration is invalid.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn lock(name: &str, ttl: impl Into<ZonedDateTimeArithmetic>) -> Result<Lock> {
    Ok(manager().default_store()?.lock(name, ttl))
}

/// A lock in the default store held by `owner`. See [`Repository::restore_lock`].
///
/// # Errors
///
/// Fails when the default store isn't defined, or its configuration is invalid.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn restore_lock(name: &str, owner: &str) -> Result<Lock> {
    Ok(manager().default_store()?.restore_lock(name, owner))
}

/// Remove every value in the default store. See [`Repository::flush`].
///
/// # Errors
///
/// Fails when the store can't be written.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn flush() -> Result<()> {
    default_store()?.flush().await
}

fn default_store() -> Result<Repository> {
    manager().default_store()
}

pub(crate) struct CacheServiceProvider;

impl ServiceProvider for CacheServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.commands().add::<Clear>().add::<Prune>();
    }
}

/// Clear the application cache.
#[derive(clap::Parser)]
#[command(name = "cache:clear")]
struct Clear {
    /// The cache store to clear.
    store: Option<String>,
}

#[crate::console::command]
impl Clear {
    async fn handle(self, cache: Inject<CacheManager>, console: &mut Console) -> Result<()> {
        let store = cache.store(self.store.as_deref().unwrap_or(cache.default_store_name()))?;
        store.flush().await?;

        if matches!(
            crate::config().cache.stores.get(store.name()),
            Some(crate::config::cache::StoreConfig::Memory)
        ) {
            console.warn(format!(
                "The `{}` cache store only reaches this process, so other processes keep their entries.",
                store.name()
            ));
        }
        console.success(format!("Cache store `{}` cleared.", store.name()));
        Ok(())
    }
}

/// Prune expired cache entries.
#[derive(clap::Parser)]
#[command(name = "cache:prune")]
struct Prune {
    /// The cache store to prune.
    store: Option<String>,
}

#[crate::console::command]
impl Prune {
    async fn handle(self, cache: Inject<CacheManager>, console: &mut Console) -> Result<()> {
        let store = cache.store(self.store.as_deref().unwrap_or(cache.default_store_name()))?;
        store.prune().await?;

        console.success(format!("Expired entries pruned from cache store `{}`.", store.name()));
        Ok(())
    }
}
