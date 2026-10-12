//! Where cached values are kept: the contract every cache driver implements.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use crate::error::{Error, Result};

/// Keeps encoded cache values by key: the contract behind every cache driver.
///
/// Laravel Omega has [`MemoryStore`](super::MemoryStore), [`NullStore`](super::NullStore) and
/// a database store. A package adds another by implementing this trait and registering an instance
/// with [`CacheManager::add_store`](super::CacheManager::add_store):
///
/// ```
/// use std::time::Duration;
///
/// use laravel::cache::Store;
///
/// struct RedisStore { /* a connection */ }
///
/// impl Store for RedisStore {
///     async fn get(&self, key: &str) -> laravel::Result<Option<String>> {
///         // GET key...
///         # Ok(None)
///     }
///
///     async fn put(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<()> {
///         // SET key value PX ttl...
///         # Ok(())
///     }
///
///     async fn add(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<bool> {
///         // SET key value NX PX ttl...
///         # Ok(true)
///     }
///
///     async fn increment(&self, key: &str, by: i64) -> laravel::Result<Option<i64>> {
///         // A script that runs INCRBY only when the key exists...
///         # Ok(None)
///     }
///
///     async fn forget(&self, key: &str) -> laravel::Result<bool> {
///         // DEL key...
///         # Ok(false)
///     }
///
///     async fn flush(&self) -> laravel::Result<()> {
///         // FLUSHDB...
///         # Ok(())
///     }
/// }
/// ```
///
/// Keys arrive with the cache prefix already applied. Values are JSON, encoded by the
/// [`Repository`](super::Repository); integers are their decimal digits, so stores can
/// increment them in place. Every value has a TTL, and it's never zero.
///
/// `increment_or_add`, `touch`, `many` and `put_many` combine the required methods unless a
/// store overrides them with one step.
/// Locks are optional: the default lock methods fail, so a store supports
/// [locks](super::Lock) by implementing all five.
pub trait Store: Send + Sync + 'static {
    /// The value of a key that hasn't expired.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read. A missing or expired key isn't an error: it's `None`.
    fn get(&self, key: &str) -> impl Future<Output = Result<Option<String>>> + Send;

    /// Store a value, replacing any value and expiry the key had.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn put(&self, key: &str, value: String, ttl: Duration) -> impl Future<Output = Result<()>> + Send;

    /// Store a value only when the key has none, atomically, and say whether it was stored.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn add(&self, key: &str, value: String, ttl: Duration) -> impl Future<Output = Result<bool>> + Send;

    /// Add `by` to an integer value atomically, keeping its expiry, and return the result.
    /// A missing or expired key is `None`, and is left missing.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written, when the value isn't an integer, or on overflow.
    fn increment(&self, key: &str, by: i64) -> impl Future<Output = Result<Option<i64>>> + Send;

    /// Remove a key, and say whether it had a value that hadn't expired.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn forget(&self, key: &str) -> impl Future<Output = Result<bool>> + Send;

    /// Remove every value in the store, whatever its prefix. Locks are kept.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn flush(&self) -> impl Future<Output = Result<()>> + Send;

    /// Add `by` to an integer value, keeping its expiry, or [add](Self::add) `by` for `ttl` when
    /// the key has no value, and return the result. By default, this tries `increment`, then `add`,
    /// again if another caller changed the key in between.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written, when the value isn't an integer, or on overflow.
    fn increment_or_add(&self, key: &str, by: i64, ttl: Duration) -> impl Future<Output = Result<i64>> + Send {
        async move {
            // The key can expire, or be added, between the two steps...
            for _ in 0..3 {
                if let Some(value) = self.increment(key, by).await? {
                    return Ok(value);
                }
                if self.add(key, by.to_string(), ttl).await? {
                    return Ok(by);
                }
            }

            Err(Error::msg(
                500,
                format!("The cached value of `{key}` kept changing while it was incremented"),
            ))
        }
    }

    /// Give a value that hasn't expired a new expiry, `ttl` from now, and say whether it had one.
    /// By default, the value is read and stored again; stores override it to do it in one step.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read or written.
    fn touch(&self, key: &str, ttl: Duration) -> impl Future<Output = Result<bool>> + Send {
        async move {
            let Some(value) = self.get(key).await? else {
                return Ok(false);
            };
            self.put(key, value, ttl).await?;

            Ok(true)
        }
    }

    /// The values of several keys, in the order of `keys`. By default, each key is read in turn.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read.
    fn many(&self, keys: &[String]) -> impl Future<Output = Result<Vec<Option<String>>>> + Send {
        async move {
            let mut values = Vec::with_capacity(keys.len());
            for key in keys {
                values.push(self.get(key).await?);
            }

            Ok(values)
        }
    }

    /// Store several values with one expiry. By default, each value is stored in turn.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn put_many(&self, values: Vec<(String, String)>, ttl: Duration) -> impl Future<Output = Result<()>> + Send {
        async move {
            for (key, value) in values {
                self.put(&key, value, ttl).await?;
            }

            Ok(())
        }
    }

    /// Remove expired values and locks now. Does nothing by default, for stores that expire
    /// data themselves.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn prune(&self) -> impl Future<Output = Result<()>> + Send {
        async { Ok(()) }
    }

    /// Take a lock for `owner` until `ttl` passes, unless anyone holds it, and say whether it was taken.
    /// Stores without locks fail by default.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written, or doesn't support locks.
    fn acquire_lock(&self, name: &str, owner: &str, ttl: Duration) -> impl Future<Output = Result<bool>> + Send {
        let _ = (name, owner, ttl);
        async { Err(locks_unsupported()) }
    }

    /// Release a lock `owner` holds, and say whether it did.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written, or doesn't support locks.
    fn release_lock(&self, name: &str, owner: &str) -> impl Future<Output = Result<bool>> + Send {
        let _ = (name, owner);
        async { Err(locks_unsupported()) }
    }

    /// Release a lock whoever holds it.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written, or doesn't support locks.
    fn force_release_lock(&self, name: &str) -> impl Future<Output = Result<()>> + Send {
        let _ = name;
        async { Err(locks_unsupported()) }
    }

    /// Extend a lock `owner` holds, that hasn't expired, to `ttl` from now, and say whether it did.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written, or doesn't support locks.
    fn refresh_lock(&self, name: &str, owner: &str, ttl: Duration) -> impl Future<Output = Result<bool>> + Send {
        let _ = (name, owner, ttl);
        async { Err(locks_unsupported()) }
    }

    /// The owner of a lock that's held and hasn't expired.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read, or doesn't support locks.
    fn lock_owner(&self, name: &str) -> impl Future<Output = Result<Option<String>>> + Send {
        let _ = name;
        async { Err(locks_unsupported()) }
    }
}

impl<S: Store> Store for Arc<S> {
    async fn get(&self, key: &str) -> Result<Option<String>> {
        self.as_ref().get(key).await
    }

    async fn put(&self, key: &str, value: String, ttl: Duration) -> Result<()> {
        self.as_ref().put(key, value, ttl).await
    }

    async fn add(&self, key: &str, value: String, ttl: Duration) -> Result<bool> {
        self.as_ref().add(key, value, ttl).await
    }

    async fn increment(&self, key: &str, by: i64) -> Result<Option<i64>> {
        self.as_ref().increment(key, by).await
    }

    async fn forget(&self, key: &str) -> Result<bool> {
        self.as_ref().forget(key).await
    }

    async fn flush(&self) -> Result<()> {
        self.as_ref().flush().await
    }

    async fn increment_or_add(&self, key: &str, by: i64, ttl: Duration) -> Result<i64> {
        self.as_ref().increment_or_add(key, by, ttl).await
    }

    async fn touch(&self, key: &str, ttl: Duration) -> Result<bool> {
        self.as_ref().touch(key, ttl).await
    }

    async fn many(&self, keys: &[String]) -> Result<Vec<Option<String>>> {
        self.as_ref().many(keys).await
    }

    async fn put_many(&self, values: Vec<(String, String)>, ttl: Duration) -> Result<()> {
        self.as_ref().put_many(values, ttl).await
    }

    async fn prune(&self) -> Result<()> {
        self.as_ref().prune().await
    }

    async fn acquire_lock(&self, name: &str, owner: &str, ttl: Duration) -> Result<bool> {
        self.as_ref().acquire_lock(name, owner, ttl).await
    }

    async fn release_lock(&self, name: &str, owner: &str) -> Result<bool> {
        self.as_ref().release_lock(name, owner).await
    }

    async fn force_release_lock(&self, name: &str) -> Result<()> {
        self.as_ref().force_release_lock(name).await
    }

    async fn refresh_lock(&self, name: &str, owner: &str, ttl: Duration) -> Result<bool> {
        self.as_ref().refresh_lock(name, owner, ttl).await
    }

    async fn lock_owner(&self, name: &str) -> Result<Option<String>> {
        self.as_ref().lock_owner(name).await
    }
}

/// Keeps nothing, so every read misses: the `null` driver. Its locks are always
/// acquired and released, so they exclude nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct NullStore;

impl Store for NullStore {
    async fn get(&self, _key: &str) -> Result<Option<String>> {
        Ok(None)
    }

    async fn put(&self, _key: &str, _value: String, _ttl: Duration) -> Result<()> {
        Ok(())
    }

    async fn add(&self, _key: &str, _value: String, _ttl: Duration) -> Result<bool> {
        Ok(false)
    }

    async fn increment(&self, _key: &str, _by: i64) -> Result<Option<i64>> {
        Ok(None)
    }

    async fn forget(&self, _key: &str) -> Result<bool> {
        Ok(false)
    }

    async fn flush(&self) -> Result<()> {
        Ok(())
    }

    async fn increment_or_add(&self, _key: &str, by: i64, _ttl: Duration) -> Result<i64> {
        Ok(by)
    }

    async fn acquire_lock(&self, _name: &str, _owner: &str, _ttl: Duration) -> Result<bool> {
        Ok(true)
    }

    async fn release_lock(&self, _name: &str, _owner: &str) -> Result<bool> {
        Ok(true)
    }

    async fn force_release_lock(&self, _name: &str) -> Result<()> {
        Ok(())
    }

    async fn refresh_lock(&self, _name: &str, _owner: &str, _ttl: Duration) -> Result<bool> {
        Ok(true)
    }

    async fn lock_owner(&self, _name: &str) -> Result<Option<String>> {
        Ok(None)
    }
}

fn locks_unsupported() -> Error {
    Error::msg(500, "This cache store doesn't support locks")
}

/// Add `by` to a stored integer, for stores that increment by reading and writing the value.
pub(super) fn add_to_integer(key: &str, value: &str, by: i64) -> Result<i64> {
    let Ok(current) = value.parse::<i64>() else {
        return Err(Error::msg(500, format!("The cached value of `{key}` isn't an integer")));
    };

    current
        .checked_add(by)
        .ok_or_else(|| Error::msg(500, format!("Incrementing the cached value of `{key}` overflows")))
}

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A [`Store`] behind a pointer, so stores can be chosen when the application runs.
/// `Store`'s `async fn`s can't be called through `dyn`, so this boxes their futures.
pub(super) trait ErasedStore: Send + Sync {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<String>>>;
    fn put<'a>(&'a self, key: &'a str, value: String, ttl: Duration) -> BoxFuture<'a, Result<()>>;
    fn add<'a>(&'a self, key: &'a str, value: String, ttl: Duration) -> BoxFuture<'a, Result<bool>>;
    fn increment<'a>(&'a self, key: &'a str, by: i64) -> BoxFuture<'a, Result<Option<i64>>>;
    fn forget<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<bool>>;
    fn flush(&self) -> BoxFuture<'_, Result<()>>;
    fn increment_or_add<'a>(&'a self, key: &'a str, by: i64, ttl: Duration) -> BoxFuture<'a, Result<i64>>;
    fn touch<'a>(&'a self, key: &'a str, ttl: Duration) -> BoxFuture<'a, Result<bool>>;
    fn many<'a>(&'a self, keys: &'a [String]) -> BoxFuture<'a, Result<Vec<Option<String>>>>;
    fn put_many(&self, values: Vec<(String, String)>, ttl: Duration) -> BoxFuture<'_, Result<()>>;
    fn prune(&self) -> BoxFuture<'_, Result<()>>;
    fn acquire_lock<'a>(&'a self, name: &'a str, owner: &'a str, ttl: Duration) -> BoxFuture<'a, Result<bool>>;
    fn release_lock<'a>(&'a self, name: &'a str, owner: &'a str) -> BoxFuture<'a, Result<bool>>;
    fn force_release_lock<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<()>>;
    fn refresh_lock<'a>(&'a self, name: &'a str, owner: &'a str, ttl: Duration) -> BoxFuture<'a, Result<bool>>;
    fn lock_owner<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<String>>>;
}

impl<S: Store> ErasedStore for S {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(Store::get(self, key))
    }

    fn put<'a>(&'a self, key: &'a str, value: String, ttl: Duration) -> BoxFuture<'a, Result<()>> {
        Box::pin(Store::put(self, key, value, ttl))
    }

    fn add<'a>(&'a self, key: &'a str, value: String, ttl: Duration) -> BoxFuture<'a, Result<bool>> {
        Box::pin(Store::add(self, key, value, ttl))
    }

    fn increment<'a>(&'a self, key: &'a str, by: i64) -> BoxFuture<'a, Result<Option<i64>>> {
        Box::pin(Store::increment(self, key, by))
    }

    fn forget<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<bool>> {
        Box::pin(Store::forget(self, key))
    }

    fn flush(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(Store::flush(self))
    }

    fn increment_or_add<'a>(&'a self, key: &'a str, by: i64, ttl: Duration) -> BoxFuture<'a, Result<i64>> {
        Box::pin(Store::increment_or_add(self, key, by, ttl))
    }

    fn touch<'a>(&'a self, key: &'a str, ttl: Duration) -> BoxFuture<'a, Result<bool>> {
        Box::pin(Store::touch(self, key, ttl))
    }

    fn many<'a>(&'a self, keys: &'a [String]) -> BoxFuture<'a, Result<Vec<Option<String>>>> {
        Box::pin(Store::many(self, keys))
    }

    fn put_many(&self, values: Vec<(String, String)>, ttl: Duration) -> BoxFuture<'_, Result<()>> {
        Box::pin(Store::put_many(self, values, ttl))
    }

    fn prune(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(Store::prune(self))
    }

    fn acquire_lock<'a>(&'a self, name: &'a str, owner: &'a str, ttl: Duration) -> BoxFuture<'a, Result<bool>> {
        Box::pin(Store::acquire_lock(self, name, owner, ttl))
    }

    fn release_lock<'a>(&'a self, name: &'a str, owner: &'a str) -> BoxFuture<'a, Result<bool>> {
        Box::pin(Store::release_lock(self, name, owner))
    }

    fn force_release_lock<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(Store::force_release_lock(self, name))
    }

    fn refresh_lock<'a>(&'a self, name: &'a str, owner: &'a str, ttl: Duration) -> BoxFuture<'a, Result<bool>> {
        Box::pin(Store::refresh_lock(self, name, owner, ttl))
    }

    fn lock_owner<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(Store::lock_owner(self, name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers_are_incremented_without_overflowing() {
        assert_eq!(add_to_integer("visits", "41", 1).unwrap(), 42);
        assert_eq!(add_to_integer("visits", "-1", -1).unwrap(), -2);
        assert!(add_to_integer("visits", "\"41\"", 1).is_err());
        assert!(add_to_integer("visits", "4.1", 1).is_err());
        assert!(add_to_integer("visits", &i64::MAX.to_string(), 1).is_err());
    }
}
