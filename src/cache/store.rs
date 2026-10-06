//! Where cached values are kept.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use crate::error::Result;

/// Keeps cached values by key: the array and null stores, or a store of
/// your own.
///
/// Values are bytes: [`Cache`](super::Cache) serializes them as JSON, so an
/// integer is its ASCII digits and a store can [increment](Store::increment)
/// it in place. Expiring values
/// always have a TTL above zero: [`Cache`](super::Cache) forgets a value
/// put with none left.
///
/// [`add`](Store::add), [`increment`](Store::increment), [`hit`](Store::hit)
/// and the lock methods must be atomic, since processes sharing the store race on them.
/// A store such as Redis does each in one command or script.
///
/// ```
/// use std::time::Duration;
///
/// use laravel::cache::{Cache, Hits, Store};
///
/// struct MyStore { /* a client */ }
///
/// impl Store for MyStore {
///     async fn get(&self, key: &str) -> laravel::Result<Option<Vec<u8>>> {
///         // GET key
///         # Ok(None)
///     }
///     async fn put(&self, key: &str, value: Vec<u8>, ttl: Duration) -> laravel::Result<bool> {
///         // SET key value PX ttl
///         # Ok(true)
///     }
///     async fn forever(&self, key: &str, value: Vec<u8>) -> laravel::Result<bool> {
///         // SET key value
///         # Ok(true)
///     }
///     async fn add(&self, key: &str, value: Vec<u8>, ttl: Option<Duration>) -> laravel::Result<bool> {
///         // SET key value NX PX ttl
///         # Ok(true)
///     }
///     async fn increment(&self, key: &str, by: i64) -> laravel::Result<i64> {
///         // INCRBY key by
///         # Ok(by)
///     }
///     async fn touch(&self, key: &str, ttl: Duration) -> laravel::Result<bool> {
///         // PEXPIRE key ttl XX
///         # Ok(true)
///     }
///     async fn forget(&self, key: &str) -> laravel::Result<bool> {
///         // DEL key
///         # Ok(true)
///     }
///     async fn flush(&self) -> laravel::Result<bool> {
///         // FLUSHDB
///         # Ok(true)
///     }
///     async fn acquire_lock(&self, name: &str, owner: &str, ttl: Option<Duration>) -> laravel::Result<bool> {
///         // SET name owner NX PX ttl
///         # Ok(true)
///     }
///     async fn release_lock(&self, name: &str, owner: &str) -> laravel::Result<bool> {
///         // DEL name, when its value is owner
///         # Ok(true)
///     }
///     async fn force_release_lock(&self, name: &str) -> laravel::Result<()> {
///         // DEL name
///         # Ok(())
///     }
///     async fn refresh_lock(&self, name: &str, owner: &str, ttl: Option<Duration>) -> laravel::Result<bool> {
///         // PEXPIRE name ttl, or PERSIST name, when its value is owner
///         # Ok(true)
///     }
///     async fn lock_owner(&self, name: &str) -> laravel::Result<Option<String>> {
///         // GET name
///         # Ok(None)
///     }
///     async fn hit(&self, key: &str, window: Duration) -> laravel::Result<Hits> {
///         // INCR key, then PEXPIRE key window NX, then PTTL key, in one script
///         # Ok(Hits { count: 1, resets_in: window })
///     }
///     async fn hits(&self, key: &str) -> laravel::Result<Option<Hits>> {
///         // GET key and PTTL key
///         # Ok(None)
///     }
/// }
///
/// let cache = Cache::new(MyStore {});
/// ```
pub trait Store: Send + Sync + 'static {
    /// The value at a key, or `None` when it's missing or expired.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read.
    fn get(&self, key: &str) -> impl Future<Output = Result<Option<Vec<u8>>>> + Send;

    /// The values at several keys, in order. Gets each in turn by default.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read.
    fn many(&self, keys: &[&str]) -> impl Future<Output = Result<Vec<Option<Vec<u8>>>>> + Send {
        async move {
            let mut values = Vec::with_capacity(keys.len());
            for key in keys {
                values.push(self.get(key).await?);
            }
            Ok(values)
        }
    }

    /// Keep a value for a time, replacing any value at the key. Returns
    /// whether it was kept.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn put(&self, key: &str, value: Vec<u8>, ttl: Duration) -> impl Future<Output = Result<bool>> + Send;

    /// Keep several values for a time. Puts each in turn by default.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn put_many(&self, values: Vec<(String, Vec<u8>)>, ttl: Duration) -> impl Future<Output = Result<bool>> + Send {
        async move {
            let mut kept = true;
            for (key, value) in values {
                kept &= self.put(&key, value, ttl).await?;
            }
            Ok(kept)
        }
    }

    /// Keep a value until it's forgotten.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn forever(&self, key: &str, value: Vec<u8>) -> impl Future<Output = Result<bool>> + Send;

    /// Keep a value only when the key is missing or expired, atomically,
    /// for a time or, with `None`, until it's forgotten. Returns whether it
    /// was kept.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn add(&self, key: &str, value: Vec<u8>, ttl: Option<Duration>) -> impl Future<Output = Result<bool>> + Send;

    /// Add to the integer at a key, atomically, and return the result. A
    /// missing key starts from zero and never expires; an existing value
    /// keeps its expiry.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written, the value isn't an integer,
    /// or the result would overflow an `i64`.
    fn increment(&self, key: &str, by: i64) -> impl Future<Output = Result<i64>> + Send;

    /// Subtract from the integer at a key: [`increment`](Store::increment)
    /// by the negative, by default.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written, the value isn't an integer,
    /// or the result would overflow an `i64`.
    fn decrement(&self, key: &str, by: i64) -> impl Future<Output = Result<i64>> + Send {
        async move {
            let by = by.checked_neg().ok_or_else(|| Overflow::new(key))?;
            self.increment(key, by).await
        }
    }

    /// Give a value that's kept a new time to live. Returns whether there
    /// was a value.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn touch(&self, key: &str, ttl: Duration) -> impl Future<Output = Result<bool>> + Send;

    /// Remove the value at a key. Returns whether it was removed: a
    /// missing key isn't an error.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn forget(&self, key: &str) -> impl Future<Output = Result<bool>> + Send;

    /// Take the value at a key: read it and remove it. The default reads
    /// and then removes, which isn't atomic. Redis does both in `GETDEL`.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn pull(&self, key: &str) -> impl Future<Output = Result<Option<Vec<u8>>>> + Send {
        async move {
            let value = self.get(key).await?;
            self.forget(key).await?;
            Ok(value)
        }
    }

    /// Remove every value in the store, including those of anything else
    /// sharing it. Locks aren't values: they're left as they are.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn flush(&self) -> impl Future<Output = Result<bool>> + Send;

    /// Take a lock for an owner, atomically, unless another owner holds it.
    /// It's released after `ttl`, or with `None`, only when released.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn acquire_lock(&self, name: &str, owner: &str, ttl: Option<Duration>)
    -> impl Future<Output = Result<bool>> + Send;

    /// Release a lock, atomically, when the owner holds it. Returns whether it did.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn release_lock(&self, name: &str, owner: &str) -> impl Future<Output = Result<bool>> + Send;

    /// Release a lock, whoever holds it.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn force_release_lock(&self, name: &str) -> impl Future<Output = Result<()>> + Send;

    /// Give a lock the owner holds a new `ttl`, or with `None`, no expiry,
    /// atomically. Returns whether the owner holds it.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn refresh_lock(&self, name: &str, owner: &str, ttl: Option<Duration>)
    -> impl Future<Output = Result<bool>> + Send;

    /// Who holds a lock, if anyone.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read.
    fn lock_owner(&self, name: &str) -> impl Future<Output = Result<Option<String>>> + Send;

    /// Count one more hit at a key, atomically, in a window that starts
    /// with the first: a missing or expired key, or one kept forever,
    /// starts a window of `window`, and later hits don't move its end. The
    /// count is kept as the value at the key, so it's an integer like any
    /// other. For the [rate limiter](crate::rate_limiter).
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written, or the value isn't an integer.
    fn hit(&self, key: &str, window: Duration) -> impl Future<Output = Result<Hits>> + Send;

    /// The hits counted at a key, and when its window ends, or `None` when
    /// there are none.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read, or the value isn't an integer.
    fn hits(&self, key: &str) -> impl Future<Output = Result<Option<Hits>>> + Send;
}

/// The hits counted in a window: see [`Store::hit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hits {
    /// The hits so far.
    pub count: u64,
    /// How long until the window ends and the count starts over.
    pub resets_in: Duration,
}

pub(super) type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A [`Store`] behind a pointer, so the store can be chosen when the
/// application runs. `Store`'s `async fn`s can't be called through `dyn`,
/// so this boxes their futures.
pub(super) trait ErasedStore: Send + Sync {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Vec<u8>>>>;
    fn many<'a>(&'a self, keys: &'a [&'a str]) -> BoxFuture<'a, Result<Vec<Option<Vec<u8>>>>>;
    fn put<'a>(&'a self, key: &'a str, value: Vec<u8>, ttl: Duration) -> BoxFuture<'a, Result<bool>>;
    fn put_many(&self, values: Vec<(String, Vec<u8>)>, ttl: Duration) -> BoxFuture<'_, Result<bool>>;
    fn forever<'a>(&'a self, key: &'a str, value: Vec<u8>) -> BoxFuture<'a, Result<bool>>;
    fn add<'a>(&'a self, key: &'a str, value: Vec<u8>, ttl: Option<Duration>) -> BoxFuture<'a, Result<bool>>;
    fn increment<'a>(&'a self, key: &'a str, by: i64) -> BoxFuture<'a, Result<i64>>;
    fn decrement<'a>(&'a self, key: &'a str, by: i64) -> BoxFuture<'a, Result<i64>>;
    fn touch<'a>(&'a self, key: &'a str, ttl: Duration) -> BoxFuture<'a, Result<bool>>;
    fn forget<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<bool>>;
    fn pull<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Vec<u8>>>>;
    fn flush(&self) -> BoxFuture<'_, Result<bool>>;
    fn acquire_lock<'a>(&'a self, name: &'a str, owner: &'a str, ttl: Option<Duration>) -> BoxFuture<'a, Result<bool>>;
    fn release_lock<'a>(&'a self, name: &'a str, owner: &'a str) -> BoxFuture<'a, Result<bool>>;
    fn force_release_lock<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<()>>;
    fn refresh_lock<'a>(&'a self, name: &'a str, owner: &'a str, ttl: Option<Duration>) -> BoxFuture<'a, Result<bool>>;
    fn lock_owner<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<String>>>;
    fn hit<'a>(&'a self, key: &'a str, window: Duration) -> BoxFuture<'a, Result<Hits>>;
    fn hits<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Hits>>>;
}

impl<S: Store> ErasedStore for S {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Vec<u8>>>> {
        Box::pin(Store::get(self, key))
    }

    fn many<'a>(&'a self, keys: &'a [&'a str]) -> BoxFuture<'a, Result<Vec<Option<Vec<u8>>>>> {
        Box::pin(Store::many(self, keys))
    }

    fn put<'a>(&'a self, key: &'a str, value: Vec<u8>, ttl: Duration) -> BoxFuture<'a, Result<bool>> {
        Box::pin(Store::put(self, key, value, ttl))
    }

    fn put_many(&self, values: Vec<(String, Vec<u8>)>, ttl: Duration) -> BoxFuture<'_, Result<bool>> {
        Box::pin(Store::put_many(self, values, ttl))
    }

    fn forever<'a>(&'a self, key: &'a str, value: Vec<u8>) -> BoxFuture<'a, Result<bool>> {
        Box::pin(Store::forever(self, key, value))
    }

    fn add<'a>(&'a self, key: &'a str, value: Vec<u8>, ttl: Option<Duration>) -> BoxFuture<'a, Result<bool>> {
        Box::pin(Store::add(self, key, value, ttl))
    }

    fn increment<'a>(&'a self, key: &'a str, by: i64) -> BoxFuture<'a, Result<i64>> {
        Box::pin(Store::increment(self, key, by))
    }

    fn decrement<'a>(&'a self, key: &'a str, by: i64) -> BoxFuture<'a, Result<i64>> {
        Box::pin(Store::decrement(self, key, by))
    }

    fn touch<'a>(&'a self, key: &'a str, ttl: Duration) -> BoxFuture<'a, Result<bool>> {
        Box::pin(Store::touch(self, key, ttl))
    }

    fn forget<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<bool>> {
        Box::pin(Store::forget(self, key))
    }

    fn pull<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Vec<u8>>>> {
        Box::pin(Store::pull(self, key))
    }

    fn flush(&self) -> BoxFuture<'_, Result<bool>> {
        Box::pin(Store::flush(self))
    }

    fn acquire_lock<'a>(&'a self, name: &'a str, owner: &'a str, ttl: Option<Duration>) -> BoxFuture<'a, Result<bool>> {
        Box::pin(Store::acquire_lock(self, name, owner, ttl))
    }

    fn release_lock<'a>(&'a self, name: &'a str, owner: &'a str) -> BoxFuture<'a, Result<bool>> {
        Box::pin(Store::release_lock(self, name, owner))
    }

    fn force_release_lock<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(Store::force_release_lock(self, name))
    }

    fn refresh_lock<'a>(&'a self, name: &'a str, owner: &'a str, ttl: Option<Duration>) -> BoxFuture<'a, Result<bool>> {
        Box::pin(Store::refresh_lock(self, name, owner, ttl))
    }

    fn lock_owner<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(Store::lock_owner(self, name))
    }

    fn hit<'a>(&'a self, key: &'a str, window: Duration) -> BoxFuture<'a, Result<Hits>> {
        Box::pin(Store::hit(self, key, window))
    }

    fn hits<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Hits>>> {
        Box::pin(Store::hits(self, key))
    }
}

/// The error for incrementing a value that isn't an integer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("The cached value at `{key}` isn't an integer, so it can't be incremented")]
pub struct NotAnInteger {
    key: String,
}

impl NotAnInteger {
    /// The error for the value at a key.
    pub fn new(key: &str) -> Self {
        Self { key: key.to_owned() }
    }
}

/// The error for incrementing a value past what an `i64` holds.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Incrementing the cached value at `{key}` would overflow")]
pub struct Overflow {
    key: String,
}

impl Overflow {
    /// The error for the value at a key.
    pub fn new(key: &str) -> Self {
        Self { key: key.to_owned() }
    }
}

/// Keeps nothing, so every read misses: the `null` store, for turning the
/// cache off. Locks are always acquired, but no owner is kept, so
/// [`Lock::is_owned`](super::Lock::is_owned) is `false`.
#[derive(Debug, Clone, Copy, Default)]
pub struct NullStore;

impl Store for NullStore {
    async fn get(&self, _key: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    async fn put(&self, _key: &str, _value: Vec<u8>, _ttl: Duration) -> Result<bool> {
        Ok(false)
    }

    async fn forever(&self, _key: &str, _value: Vec<u8>) -> Result<bool> {
        Ok(false)
    }

    async fn add(&self, _key: &str, _value: Vec<u8>, _ttl: Option<Duration>) -> Result<bool> {
        Ok(false)
    }

    /// A counter that's never kept: `by`, as if the key were missing.
    async fn increment(&self, _key: &str, by: i64) -> Result<i64> {
        Ok(by)
    }

    async fn touch(&self, _key: &str, _ttl: Duration) -> Result<bool> {
        Ok(false)
    }

    async fn forget(&self, _key: &str) -> Result<bool> {
        Ok(true)
    }

    async fn flush(&self) -> Result<bool> {
        Ok(true)
    }

    async fn acquire_lock(&self, _name: &str, _owner: &str, _ttl: Option<Duration>) -> Result<bool> {
        Ok(true)
    }

    async fn release_lock(&self, _name: &str, _owner: &str) -> Result<bool> {
        Ok(true)
    }

    async fn force_release_lock(&self, _name: &str) -> Result<()> {
        Ok(())
    }

    async fn refresh_lock(&self, _name: &str, _owner: &str, _ttl: Option<Duration>) -> Result<bool> {
        Ok(true)
    }

    async fn lock_owner(&self, _name: &str) -> Result<Option<String>> {
        Ok(None)
    }

    /// A count that's never kept: the first hit of a window, every time.
    async fn hit(&self, _key: &str, window: Duration) -> Result<Hits> {
        Ok(Hits {
            count: 1,
            resets_in: window,
        })
    }

    async fn hits(&self, _key: &str) -> Result<Option<Hits>> {
        Ok(None)
    }
}
