//! A cache store's typed API: values in, values out, with the application's prefix.

use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;

use super::store::ErasedStore;
use crate::error::Result;

/// One named cache store, with typed values: what [`laravel::cache::store`](super::store) returns.
///
/// Values are encoded as JSON, so anything Serde can serialize can be cached, and reading
/// it back as another type is an error rather than a miss. Every key is prefixed with the
/// cache prefix. Repositories are cheap to clone and share their store.
///
/// ```no_run
/// # #[derive(serde::Serialize, serde::Deserialize)] struct Report;
/// # async fn generate_report() -> laravel::Result<Report> { Ok(Report) }
/// use std::time::Duration;
///
/// # async fn example() -> laravel::Result<()> {
/// let reports = laravel::cache::store("reports")?;
///
/// let report: Report = reports
///     .remember("monthly", Duration::from_secs(600), || async { generate_report().await })
///     .await?;
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct Repository {
    name: Arc<str>,
    prefix: Arc<str>,
    store: Arc<dyn ErasedStore>,
}

impl Repository {
    pub(super) fn new(name: &str, prefix: Arc<str>, store: Arc<dyn ErasedStore>) -> Self {
        Self {
            name: name.into(),
            prefix,
            store,
        }
    }

    /// The store's name, as configured.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The value of a key, or `None` when it's missing or expired.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read, or when the value can't be read as a `T`.
    pub async fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let Some(value) = self.store.get(&self.key(key)).await? else {
            return Ok(None);
        };

        Ok(Some(serde_json::from_str(&value)?))
    }

    /// Whether a key has a value that hasn't expired.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read.
    pub async fn has(&self, key: &str) -> Result<bool> {
        Ok(self.store.get(&self.key(key)).await?.is_some())
    }

    /// The value of a key, removing it from the cache.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read or written, or when the value can't be read as a `T`.
    pub async fn pull<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let value = self.get(key).await?;
        self.forget(key).await?;

        Ok(value)
    }

    /// Store a value for `ttl`. A zero TTL removes the key instead.
    ///
    /// # Errors
    ///
    /// Fails when the value can't be serialized, or the store can't be written.
    pub async fn put(&self, key: &str, value: impl Serialize, ttl: Duration) -> Result<()> {
        if ttl.is_zero() {
            self.forget(key).await?;
            return Ok(());
        }

        self.store
            .put(&self.key(key), serde_json::to_string(&value)?, Some(ttl))
            .await
    }

    /// Store a value only when the key has none, and say whether it was stored. Checking
    /// and storing are one atomic operation, so concurrent callers can use it as a claim.
    /// A zero TTL stores nothing.
    ///
    /// # Errors
    ///
    /// Fails when the value can't be serialized, or the store can't be written.
    pub async fn add(&self, key: &str, value: impl Serialize, ttl: Duration) -> Result<bool> {
        if ttl.is_zero() {
            return Ok(false);
        }

        self.store
            .add(&self.key(key), serde_json::to_string(&value)?, Some(ttl))
            .await
    }

    /// Store a value until it's forgotten or the cache is flushed.
    ///
    /// # Errors
    ///
    /// Fails when the value can't be serialized, or the store can't be written.
    pub async fn forever(&self, key: &str, value: impl Serialize) -> Result<()> {
        self.store
            .put(&self.key(key), serde_json::to_string(&value)?, None)
            .await
    }

    /// Add `by` to an integer value atomically, keeping its expiry, and return the result.
    /// A missing or expired key returns `None` and stays missing: [`add`](Self::add) a
    /// starting value first.
    ///
    /// ```no_run
    /// use std::time::Duration;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// let cache = laravel::cache::store("database")?;
    /// cache.add("visits", 0, Duration::from_secs(3600)).await?;
    /// let visits = cache.increment("visits", 1).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written, when the value isn't an integer, or on overflow.
    pub async fn increment(&self, key: &str, by: i64) -> Result<Option<i64>> {
        self.store.increment(&self.key(key), by).await
    }

    /// Subtract `by` from an integer value atomically. See [`increment`](Self::increment).
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written, when the value isn't an integer, or on overflow.
    pub async fn decrement(&self, key: &str, by: i64) -> Result<Option<i64>> {
        let Some(by) = by.checked_neg() else {
            return Err(crate::Error::msg(
                500,
                format!("Decrementing `{key}` by {by} overflows"),
            ));
        };

        self.increment(key, by).await
    }

    /// Remove a key, and say whether it had a value that hadn't expired.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    pub async fn forget(&self, key: &str) -> Result<bool> {
        self.store.forget(&self.key(key)).await
    }

    /// The cached value of a key, or the callback's value, which is stored for `ttl`.
    ///
    /// Concurrent misses each run the callback; use [`add`](Self::add) as a claim when the
    /// work must happen once. A callback's error is returned, and nothing is stored.
    ///
    /// ```no_run
    /// # #[derive(serde::Serialize, serde::Deserialize)] struct User;
    /// # async fn find_users() -> laravel::Result<Vec<User>> { Ok(Vec::new()) }
    /// use std::time::Duration;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// let users: Vec<User> = laravel::cache::remember("users", Duration::from_secs(60), || async {
    ///     find_users().await
    /// }).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read or written, when the cached value can't be read
    /// as a `T`, or with the callback's error.
    pub async fn remember<T, F, Fut>(&self, key: &str, ttl: Duration, callback: F) -> Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        if let Some(value) = self.get(key).await? {
            return Ok(value);
        }

        let value = callback().await?;
        self.put(key, &value, ttl).await?;

        Ok(value)
    }

    /// The cached value of a key, or the callback's value, which is stored until it's forgotten.
    /// See [`remember`](Self::remember).
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read or written, when the cached value can't be read
    /// as a `T`, or with the callback's error.
    pub async fn remember_forever<T, F, Fut>(&self, key: &str, callback: F) -> Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        if let Some(value) = self.get(key).await? {
            return Ok(value);
        }

        let value = callback().await?;
        self.forever(key, &value).await?;

        Ok(value)
    }

    /// Remove every value in the store. The prefix doesn't limit what's removed: flushing a
    /// database store empties its table.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    pub async fn flush(&self) -> Result<()> {
        self.store.flush().await
    }

    fn key(&self, key: &str) -> String {
        format!("{}{key}", self.prefix)
    }
}

impl fmt::Debug for Repository {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Repository")
            .field("name", &self.name)
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}
