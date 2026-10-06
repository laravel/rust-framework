//! The cache: PHP Laravel's `Cache`.
//!
//! Values are anything [`Serialize`] and [`Deserialize`](serde::Deserialize),
//! kept as JSON in the store `CACHE_STORE` names:
//!
//! ```no_run
//! use std::time::Duration;
//!
//! use laravel::cache;
//!
//! # struct User;
//! # async fn count_users() -> laravel::Result<u64> { Ok(0) }
//! # async fn example() -> laravel::Result<()> {
//! cache::put("greeting", "Hello", Duration::from_secs(60)).await?;
//! let greeting: Option<String> = cache::get("greeting").await?;
//!
//! let users = cache::remember("users.count", Duration::from_secs(600), || async { count_users().await }).await?;
//! # Ok(())
//! # }
//! ```
//!
//! The helpers use the default store; [`store`] picks another, as a [`Cache`]
//! with the same methods.
//!
//! See [Cache](https://github.com/laravel/omega-framework/blob/main/docs/cache.md).

mod array;
pub(crate) mod commands;
mod file;
mod flight;
mod lock;
#[cfg(feature = "redis")]
mod redis;
mod store;
mod ttl;

use std::panic::Location;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;

pub use self::array::ArrayStore;
pub use self::file::FileStore;
use self::flight::Flights;
pub use self::lock::{Lock, LockGuard, LockTimeout};
use self::store::ErasedStore;
pub use self::store::{Hits, NotAnInteger, NullStore, Overflow, Store};
pub use self::ttl::Ttl;
use crate::config::Config;
use crate::config::cache::Driver;
use crate::context::Context;
use crate::error::Result;

/// The prefix of [`Cache::flexible`]'s keys, as PHP Laravel names them.
const FLEXIBLE_PREFIX: &str = "illuminate:cache:flexible";

/// A cache store, with the methods of PHP Laravel's cache repository. Clones
/// share the store.
///
/// The [`laravel::cache`](self) helpers use the default store's; [`store`]
/// returns another's, and [`Cache::new`] wraps a store of your own.
#[derive(Clone)]
pub struct Cache {
    store: Arc<dyn ErasedStore>,
    flights: Arc<Flights>,
}

impl std::fmt::Debug for Cache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cache").finish_non_exhaustive()
    }
}

impl Cache {
    /// A cache over a store.
    pub fn new(store: impl Store) -> Self {
        Self {
            store: Arc::new(store),
            flights: Arc::default(),
        }
    }

    /// The value at a key, or `None` when it's missing or expired.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read, or the value isn't a `T`.
    pub async fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        self.store.get(key).await?.map(|value| decode(key, &value)).transpose()
    }

    /// The values at several keys, in order, with `None` for each that's
    /// missing or expired.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read, or a value isn't a `T`.
    pub async fn many<T: DeserializeOwned>(&self, keys: &[&str]) -> Result<Vec<Option<T>>> {
        let values = self.store.many(keys).await?;

        keys.iter()
            .zip(values)
            .map(|(key, value)| value.map(|value| decode(key, &value)).transpose())
            .collect()
    }

    /// Whether there's a value at a key.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read.
    pub async fn has(&self, key: &str) -> Result<bool> {
        Ok(self.store.get(key).await?.is_some())
    }

    /// Whether there's no value at a key.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read.
    pub async fn missing(&self, key: &str) -> Result<bool> {
        Ok(!self.has(key).await?)
    }

    /// Keep a value for a time. A TTL with no time left forgets the key.
    /// Returns whether the value was kept.
    ///
    /// # Errors
    ///
    /// Fails when the value can't be serialized, a span can't be added to
    /// the current time, or the store can't be written.
    pub async fn put<T: Serialize + ?Sized>(&self, key: &str, value: &T, ttl: impl Into<Ttl>) -> Result<bool> {
        let Some(ttl) = ttl.into().remaining()? else {
            self.store.forget(key).await?;
            return Ok(false);
        };
        let value = serde_json::to_vec(value)?;

        self.store.put(key, value, ttl).await
    }

    /// Keep several values for a time.
    ///
    /// # Errors
    ///
    /// Fails when a value can't be serialized, a span can't be added to
    /// the current time, or the store can't be written.
    pub async fn put_many<K, V, I>(&self, values: I, ttl: impl Into<Ttl>) -> Result<bool>
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Serialize,
    {
        let values = values
            .into_iter()
            .map(|(key, value)| Ok((key.into(), serde_json::to_vec(&value)?)))
            .collect::<Result<Vec<_>>>()?;
        let Some(ttl) = ttl.into().remaining()? else {
            for (key, _) in values {
                self.store.forget(&key).await?;
            }
            return Ok(false);
        };

        self.store.put_many(values, ttl).await
    }

    /// Keep a value only when the key is missing, atomically, so processes
    /// racing to add it agree on one. Returns whether it was kept.
    ///
    /// # Errors
    ///
    /// Fails when the value can't be serialized, a span can't be added to
    /// the current time, or the store can't be written.
    pub async fn add<T: Serialize + ?Sized>(&self, key: &str, value: &T, ttl: impl Into<Ttl>) -> Result<bool> {
        let Some(ttl) = ttl.into().remaining()? else {
            return Ok(false);
        };
        let value = serde_json::to_vec(value)?;

        self.store.add(key, value, Some(ttl)).await
    }

    /// Keep a value until it's forgotten.
    ///
    /// # Errors
    ///
    /// Fails when the value can't be serialized, or the store can't be written.
    pub async fn forever<T: Serialize + ?Sized>(&self, key: &str, value: &T) -> Result<bool> {
        let value = serde_json::to_vec(value)?;

        self.store.forever(key, value).await
    }

    /// The value at a key or, when it's missing, the value `compute`
    /// returns, kept for a time.
    ///
    /// Calls that miss the same key at the same time, such as a burst of
    /// requests just after it expires, share one computation: the first
    /// computes the value, and the rest wait and read it. Each computes its
    /// own only when the first fails or the store keeps nothing. That's
    /// within one process; for values that processes or servers mustn't
    /// compute together, use [`flexible`](Cache::flexible) or a [lock](Cache::lock).
    ///
    /// A cached value that isn't a `T`, such as one cached before the type
    /// changed, is computed again and replaced, with a warning, rather than
    /// failing every call until it expires. [`get`](Cache::get) still fails.
    ///
    /// # Errors
    ///
    /// Fails with `compute`'s error, or when the store fails.
    pub async fn remember<T, F, Fut>(&self, key: &str, ttl: impl Into<Ttl>, compute: F) -> Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        if let Some(value) = self.remembered(key).await? {
            return Ok(value);
        }
        let leader = self.flights.join(key).await;
        if leader.is_none()
            && let Some(value) = self.remembered(key).await?
        {
            return Ok(value);
        }

        let value = compute().await?;
        self.put(key, &value, ttl).await?;
        drop(leader);
        Ok(value)
    }

    /// The value at a key or, when it's missing, the value `compute`
    /// returns, kept until it's forgotten. Calls that miss at the same time
    /// share one computation, as with [`remember`](Cache::remember).
    ///
    /// # Errors
    ///
    /// Fails with `compute`'s error, or when the store fails.
    pub async fn remember_forever<T, F, Fut>(&self, key: &str, compute: F) -> Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        if let Some(value) = self.remembered(key).await? {
            return Ok(value);
        }
        let leader = self.flights.join(key).await;
        if leader.is_none()
            && let Some(value) = self.remembered(key).await?
        {
            return Ok(value);
        }

        let value = compute().await?;
        self.forever(key, &value).await?;
        drop(leader);
        Ok(value)
    }

    /// The value at a key, removing it.
    ///
    /// The value is removed before it's decoded, so one that isn't a `T`
    /// is still gone. [`get`](Cache::get) fails and leaves it. On Redis the
    /// removal is one `GETDEL`: a failed decode doesn't put the value back.
    ///
    /// # Errors
    ///
    /// Fails when the store fails, or the value isn't a `T`.
    pub async fn pull<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let Some(value) = self.store.pull(key).await? else {
            return Ok(None);
        };

        decode(key, &value).map(Some)
    }

    /// Remove the value at a key. Returns whether there was one.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    pub async fn forget(&self, key: &str) -> Result<bool> {
        self.store.forget(key).await
    }

    /// Add to the integer at a key, atomically, and return the result. A
    /// missing key starts from zero, and is kept until it's forgotten.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written, or the value isn't an integer.
    pub async fn increment(&self, key: &str, by: i64) -> Result<i64> {
        self.store.increment(key, by).await
    }

    /// Subtract from the integer at a key, atomically, and return the result.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written, or the value isn't an integer.
    pub async fn decrement(&self, key: &str, by: i64) -> Result<i64> {
        self.store.decrement(key, by).await
    }

    /// Give the value at a key a new time to live. Returns whether there
    /// was one.
    ///
    /// # Errors
    ///
    /// Fails when a span can't be added to the current time, or the store
    /// can't be written.
    pub async fn touch(&self, key: &str, ttl: impl Into<Ttl>) -> Result<bool> {
        let Some(ttl) = ttl.into().remaining()? else {
            return self.store.forget(key).await;
        };

        self.store.touch(key, ttl).await
    }

    /// Count one more hit at a key, in a window: see [`Store::hit`].
    pub(crate) async fn hit(&self, key: &str, window: Duration) -> Result<Hits> {
        self.store.hit(key, window).await
    }

    /// The hits counted at a key: see [`Store::hits`].
    pub(crate) async fn hits(&self, key: &str) -> Result<Option<Hits>> {
        self.store.hits(key).await
    }

    /// Remove every value in the store, including those of anything else
    /// sharing it.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    pub async fn flush(&self) -> Result<bool> {
        self.store.flush().await
    }

    /// A lock, released after `ttl` unless it's released before, or with
    /// `None`, only when it's released. See [`Lock`].
    ///
    /// # Panics
    ///
    /// Panics when the operating system can't provide random bytes for the
    /// lock's owner.
    pub fn lock(&self, name: &str, ttl: impl Into<Option<Duration>>) -> Lock {
        Lock::new(self.clone(), name, ttl.into(), None)
    }

    /// A lock acquired elsewhere, by its owner, to release it.
    pub fn restore_lock(&self, name: &str, owner: &str) -> Lock {
        Lock::new(self.clone(), name, None, Some(owner))
    }

    /// The value at a key, recomputed in the background once it's stale:
    /// PHP Laravel's `Cache::flexible`.
    ///
    /// For `fresh`, the value is returned as it is. After that, until
    /// `stale`, the stale value is returned and `compute` refreshes it in a
    /// background task, which one process at a time runs. After `stale`,
    /// or when there's no value, `compute` runs before it's returned, as with
    /// [`remember`](Cache::remember).
    ///
    /// ```no_run
    /// use std::time::Duration;
    ///
    /// # async fn count_users() -> laravel::Result<u64> { Ok(0) }
    /// # async fn example() -> laravel::Result<()> {
    /// let users = laravel::cache::flexible(
    ///     "users.count",
    ///     (Duration::from_secs(5), Duration::from_secs(10)),
    ///     || async { count_users().await },
    /// )
    /// .await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// The refresh runs in the current [context](Context), so it can use the
    /// application's helpers. Its errors are [reported](crate::report).
    ///
    /// # Errors
    ///
    /// Fails with `compute`'s error when it runs before the value is
    /// returned, or when the store fails.
    pub async fn flexible<T, F, Fut>(&self, key: &str, (fresh, stale): (Duration, Duration), compute: F) -> Result<T>
    where
        T: Serialize + DeserializeOwned + Send + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<T>> + Send,
    {
        let created_key = format!("{FLEXIBLE_PREFIX}:created:{key}");
        let mut values = self.store.many(&[key, &created_key]).await?.into_iter();
        let (value, created) = (values.next().flatten(), values.next().flatten());

        let value = value.and_then(|value| decode_or_miss(key, &value));
        let (Some(value), Some(created)) = (value, created.as_deref().and_then(parse_integer::<u64>)) else {
            let leader = self.flights.join(key).await;
            if leader.is_none()
                && let Some(value) = self.remembered(key).await?
            {
                return Ok(value);
            }

            let value = compute().await?;
            self.put_flexible(key, &created_key, serde_json::to_vec(&value)?, stale)
                .await?;
            drop(leader);
            return Ok(value);
        };

        if created.saturating_add(fresh.as_secs()) > unix_now() {
            return Ok(value);
        }

        let cache = self.clone();
        let key = key.to_owned();
        let refresh = async move {
            // The lock expires with the value, so a refresh that panics or
            // dies with its process doesn't stop the next one forever.
            let lock = cache.lock(&format!("{FLEXIBLE_PREFIX}:lock:{key}"), stale);
            let refreshed = lock
                .run(|| async {
                    // Another process may have refreshed it while this one waited.
                    if cache.store.get(&created_key).await?.as_deref().and_then(parse_integer) != Some(created) {
                        return Ok(());
                    }
                    let value = serde_json::to_vec(&compute().await?)?;
                    cache.put_flexible(&key, &created_key, value, stale).await?;
                    Ok(())
                })
                .await;

            if let Err(error) = refreshed {
                crate::report(error);
            }
        };

        match Context::current() {
            Some(context) => tokio::spawn(context.scope(refresh)),
            None => tokio::spawn(refresh),
        };

        Ok(value)
    }

    /// The value at a key, for computing it when it's missing: a value
    /// that isn't a `T`, such as one cached before the type changed, is
    /// missing too, so it's computed again and replaced rather than failing
    /// every caller until it expires.
    async fn remembered<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        Ok(self.store.get(key).await?.and_then(|value| decode_or_miss(key, &value)))
    }

    async fn put_flexible(&self, key: &str, created_key: &str, value: Vec<u8>, stale: Duration) -> Result<()> {
        if stale.is_zero() {
            return Ok(());
        }
        let values = vec![
            (key.to_owned(), value),
            (created_key.to_owned(), unix_now().to_string().into_bytes()),
        ];

        self.store.put_many(values, stale).await?;
        Ok(())
    }
}

/// The application's time, in seconds since the Unix epoch.
fn unix_now() -> u64 {
    crate::clock::system_now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// A cached value as a `T`, or `None`, with a warning, when it isn't one.
fn decode_or_miss<T: DeserializeOwned>(key: &str, value: &[u8]) -> Option<T> {
    match decode(key, value) {
        Ok(value) => Some(value),
        Err(error) => {
            tracing::warn!(%error, "recomputing a cached value that can't be read");
            None
        }
    }
}

/// An integer kept as its ASCII digits, as counters and timestamps are.
pub(super) fn parse_integer<T: std::str::FromStr>(value: &[u8]) -> Option<T> {
    std::str::from_utf8(value).ok()?.parse().ok()
}

fn decode<T: DeserializeOwned>(key: &str, value: &[u8]) -> Result<T> {
    serde_json::from_slice(value).map_err(|error| {
        anyhow::Error::new(error)
            .context(format!(
                "The cached value at `{key}` isn't a `{}`",
                std::any::type_name::<T>()
            ))
            .into()
    })
}

/// The application's cache stores, each created when it's first used.
#[derive(Debug, Default)]
pub(crate) struct Stores {
    array: OnceLock<Cache>,
    file: OnceLock<Cache>,
    null: OnceLock<Cache>,
    #[cfg(feature = "redis")]
    redis: OnceLock<Cache>,
}

impl Stores {
    pub(crate) fn get(
        &self,
        driver: Driver,
        config: &Config,
        #[cfg(feature = "redis")] connections: &crate::redis::Connections,
    ) -> Cache {
        match driver {
            Driver::Array => self.array.get_or_init(|| Cache::new(ArrayStore::default())),
            Driver::File => self
                .file
                .get_or_init(|| Cache::new(FileStore::new(config.app.base_path.join(&config.cache.path)))),
            Driver::Null => self.null.get_or_init(|| Cache::new(NullStore)),
            #[cfg(feature = "redis")]
            Driver::Redis => self.redis.get_or_init(|| {
                Cache::new(redis::RedisStore::new(
                    &config.cache.prefix,
                    &config.cache.redis,
                    connections,
                ))
            }),
        }
        .clone()
    }
}

/// Where a helper was called, to find the default store's cache when its
/// future runs.
struct Caller {
    helper: &'static str,
    location: &'static Location<'static>,
}

impl Caller {
    #[track_caller]
    fn new(helper: &'static str) -> Self {
        Self {
            helper,
            location: Location::caller(),
        }
    }

    fn cache(&self) -> Cache {
        let context = Context::expect_from(self.helper, self.location);
        context.cache(context.config().cache.store)
    }
}

/// The default store's cache, for the helpers that aren't async.
#[track_caller]
pub(crate) fn store_default(helper: &str) -> Cache {
    let context = Context::expect(helper);
    context.cache(context.config().cache.store)
}

/// A store's cache, such as `cache::store(Driver::Array)`, whatever the
/// default store: PHP Laravel's `Cache::store`.
///
/// # Panics
///
/// Panics outside of the application: see [`Context`].
#[track_caller]
pub fn store(driver: Driver) -> Cache {
    Context::expect("laravel::cache::store()").cache(driver)
}

/// The value at a key, or `None` when it's missing or expired. See [`Cache::get`].
///
/// # Errors
///
/// Fails as [`Cache::get`] does.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`].
#[track_caller]
pub fn get<T: DeserializeOwned>(key: &str) -> impl Future<Output = Result<Option<T>>> {
    let caller = Caller::new("laravel::cache::get()");
    async move { caller.cache().get(key).await }
}

/// The values at several keys. See [`Cache::many`].
///
/// # Errors
///
/// Fails as [`Cache::many`] does.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`].
#[track_caller]
pub fn many<'a, T: DeserializeOwned>(keys: &'a [&'a str]) -> impl Future<Output = Result<Vec<Option<T>>>> + 'a {
    let caller = Caller::new("laravel::cache::many()");
    async move { caller.cache().many(keys).await }
}

/// Whether there's a value at a key. See [`Cache::has`].
///
/// # Errors
///
/// Fails as [`Cache::has`] does.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`].
#[track_caller]
pub fn has(key: &str) -> impl Future<Output = Result<bool>> {
    let caller = Caller::new("laravel::cache::has()");
    async move { caller.cache().has(key).await }
}

/// Whether there's no value at a key. See [`Cache::missing`].
///
/// # Errors
///
/// Fails as [`Cache::missing`] does.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`].
#[track_caller]
pub fn missing(key: &str) -> impl Future<Output = Result<bool>> {
    let caller = Caller::new("laravel::cache::missing()");
    async move { caller.cache().missing(key).await }
}

/// Keep a value for a time. See [`Cache::put`].
///
/// # Errors
///
/// Fails as [`Cache::put`] does.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`].
#[track_caller]
pub fn put<'a, T: Serialize + ?Sized>(
    key: &'a str,
    value: &'a T,
    ttl: impl Into<Ttl>,
) -> impl Future<Output = Result<bool>> + 'a {
    let caller = Caller::new("laravel::cache::put()");
    let ttl = ttl.into();
    async move { caller.cache().put(key, value, ttl).await }
}

/// Keep several values for a time. See [`Cache::put_many`].
///
/// # Errors
///
/// Fails as [`Cache::put_many`] does.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`].
#[track_caller]
pub fn put_many<K, V, I>(values: I, ttl: impl Into<Ttl>) -> impl Future<Output = Result<bool>>
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<String>,
    V: Serialize,
{
    let caller = Caller::new("laravel::cache::put_many()");
    let ttl = ttl.into();
    async move { caller.cache().put_many(values, ttl).await }
}

/// Keep a value only when the key is missing, atomically. See [`Cache::add`].
///
/// # Errors
///
/// Fails as [`Cache::add`] does.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`].
#[track_caller]
pub fn add<'a, T: Serialize + ?Sized>(
    key: &'a str,
    value: &'a T,
    ttl: impl Into<Ttl>,
) -> impl Future<Output = Result<bool>> + 'a {
    let caller = Caller::new("laravel::cache::add()");
    let ttl = ttl.into();
    async move { caller.cache().add(key, value, ttl).await }
}

/// Keep a value until it's forgotten. See [`Cache::forever`].
///
/// # Errors
///
/// Fails as [`Cache::forever`] does.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`].
#[track_caller]
pub fn forever<'a, T: Serialize + ?Sized>(key: &'a str, value: &'a T) -> impl Future<Output = Result<bool>> + 'a {
    let caller = Caller::new("laravel::cache::forever()");
    async move { caller.cache().forever(key, value).await }
}

/// The value at a key or, when it's missing, the value `compute` returns,
/// kept for a time. See [`Cache::remember`].
///
/// # Errors
///
/// Fails as [`Cache::remember`] does.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`].
#[track_caller]
pub fn remember<T, F, Fut>(key: &str, ttl: impl Into<Ttl>, compute: F) -> impl Future<Output = Result<T>>
where
    T: Serialize + DeserializeOwned,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let caller = Caller::new("laravel::cache::remember()");
    let ttl = ttl.into();
    async move { caller.cache().remember(key, ttl, compute).await }
}

/// The value at a key or, when it's missing, the value `compute` returns,
/// kept until it's forgotten. See [`Cache::remember_forever`].
///
/// # Errors
///
/// Fails as [`Cache::remember_forever`] does.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`].
#[track_caller]
pub fn remember_forever<T, F, Fut>(key: &str, compute: F) -> impl Future<Output = Result<T>>
where
    T: Serialize + DeserializeOwned,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let caller = Caller::new("laravel::cache::remember_forever()");
    async move { caller.cache().remember_forever(key, compute).await }
}

/// The value at a key, recomputed in the background once it's stale. See
/// [`Cache::flexible`].
///
/// # Errors
///
/// Fails as [`Cache::flexible`] does.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`].
#[track_caller]
pub fn flexible<T, F, Fut>(key: &str, ttl: (Duration, Duration), compute: F) -> impl Future<Output = Result<T>>
where
    T: Serialize + DeserializeOwned + Send + 'static,
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<T>> + Send,
{
    let caller = Caller::new("laravel::cache::flexible()");
    async move { caller.cache().flexible(key, ttl, compute).await }
}

/// The value at a key, forgetting it. See [`Cache::pull`].
///
/// # Errors
///
/// Fails as [`Cache::pull`] does.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`].
#[track_caller]
pub fn pull<T: DeserializeOwned>(key: &str) -> impl Future<Output = Result<Option<T>>> {
    let caller = Caller::new("laravel::cache::pull()");
    async move { caller.cache().pull(key).await }
}

/// Remove the value at a key. See [`Cache::forget`].
///
/// # Errors
///
/// Fails as [`Cache::forget`] does.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`].
#[track_caller]
pub fn forget(key: &str) -> impl Future<Output = Result<bool>> {
    let caller = Caller::new("laravel::cache::forget()");
    async move { caller.cache().forget(key).await }
}

/// Add to the integer at a key, atomically. See [`Cache::increment`].
///
/// # Errors
///
/// Fails as [`Cache::increment`] does.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`].
#[track_caller]
pub fn increment(key: &str, by: i64) -> impl Future<Output = Result<i64>> {
    let caller = Caller::new("laravel::cache::increment()");
    async move { caller.cache().increment(key, by).await }
}

/// Subtract from the integer at a key, atomically. See [`Cache::decrement`].
///
/// # Errors
///
/// Fails as [`Cache::decrement`] does.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`].
#[track_caller]
pub fn decrement(key: &str, by: i64) -> impl Future<Output = Result<i64>> {
    let caller = Caller::new("laravel::cache::decrement()");
    async move { caller.cache().decrement(key, by).await }
}

/// Give the value at a key a new time to live. See [`Cache::touch`].
///
/// # Errors
///
/// Fails as [`Cache::touch`] does.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`].
#[track_caller]
pub fn touch(key: &str, ttl: impl Into<Ttl>) -> impl Future<Output = Result<bool>> {
    let caller = Caller::new("laravel::cache::touch()");
    let ttl = ttl.into();
    async move { caller.cache().touch(key, ttl).await }
}

/// Remove every value in the default store. See [`Cache::flush`].
///
/// # Errors
///
/// Fails as [`Cache::flush`] does.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`].
#[track_caller]
pub fn flush() -> impl Future<Output = Result<bool>> {
    let caller = Caller::new("laravel::cache::flush()");
    async move { caller.cache().flush().await }
}

/// A lock in the default store, released after `ttl` unless it's released
/// before, or with `None`, only when it's released: PHP Laravel's
/// `Cache::lock`.
///
/// ```no_run
/// use std::time::Duration;
///
/// # async fn example() -> laravel::Result<()> {
/// if let Some(guard) = laravel::cache::lock("reports", Duration::from_secs(10)).acquire().await? {
///     // ...
///     guard.release().await?;
/// }
/// # Ok(())
/// # }
/// ```
///
/// # Panics
///
/// Panics outside of the application: see [`Context`].
#[track_caller]
pub fn lock(name: &str, ttl: impl Into<Option<Duration>>) -> Lock {
    store_default("laravel::cache::lock()").lock(name, ttl)
}

/// A lock in the default store acquired elsewhere, by its
/// [owner](Lock::owner), to release it. See [`Cache::restore_lock`].
///
/// # Panics
///
/// Panics outside of the application: see [`Context`].
#[track_caller]
pub fn restore_lock(name: &str, owner: &str) -> Lock {
    store_default("laravel::cache::restore_lock()").restore_lock(name, owner)
}
