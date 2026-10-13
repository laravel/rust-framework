//! The cache: named stores of typed values, each kept by a driver.
//!
//! The helpers use the default store, from `CACHE_STORE`; [`store`] picks another by name:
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
//! Stores are created on first use, and connect to their backend only when a value is read or
//! written, so an unreachable database never stops the application from booting.

#[cfg(any(
    feature = "database-sqlite",
    feature = "database-postgres",
    feature = "database-mysql"
))]
mod database;
mod drivers;
pub mod events;
mod failover;
mod lock;
mod memo;
mod memory;
mod repository;
mod store;

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use jiff::ZonedArithmetic;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::config::cache::{Cache as CacheConfig, DatabaseStore as DatabaseStoreConfig, StoreConfig};
use crate::console::{Console, clap};
use crate::container::{Inject, Registrar};
use crate::foundation::ServiceProvider;
use crate::{Error, Result};

use self::store::ErasedStore;

pub use self::drivers::{Drivers, StoreDefinition};
pub use self::lock::{Block, Lock, LockTimeout};
pub(crate) use self::memo::Memos;
pub use self::memory::MemoryStore;
pub use self::repository::Repository;
pub(crate) use self::repository::exact_duration;
pub use self::store::{NullStore, Store};

/// The application's cache stores, by name. Looking a store up never opens its backend.
///
/// Resolve it with [`manager`] or inject it with `Inject<CacheManager>`.
pub struct CacheManager {
    default: String,
    prefix: Arc<str>,
    stores: Mutex<BTreeMap<String, Slot>>,
    #[cfg(any(
        feature = "database-sqlite",
        feature = "database-postgres",
        feature = "database-mysql"
    ))]
    database: Option<Arc<crate::db::DatabaseManager>>,
}

/// A store as configured, until its first use creates it.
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
    fn new(config: &CacheConfig) -> Self {
        let stores = config
            .stores
            .iter()
            .map(|(name, store)| (name.clone(), Slot::Defined(store.clone())))
            .collect();

        Self {
            default: config.default.clone(),
            prefix: config.prefix.as_str().into(),
            stores: Mutex::new(stores),
            #[cfg(any(
                feature = "database-sqlite",
                feature = "database-postgres",
                feature = "database-mysql"
            ))]
            database: None,
        }
    }

    /// A store by name. The first lookup creates it; later lookups share it.
    ///
    /// ```no_run
    /// # async fn example(cache: laravel::container::Inject<laravel::cache::CacheManager>) -> laravel::Result<()> {
    /// let visits: Option<i64> = cache.store("database")?.get("visits").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when no store has the name, or its configuration is invalid.
    pub fn store(&self, name: &str) -> Result<Repository> {
        let (id, store) = self.resolve(name, &mut Vec::new())?;

        Ok(Repository::new(name, Arc::clone(&self.prefix), store, id))
    }

    /// A store by name, created on first use. `creating` holds the stores being created, so a
    /// failover store that leads back to itself fails rather than recursing.
    fn resolve(&self, name: &str, creating: &mut Vec<String>) -> Result<(u64, Arc<dyn ErasedStore>)> {
        let config = match self.stores.lock().unwrap_or_else(PoisonError::into_inner).get(name) {
            None => return Err(Error::msg(500, format!("Cache store `{name}` is not defined"))),
            Some(Slot::Created { id, store }) => return Ok((*id, Arc::clone(store))),
            Some(Slot::Defined(config)) => config.clone(),
        };
        if creating.iter().any(|creating| creating == name) {
            return Err(Error::msg(
                500,
                format!("The cache store `{name}` fails over to itself"),
            ));
        }

        // Create outside the lock, since a failover store resolves the stores it uses...
        creating.push(name.to_owned());
        let created = self.create(name, &config, creating);
        creating.pop();
        let created = created?;

        // Keep the first store created, should two callers create it at once...
        let mut stores = self.stores.lock().unwrap_or_else(PoisonError::into_inner);
        let slot = stores.entry(name.to_owned()).or_insert_with(|| Slot::Defined(config));
        if let Slot::Defined(_) = slot {
            *slot = Slot::created(created);
        }
        let Slot::Created { id, store } = slot else {
            unreachable!("the store was just created");
        };

        Ok((*id, Arc::clone(store)))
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

    /// Check that the default store is defined, by configuration or by a boot hook's
    /// [`add_store`](Self::add_store).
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
            "array" => "The default cache store `array` isn't defined: the in-memory store is `memory`".to_owned(),
            name => format!("The default cache store `{name}` isn't defined"),
        };

        Err(Error::msg(500, message))
    }

    /// Add or replace a store of your own, such as one a package provides. Repositories
    /// already handed out keep the store they had.
    ///
    /// ```
    /// use laravel::{Application, cache::{MemoryStore, CacheManager}};
    ///
    /// Application::configure().booted(|app| {
    ///     app.resolve::<CacheManager>().add_store("sessions", MemoryStore::default());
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

        // The replaced store is dropped outside the lock...
        drop(replaced);
    }

    /// Keep a store a driver's factory created at boot.
    fn created(&mut self, name: String, store: Arc<dyn ErasedStore>) {
        self.stores
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name, Slot::created(store));
    }

    fn create(&self, name: &str, config: &StoreConfig, creating: &mut Vec<String>) -> Result<Arc<dyn ErasedStore>> {
        match config {
            StoreConfig::Memory => Ok(Arc::new(MemoryStore::default())),
            StoreConfig::Null => Ok(Arc::new(NullStore)),
            StoreConfig::Database(store) => self.create_database_store(store),
            StoreConfig::Failover(failover) => {
                let stores = failover
                    .stores
                    .iter()
                    .map(|store| Ok((store.clone(), self.resolve(store, creating)?.1)))
                    .collect::<Result<_>>()?;

                Ok(Arc::new(failover::FailoverStore::new(name, stores)))
            }
            StoreConfig::Custom(store) => Err(Error::msg(
                500,
                format!(
                    "The cache store `{name}` uses the driver `{}`, which isn't registered",
                    store.driver
                ),
            )),
        }
    }

    #[cfg(any(
        feature = "database-sqlite",
        feature = "database-postgres",
        feature = "database-mysql"
    ))]
    fn create_database_store(&self, config: &DatabaseStoreConfig) -> Result<Arc<dyn ErasedStore>> {
        let Some(database) = &self.database else {
            return Err(Error::msg(500, "The database cache store needs the database manager"));
        };

        Ok(database::DatabaseStore::new(Arc::clone(database), config)?)
    }

    #[cfg(not(any(
        feature = "database-sqlite",
        feature = "database-postgres",
        feature = "database-mysql"
    )))]
    fn create_database_store(&self, _config: &DatabaseStoreConfig) -> Result<Arc<dyn ErasedStore>> {
        Err(Error::msg(
            500,
            "The database cache store needs a database driver feature: `database-sqlite`, `database-postgres` or `database-mysql`",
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
/// Panics outside an application context, or while the application boots.
#[track_caller]
pub fn manager() -> Inject<CacheManager> {
    crate::resolve()
}

/// A store by name, from the application context. See [`CacheManager::store`].
///
/// # Errors
///
/// Fails when no store has the name, or its configuration is invalid.
///
/// # Panics
///
/// Panics outside an application context, or while the application boots.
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
/// Panics outside an application context, or while the application boots.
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
/// Panics outside an application context, or while the application boots.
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
/// Panics outside an application context, or while the application boots.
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
/// Panics outside an application context, or while the application boots.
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
/// Panics outside an application context, or while the application boots.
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
/// Panics outside an application context, or while the application boots.
pub async fn put(key: &str, value: impl Serialize, ttl: impl Into<ZonedArithmetic>) -> Result<()> {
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
/// Panics outside an application context, or while the application boots.
pub async fn put_many<K: AsRef<str>, V: Serialize>(
    values: impl IntoIterator<Item = (K, V)>,
    ttl: impl Into<ZonedArithmetic>,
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
/// Panics outside an application context, or while the application boots.
pub async fn add(key: &str, value: impl Serialize, ttl: impl Into<ZonedArithmetic>) -> Result<bool> {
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
/// Panics outside an application context, or while the application boots.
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
/// Panics outside an application context, or while the application boots.
pub async fn increment_or_add(key: &str, by: i64, ttl: impl Into<ZonedArithmetic>) -> Result<i64> {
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
/// Panics outside an application context, or while the application boots.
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
/// Panics outside an application context, or while the application boots.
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
/// Panics outside an application context, or while the application boots.
pub async fn touch(key: &str, ttl: impl Into<ZonedArithmetic>) -> Result<bool> {
    default_store()?.touch(key, ttl).await
}

/// The cached value of a key in the default store, or the callback's. See [`Repository::remember`].
///
/// # Errors
///
/// Fails when the store can't be read or written, when the cached value can't be read
/// as a `T`, or with the callback's error.
///
/// # Panics
///
/// Panics outside an application context, or while the application boots.
pub async fn remember<T, F, Fut>(key: &str, ttl: impl Into<ZonedArithmetic>, callback: F) -> Result<T>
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
/// Fails when the store can't be read or written, when the cached value can't be read
/// as a `T`, or with the callback's error when it runs before returning.
///
/// # Panics
///
/// Panics outside an application context, or while the application boots.
pub async fn flexible<T, F, Fut>(
    key: &str,
    fresh: impl Into<ZonedArithmetic>,
    stale: impl Into<ZonedArithmetic>,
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
/// Panics outside an application context, or while the application boots.
#[track_caller]
pub fn lock(name: &str, ttl: impl Into<ZonedArithmetic>) -> Result<Lock> {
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
/// Panics outside an application context, or while the application boots.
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
/// Panics outside an application context, or while the application boots.
pub async fn flush() -> Result<()> {
    default_store()?.flush().await
}

fn default_store() -> Result<Repository> {
    manager().default_store()
}

pub(crate) struct CacheServiceProvider;

impl ServiceProvider for CacheServiceProvider {
    fn register(&self, app: &mut Registrar) {
        // The manager is registered with the drivers once every registration has run...
        app.commands().add::<Clear>().add::<Forget>().add::<Prune>();
    }
}

/// Flush the application cache.
#[derive(clap::Parser)]
#[command(name = "cache:clear")]
struct Clear {
    /// The store to flush (defaults to the default store).
    store: Option<String>,
}

#[crate::console::command]
impl Clear {
    async fn handle(self, cache: Inject<CacheManager>, console: &mut Console) -> Result<()> {
        let store = cache.store(self.store.as_deref().unwrap_or(cache.default_store_name()))?;
        store.flush().await?;

        console.info(format!("The `{}` cache store was cleared.", store.name()))?;
        Ok(())
    }
}

/// Remove an item from the application cache.
#[derive(clap::Parser)]
#[command(name = "cache:forget")]
struct Forget {
    /// The key to remove.
    key: String,
    /// The store to remove the key from (defaults to the default store).
    store: Option<String>,
}

#[crate::console::command]
impl Forget {
    async fn handle(self, cache: Inject<CacheManager>, console: &mut Console) -> Result<()> {
        let store = cache.store(self.store.as_deref().unwrap_or(cache.default_store_name()))?;
        store.forget(&self.key).await?;

        console.info(format!(
            "The `{}` key was removed from the `{}` cache store.",
            self.key,
            store.name()
        ))?;
        Ok(())
    }
}

/// Delete expired values and locks from the application cache.
#[derive(clap::Parser)]
#[command(name = "cache:prune")]
struct Prune {
    /// The store to prune (defaults to the default store).
    store: Option<String>,
}

#[crate::console::command]
impl Prune {
    async fn handle(self, cache: Inject<CacheManager>, console: &mut Console) -> Result<()> {
        let store = cache.store(self.store.as_deref().unwrap_or(cache.default_store_name()))?;
        store.prune().await?;

        console.info(format!(
            "Expired entries were pruned from the `{}` cache store.",
            store.name()
        ))?;
        Ok(())
    }
}
