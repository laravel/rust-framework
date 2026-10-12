//! A cache store's typed API: values in, values out, with the application's prefix.

use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use jiff::ZonedArithmetic;
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::events::{CacheFlushed, CacheHit, CacheMissed, KeyForgotten, KeyWritten};
use super::lock::Lock;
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
/// use laravel::time::ToSpan;
///
/// # async fn example() -> laravel::Result<()> {
/// let reports = laravel::cache::store("reports")?;
///
/// let report: Report = reports
///     .remember("monthly", 10.minutes(), || async { generate_report().await })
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
        let Some(value) = self.read(key).await? else {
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
        Ok(self.read(key).await?.is_some())
    }

    /// The values of several keys, in the order of `keys`: `None` for each key that's missing
    /// or expired. The database store reads them in one query.
    ///
    /// ```no_run
    /// # #[derive(serde::Deserialize)] struct User;
    /// # async fn example() -> laravel::Result<()> {
    /// let users: Vec<Option<User>> = laravel::cache::many(["user:1", "user:2"]).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read, or when a value can't be read as a `T`.
    pub async fn many<T: DeserializeOwned>(
        &self,
        keys: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<Vec<Option<T>>> {
        let keys: Vec<String> = keys.into_iter().map(|key| key.as_ref().to_owned()).collect();
        let prefixed: Vec<String> = keys.iter().map(|key| self.key(key)).collect();

        let started = Instant::now();
        let values = self.store.many(&prefixed).await?;
        let duration = started.elapsed();
        for (key, value) in keys.iter().zip(&values) {
            self.retrieved(key, value.as_deref(), duration).await?;
        }

        values
            .into_iter()
            .map(|value| Ok(value.map(|value| serde_json::from_str(&value)).transpose()?))
            .collect()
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

    /// Store a value for `ttl`, such as `5.minutes()` with [`ToSpan`](crate::time::ToSpan) in
    /// scope, or a `std::time::Duration`. A zero TTL removes the key instead.
    ///
    /// ```no_run
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// laravel::cache::put("greeting", "Hello", 5.minutes()).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the value can't be serialized, or the store can't be written.
    pub async fn put(&self, key: &str, value: impl Serialize, ttl: impl Into<ZonedArithmetic>) -> Result<()> {
        let ttl = exact_duration(ttl);
        if ttl.is_zero() {
            self.forget(key).await?;
            return Ok(());
        }

        let value = serde_json::to_string(&value)?;
        let announced = crate::event::observed::<KeyWritten>().then(|| value.clone());

        let started = Instant::now();
        self.store.put(&self.key(key), value, ttl).await?;

        if let Some(value) = announced {
            self.written(key, value, ttl, started.elapsed()).await?;
        }

        Ok(())
    }

    /// Store several values for `ttl`. A zero TTL removes the keys instead. The database store
    /// writes them in one query.
    ///
    /// ```no_run
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// laravel::cache::put_many([("user:1", "Taylor"), ("user:2", "Abigail")], 1.minute()).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when a value can't be serialized, or the store can't be written.
    pub async fn put_many<K: AsRef<str>, V: Serialize>(
        &self,
        values: impl IntoIterator<Item = (K, V)>,
        ttl: impl Into<ZonedArithmetic>,
    ) -> Result<()> {
        let ttl = exact_duration(ttl);
        let values = values
            .into_iter()
            .map(|(key, value)| Ok((key.as_ref().to_owned(), serde_json::to_string(&value)?)))
            .collect::<Result<Vec<_>>>()?;

        self.put_encoded(values, ttl).await
    }

    /// Store a value only when the key has none, and say whether it was stored. Checking
    /// and storing are one atomic operation, so concurrent callers can use it as a claim.
    /// A zero TTL stores nothing.
    ///
    /// # Errors
    ///
    /// Fails when the value can't be serialized, or the store can't be written.
    pub async fn add(&self, key: &str, value: impl Serialize, ttl: impl Into<ZonedArithmetic>) -> Result<bool> {
        let ttl = exact_duration(ttl);
        if ttl.is_zero() {
            return Ok(false);
        }

        let value = serde_json::to_string(&value)?;
        let announced = crate::event::observed::<KeyWritten>().then(|| value.clone());

        let started = Instant::now();
        let added = self.store.add(&self.key(key), value, ttl).await?;

        if let Some(value) = announced.filter(|_| added) {
            self.written(key, value, ttl, started.elapsed()).await?;
        }

        Ok(added)
    }

    /// Add `by` to an integer value atomically, keeping its expiry, and return the result.
    /// A missing or expired key returns `None` and stays missing: [`add`](Self::add) a
    /// starting value first.
    ///
    /// ```no_run
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// let cache = laravel::cache::store("database")?;
    /// cache.add("visits", 0, 1.hour()).await?;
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

    /// Add `by` to an integer value atomically, keeping its expiry, or [add](Self::add) the key
    /// with `by` as its value for `ttl` when it's missing or expired. Returns the result. The
    /// lifetime only applies when the key is added; refresh an existing one with [`touch`](Self::touch).
    /// A negative `by` counts down. With a zero lifetime, only an existing value changes.
    ///
    /// ```no_run
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// let hits = laravel::cache::increment_or_add("hits:203.0.113.7", 1, 1.minute()).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written, when the value isn't an integer, or on overflow.
    pub async fn increment_or_add(&self, key: &str, by: i64, ttl: impl Into<ZonedArithmetic>) -> Result<i64> {
        let ttl = exact_duration(ttl);
        if ttl.is_zero() {
            return Ok(self.increment(key, by).await?.unwrap_or(by));
        }

        self.store.increment_or_add(&self.key(key), by, ttl).await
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
        let started = Instant::now();
        let removed = self.store.forget(&self.key(key)).await?;

        let duration = started.elapsed();
        crate::event::dispatch_observed(|| KeyForgotten {
            store: self.name.to_string(),
            key: key.to_owned(),
            duration,
        })
        .await?;

        Ok(removed)
    }

    /// Give a value that hasn't expired a new lifetime, `ttl` from now, without rewriting it,
    /// and say whether the key had a value. A zero lifetime removes the key instead.
    ///
    /// ```no_run
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// laravel::cache::touch("session:summary", 30.minutes()).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read or written.
    pub async fn touch(&self, key: &str, ttl: impl Into<ZonedArithmetic>) -> Result<bool> {
        let ttl = exact_duration(ttl);
        if ttl.is_zero() {
            return self.forget(key).await;
        }

        self.store.touch(&self.key(key), ttl).await
    }

    /// The cached value of a key, or the callback's value, which is stored for `ttl`.
    ///
    /// Concurrent misses each run the callback; use [`add`](Self::add) as a claim when the
    /// work must happen once. A callback's error is returned, and nothing is stored.
    ///
    /// ```no_run
    /// # #[derive(serde::Serialize, serde::Deserialize)] struct User;
    /// # async fn find_users() -> laravel::Result<Vec<User>> { Ok(Vec::new()) }
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// let users: Vec<User> = laravel::cache::remember("users", 1.minute(), || async {
    ///     find_users().await
    /// }).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read or written, when the cached value can't be read
    /// as a `T`, or with the callback's error.
    pub async fn remember<T, F, Fut>(&self, key: &str, ttl: impl Into<ZonedArithmetic>, callback: F) -> Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let ttl = exact_duration(ttl);
        if let Some(value) = self.get(key).await? {
            return Ok(value);
        }

        let value = callback().await?;
        self.put(key, &value, ttl).await?;

        Ok(value)
    }

    /// The cached value of a key, served while it's stale and refreshed in the background.
    ///
    /// For `fresh` after the callback computes it, the value is returned as is. After that,
    /// until `stale` has passed, the stale value is returned at once while a
    /// [background task](crate::task::background) runs the callback and stores the new value,
    /// holding a [lock](Self::lock) so only one process refreshes it. After `stale`, the value
    /// has expired, and the callback runs before returning, as in [`remember`](Self::remember).
    ///
    /// ```no_run
    /// # #[derive(serde::Serialize, serde::Deserialize)] struct Stats;
    /// # async fn compute_stats() -> laravel::Result<Stats> { Ok(Stats) }
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// let stats: Stats = laravel::cache::flexible("stats", 5.seconds(), 10.seconds(), || async {
    ///     compute_stats().await
    /// }).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// The callback may run after the request has finished, so it owns what it uses: clone
    /// or move values into it. Outside the application, a stale value is refreshed before
    /// it's returned. Background failures are reported rather than returned.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read or written, when the cached value can't be read
    /// as a `T`, or with the callback's error when it runs before returning.
    pub async fn flexible<T, F, Fut>(
        &self,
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
        let (fresh, stale) = (exact_duration(fresh), exact_duration(stale));
        let keys = [self.key(key), self.key(&flexible_created_key(key))];
        let started = Instant::now();
        let mut found = self.store.many(&keys).await?.into_iter();
        let (value, created) = (found.next().flatten(), found.next().flatten());

        // The time it was computed is internal, so only the value's key is announced...
        let value = value.filter(|_| created.is_some());
        self.retrieved(key, value.as_deref(), started.elapsed()).await?;

        if let (Some(value), Some(created)) = (value, created) {
            let value: T = serde_json::from_str(&value)?;
            let created: i64 = serde_json::from_str(&created)?;
            if milliseconds_now() < created.saturating_add(milliseconds(fresh)) {
                return Ok(value);
            }

            self.refresh_flexible(key, created, stale, callback).await?;
            return Ok(value);
        }

        let value = callback().await?;
        self.put_flexible(key, serde_json::to_string(&value)?, stale).await?;

        Ok(value)
    }

    /// Remove expired values and locks from the store now. The database store also does this
    /// in the background, at most once per its `prune_every` interval; the memory store sweeps
    /// itself as values are written.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    pub async fn prune(&self) -> Result<()> {
        self.store.prune().await
    }

    /// Remove every value in the store. The prefix doesn't limit what's removed: flushing a
    /// database store empties its table.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    pub async fn flush(&self) -> Result<()> {
        let started = Instant::now();
        self.store.flush().await?;

        let duration = started.elapsed();
        crate::event::dispatch_observed(|| CacheFlushed {
            store: self.name.to_string(),
            duration,
        })
        .await
    }

    /// A lock in this store, held for `ttl` once it's taken. Getting it does no I/O.
    ///
    /// ```no_run
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// let lock = laravel::cache::store("database")?.lock("reports", 10.seconds());
    ///
    /// if lock.acquire().await? {
    ///     // ...
    ///     lock.release().await?;
    /// }
    /// # Ok(()) }
    /// ```
    pub fn lock(&self, name: &str, ttl: impl Into<ZonedArithmetic>) -> Lock {
        Lock::new(Arc::clone(&self.store), name, self.key(name), exact_duration(ttl), None)
    }

    /// A lock held by `owner`, from another lock's [`owner`](Lock::owner), to release or check it
    /// in another task or process. Refresh it with [`refresh_for`](Lock::refresh_for).
    ///
    /// ```no_run
    /// # async fn example(owner: String) -> laravel::Result<()> {
    /// laravel::cache::restore_lock("processing", &owner)?.release().await?;
    /// # Ok(()) }
    /// ```
    pub fn restore_lock(&self, name: &str, owner: &str) -> Lock {
        Lock::new(
            Arc::clone(&self.store),
            name,
            self.key(name),
            Duration::ZERO,
            Some(owner),
        )
    }

    fn key(&self, key: &str) -> String {
        format!("{}{key}", self.prefix)
    }

    /// Read a key's value, announcing the hit or miss.
    async fn read(&self, key: &str) -> Result<Option<String>> {
        let started = Instant::now();
        let value = self.store.get(&self.key(key)).await?;
        self.retrieved(key, value.as_deref(), started.elapsed()).await?;

        Ok(value)
    }

    async fn retrieved(&self, key: &str, value: Option<&str>, duration: Duration) -> Result<()> {
        match value {
            Some(value) => {
                crate::event::dispatch_observed(|| CacheHit {
                    store: self.name.to_string(),
                    key: key.to_owned(),
                    value: value.to_owned(),
                    duration,
                })
                .await
            }
            None => {
                crate::event::dispatch_observed(|| CacheMissed {
                    store: self.name.to_string(),
                    key: key.to_owned(),
                    duration,
                })
                .await
            }
        }
    }

    async fn written(&self, key: &str, value: String, ttl: Duration, duration: Duration) -> Result<()> {
        crate::event::dispatch_observed(|| KeyWritten {
            store: self.name.to_string(),
            key: key.to_owned(),
            value,
            ttl,
            duration,
        })
        .await
    }

    /// Store encoded values by their keys without the prefix, announcing each.
    async fn put_encoded(&self, values: Vec<(String, String)>, ttl: Duration) -> Result<()> {
        if ttl.is_zero() {
            for (key, _) in &values {
                self.forget(key).await?;
            }
            return Ok(());
        }

        let announced = crate::event::observed::<KeyWritten>().then(|| values.clone());
        let prefixed = values.into_iter().map(|(key, value)| (self.key(&key), value)).collect();

        let started = Instant::now();
        self.store.put_many(prefixed, ttl).await?;

        let duration = started.elapsed();
        for (key, value) in announced.into_iter().flatten() {
            self.written(&key, value, ttl, duration).await?;
        }

        Ok(())
    }

    /// Store a flexible value and when it was computed, announcing only the value.
    async fn put_flexible(&self, key: &str, value: String, stale: Duration) -> Result<()> {
        let created_key = self.key(&flexible_created_key(key));
        if stale.is_zero() {
            self.store.forget(&created_key).await?;
            self.forget(key).await?;
            return Ok(());
        }

        let announced = crate::event::observed::<KeyWritten>().then(|| value.clone());
        let values = vec![(self.key(key), value), (created_key, milliseconds_now().to_string())];

        let started = Instant::now();
        self.store.put_many(values, stale).await?;

        if let Some(value) = announced {
            self.written(key, value, stale, started.elapsed()).await?;
        }

        Ok(())
    }

    /// Recompute a stale flexible value, in the background inside the application...
    async fn refresh_flexible<T, F, Fut>(&self, key: &str, created: i64, stale: Duration, callback: F) -> Result<()>
    where
        T: Serialize + DeserializeOwned + Send + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        let repository = self.clone();
        let key = key.to_owned();
        let refresh = async move {
            let lock = repository.lock(
                &format!("laravel:flexible:lock:{key}"),
                stale.max(Duration::from_secs(1)),
            );

            lock.get(|| async {
                // Another process may have refreshed the value since it was read...
                let current = repository
                    .store
                    .get(&repository.key(&flexible_created_key(&key)))
                    .await?;
                if current.and_then(|current| current.parse::<i64>().ok()) != Some(created) {
                    return Ok(());
                }

                let value = serde_json::to_string(&callback().await?)?;
                repository.put_flexible(&key, value, stale).await
            })
            .await?;

            Ok(())
        };

        if crate::context::Context::current().is_none() {
            return refresh.await;
        }

        // Once the server is shutting down, the stale value is still served without a refresh...
        let _ = crate::task::background(refresh);

        Ok(())
    }
}

/// A lifetime as an exact duration from now, on the application's clock. Calendar units count
/// in UTC; a negative lifetime is zero, and one too long to represent is the longest duration.
pub(crate) fn exact_duration(lifetime: impl Into<ZonedArithmetic>) -> Duration {
    let now = crate::now();
    let Ok(later) = now.checked_add(lifetime) else {
        return Duration::MAX;
    };

    Duration::try_from(later.timestamp().duration_since(now.timestamp())).unwrap_or(Duration::ZERO)
}

/// The key holding when a flexible value was computed, in milliseconds since the Unix epoch.
fn flexible_created_key(key: &str) -> String {
    format!("laravel:flexible:created:{key}")
}

/// The application's time, in milliseconds since the Unix epoch.
fn milliseconds_now() -> i64 {
    let elapsed = crate::clock::system_now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();

    i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
}

fn milliseconds(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

impl fmt::Debug for Repository {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Repository")
            .field("name", &self.name)
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}
