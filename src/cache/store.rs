use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use futures_util::future::BoxFuture;

use crate::error::{Error, Result};

/// Keeps encoded cache values by key: the contract behind every cache driver.
///
/// Laravel Omega has [`MemoryStore`](super::MemoryStore), [`DiscardStore`](super::DiscardStore), and
/// database and Redis stores. A package adds another by implementing this trait and registering a
/// named factory with [`Drivers::extend`](super::Drivers::extend):
///
/// ```
/// use std::time::Duration;
///
/// use laravel::cache::Store;
///
/// struct MemcachedStore { /* a client */ }
///
/// impl Store for MemcachedStore {
///     async fn get(&self, key: &str) -> laravel::Result<Option<String>> {
///         // get key...
///         # Ok(None)
///     }
///
///     async fn put(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<()> {
///         // set key 0 ttl value...
///         # Ok(())
///     }
///
///     async fn add(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<bool> {
///         // add key 0 ttl value...
///         # Ok(true)
///     }
///
///     async fn increment(&self, key: &str, by: i64) -> laravel::Result<Option<i64>> {
///         // incr key by, which misses when the key doesn't exist...
///         # Ok(None)
///     }
///
///     async fn forget(&self, key: &str) -> laravel::Result<bool> {
///         // delete key...
///         # Ok(false)
///     }
///
///     async fn flush(&self) -> laravel::Result<()> {
///         // flush_all...
///         # Ok(())
///     }
/// }
/// ```
///
/// Keys arrive with the cache prefix already applied. Values are JSON that the
/// [`Repository`](super::Repository) encodes. Integers are their decimal digits, so stores can
/// increment them in place. Every value has a TTL, and it's never zero.
///
/// `increment_or_add`, `touch`, `many`, `put_many`, `hit` and `hits` combine the required methods
/// unless a store overrides them with one step.
///
/// Locks are optional. A store supports [locks](super::Lock) by implementing [`LockStore`] and
/// returning itself from [`locks`](Self::locks).
pub trait Store: Send + Sync + 'static {
    /// The value of a key that hasn't expired.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read. A missing or expired key isn't an error. It's `None`.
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
    /// the key has no value, and return the result. By default, it tries `increment` and then
    /// `add`, and tries both again if another caller changed the key in between.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written, when the value isn't an integer, or on overflow.
    fn increment_or_add(&self, key: &str, by: i64, ttl: Duration) -> impl Future<Output = Result<i64>> + Send {
        async move {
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
                format!("the cached value of `{key}` kept changing while it was incremented"),
            ))
        }
    }

    /// Give a value that hasn't expired a new expiry, `ttl` from now, and say whether it had one.
    /// By default, `touch` reads the value and stores it again. A store can override `touch` to do
    /// it in one step.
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

    /// Count hits for [rate limiting](crate::rate_limiter) atomically: add `by` to the count at
    /// `key`, or start a count of `by` that lasts for `decay` when the key has none. Returns the
    /// count and how long until it starts over. A negative `by` takes hits away.
    ///
    /// By default, `hit` counts with [`increment_or_add`](Self::increment_or_add), and keeps when
    /// the count starts over in a second key, `key` followed by `:timer`. A store that knows a
    /// key's expiry overrides `hit` and [`hits`](Self::hits) to keep one key, in one step.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written, when the value isn't an integer, or on overflow.
    fn hit(&self, key: &str, by: i64, decay: Duration) -> impl Future<Output = Result<Hits>> + Send {
        async move {
            let timer = timer_key(key);
            let count = self.increment_or_add(key, by, decay).await?;
            if count == by {
                let resets_at = milliseconds_after(decay);
                self.put(&timer, resets_at.to_string(), decay).await?;
                return Ok(Hits::new(count, decay));
            }

            // A hit that raced the first one may find no timer yet, so it adds one for the full decay...
            let resets_at = match self.get(&timer).await? {
                Some(resets_at) => resets_at,
                None => {
                    let resets_at = milliseconds_after(decay).to_string();
                    self.add(&timer, resets_at.clone(), decay).await?;
                    resets_at
                }
            };

            Ok(Hits::new(count, resets_in(&resets_at)))
        }
    }

    /// The hits counted at `key` by [`hit`](Self::hit), unless their count has started over.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read, or when the value isn't an integer.
    fn hits(&self, key: &str) -> impl Future<Output = Result<Option<Hits>>> + Send {
        async move {
            let mut values = self.many(&[key.to_owned(), timer_key(key)]).await?.into_iter();
            let (Some(count), resets_at) = (values.next().flatten(), values.next().flatten()) else {
                return Ok(None);
            };
            let resets_in = resets_at.as_deref().map_or(Duration::ZERO, resets_in);

            Ok(Some(Hits::new(parse_integer(key, &count)?, resets_in)))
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

    /// The store's locks. A store that implements [`LockStore`] returns `Some(self)`. The default
    /// returns `None`, and locking the store is then an error.
    ///
    /// ```
    /// # use std::time::Duration;
    /// use laravel::cache::{LockStore, Store};
    ///
    /// struct MemcachedStore { /* a client */ }
    ///
    /// impl Store for MemcachedStore {
    ///     fn locks(&self) -> Option<&impl LockStore> {
    ///         Some(self)
    ///     }
    ///     // ...
    /// #   async fn get(&self, key: &str) -> laravel::Result<Option<String>> { Ok(None) }
    /// #   async fn put(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<()> { Ok(()) }
    /// #   async fn add(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<bool> { Ok(true) }
    /// #   async fn increment(&self, key: &str, by: i64) -> laravel::Result<Option<i64>> { Ok(None) }
    /// #   async fn forget(&self, key: &str) -> laravel::Result<bool> { Ok(false) }
    /// #   async fn flush(&self) -> laravel::Result<()> { Ok(()) }
    /// }
    ///
    /// impl LockStore for MemcachedStore {
    ///     // ...
    /// #   async fn acquire_lock(&self, name: &str, owner: &str, ttl: Duration) -> laravel::Result<bool> { Ok(true) }
    /// #   async fn release_lock(&self, name: &str, owner: &str) -> laravel::Result<bool> { Ok(true) }
    /// #   async fn force_release_lock(&self, name: &str) -> laravel::Result<()> { Ok(()) }
    /// #   async fn refresh_lock(&self, name: &str, owner: &str, ttl: Duration) -> laravel::Result<bool> { Ok(true) }
    /// #   async fn lock_owner(&self, name: &str) -> laravel::Result<Option<String>> { Ok(None) }
    /// }
    /// ```
    fn locks(&self) -> Option<&impl LockStore> {
        None::<&NoLocks>
    }
}

/// A [`Store`]'s [locks](super::Lock). A store that implements this trait returns itself from
/// [`Store::locks`].
///
/// Lock names arrive with the cache prefix already applied. An owner is a random token that
/// identifies one [`Lock`](super::Lock).
pub trait LockStore: Send + Sync + 'static {
    /// Take a lock for `owner` until `ttl` passes, unless anyone holds it, and say whether it was taken.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn acquire_lock(&self, name: &str, owner: &str, ttl: Duration) -> impl Future<Output = Result<bool>> + Send;

    /// Release a lock `owner` holds, and say whether it did.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn release_lock(&self, name: &str, owner: &str) -> impl Future<Output = Result<bool>> + Send;

    /// Release a lock whoever holds it.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn force_release_lock(&self, name: &str) -> impl Future<Output = Result<()>> + Send;

    /// Extend a lock `owner` holds, that hasn't expired, to `ttl` from now, and say whether it did.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    fn refresh_lock(&self, name: &str, owner: &str, ttl: Duration) -> impl Future<Output = Result<bool>> + Send;

    /// The owner of a lock that's held and hasn't expired.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read.
    fn lock_owner(&self, name: &str) -> impl Future<Output = Result<Option<String>>> + Send;
}

/// The locks of a store without locks, which [`Store::locks`] never returns.
enum NoLocks {}

impl LockStore for NoLocks {
    async fn acquire_lock(&self, _name: &str, _owner: &str, _ttl: Duration) -> Result<bool> {
        match *self {}
    }

    async fn release_lock(&self, _name: &str, _owner: &str) -> Result<bool> {
        match *self {}
    }

    async fn force_release_lock(&self, _name: &str) -> Result<()> {
        match *self {}
    }

    async fn refresh_lock(&self, _name: &str, _owner: &str, _ttl: Duration) -> Result<bool> {
        match *self {}
    }

    async fn lock_owner(&self, _name: &str) -> Result<Option<String>> {
        match *self {}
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

    async fn hit(&self, key: &str, by: i64, decay: Duration) -> Result<Hits> {
        self.as_ref().hit(key, by, decay).await
    }

    async fn hits(&self, key: &str) -> Result<Option<Hits>> {
        self.as_ref().hits(key).await
    }

    async fn prune(&self) -> Result<()> {
        self.as_ref().prune().await
    }

    fn locks(&self) -> Option<&impl LockStore> {
        self.as_ref().locks()
    }
}

impl<S: LockStore> LockStore for Arc<S> {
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

/// Keeps nothing, so every read misses. `DiscardStore` is the `discard` driver. Acquiring or releasing
/// one of its locks always succeeds, so its locks exclude nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct DiscardStore;

impl Store for DiscardStore {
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

    async fn hit(&self, _key: &str, by: i64, decay: Duration) -> Result<Hits> {
        Ok(Hits::new(by, decay))
    }

    async fn hits(&self, _key: &str) -> Result<Option<Hits>> {
        Ok(None)
    }

    fn locks(&self) -> Option<&impl LockStore> {
        Some(self)
    }
}

impl LockStore for DiscardStore {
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
    Error::msg(500, "this cache store doesn't support locks")
}

pub(super) fn add_to_integer(key: &str, value: &str, by: i64) -> Result<i64> {
    parse_integer(key, value)?
        .checked_add(by)
        .ok_or_else(|| Error::msg(500, format!("incrementing the cached value of `{key}` overflows")))
}

pub(super) fn parse_integer(key: &str, value: &str) -> Result<i64> {
    value
        .parse::<i64>()
        .map_err(|_| Error::msg(500, format!("the cached value of `{key}` isn't an integer")))
}

/// The key where the default [`Store::hit`] keeps when a count starts over, in Unix milliseconds.
pub(super) fn timer_key(key: &str) -> String {
    format!("{key}:timer")
}

fn milliseconds_after(duration: Duration) -> i64 {
    let Some(later) = crate::clock::system_now().checked_add(duration) else {
        return i64::MAX;
    };
    let since_epoch = later.duration_since(UNIX_EPOCH).unwrap_or_default();

    i64::try_from(since_epoch.as_millis()).unwrap_or(i64::MAX)
}

fn resets_in(resets_at: &str) -> Duration {
    let now = milliseconds_after(Duration::ZERO);
    let left = resets_at.parse::<i64>().unwrap_or(now).saturating_sub(now);

    Duration::from_millis(u64::try_from(left).unwrap_or(0))
}

/// The hits a [`Store`] has counted at a key for [rate limiting](crate::rate_limiter): how many,
/// and how long until the count starts over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hits {
    /// The hits counted, including the one just counted.
    pub count: u64,
    /// How long until the count starts over.
    pub resets_in: Duration,
}

impl Hits {
    /// Hits as a store counted them. A negative count is none.
    #[must_use]
    pub fn new(count: i64, resets_in: Duration) -> Self {
        Self {
            count: u64::try_from(count).unwrap_or(0),
            resets_in,
        }
    }
}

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
    fn hit<'a>(&'a self, key: &'a str, by: i64, decay: Duration) -> BoxFuture<'a, Result<Hits>>;
    fn hits<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Hits>>>;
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

    fn hit<'a>(&'a self, key: &'a str, by: i64, decay: Duration) -> BoxFuture<'a, Result<Hits>> {
        Box::pin(Store::hit(self, key, by, decay))
    }

    fn hits<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Hits>>> {
        Box::pin(Store::hits(self, key))
    }

    fn prune(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(Store::prune(self))
    }

    fn acquire_lock<'a>(&'a self, name: &'a str, owner: &'a str, ttl: Duration) -> BoxFuture<'a, Result<bool>> {
        match self.locks() {
            Some(locks) => Box::pin(locks.acquire_lock(name, owner, ttl)),
            None => Box::pin(async { Err(locks_unsupported()) }),
        }
    }

    fn release_lock<'a>(&'a self, name: &'a str, owner: &'a str) -> BoxFuture<'a, Result<bool>> {
        match self.locks() {
            Some(locks) => Box::pin(locks.release_lock(name, owner)),
            None => Box::pin(async { Err(locks_unsupported()) }),
        }
    }

    fn force_release_lock<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<()>> {
        match self.locks() {
            Some(locks) => Box::pin(locks.force_release_lock(name)),
            None => Box::pin(async { Err(locks_unsupported()) }),
        }
    }

    fn refresh_lock<'a>(&'a self, name: &'a str, owner: &'a str, ttl: Duration) -> BoxFuture<'a, Result<bool>> {
        match self.locks() {
            Some(locks) => Box::pin(locks.refresh_lock(name, owner, ttl)),
            None => Box::pin(async { Err(locks_unsupported()) }),
        }
    }

    fn lock_owner<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<String>>> {
        match self.locks() {
            Some(locks) => Box::pin(locks.lock_owner(name)),
            None => Box::pin(async { Err(locks_unsupported()) }),
        }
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
