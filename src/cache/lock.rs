//! Atomic locks.

use std::time::{Duration, Instant};

use super::Cache;
use crate::context::Context;
use crate::error::Result;

/// How long [`Lock::block`] waits between attempts.
const RETRY_AFTER: Duration = Duration::from_millis(250);

/// A lock held in a cache store, so processes sharing the store take turns:
/// PHP Laravel's `Cache::lock`. See [`laravel::cache::lock`](super::lock).
///
/// [`acquire`](Lock::acquire) and [`block`](Lock::block) return a
/// [`LockGuard`], which releases the lock when it's dropped, so an early
/// return or `?` can't leave it held. [`run`](Lock::run) holds it for a task.
///
/// Each lock has an owner, a random token, so only the lock that acquired
/// it releases it. A lock from [`restore_lock`](super::restore_lock) has the
/// owner it's given, so another process, such as a queued job, can release it.
#[derive(Debug, Clone)]
pub struct Lock {
    cache: Cache,
    name: String,
    owner: String,
    ttl: Option<Duration>,
}

impl Lock {
    pub(super) fn new(cache: Cache, name: &str, ttl: Option<Duration>, owner: Option<&str>) -> Self {
        let owner = match owner {
            Some(owner) => owner.to_owned(),
            None => match crate::session::random_string(16) {
                Ok(owner) => owner,
                Err(error) => panic!("the operating system can't provide random bytes for a lock's owner: {error}"),
            },
        };

        Self {
            cache,
            name: name.to_owned(),
            owner,
            ttl,
        }
    }

    /// Acquire the lock, unless another owner holds it: a guard that
    /// releases it when it's dropped, or `None`.
    ///
    /// ```no_run
    /// # use std::time::Duration;
    /// # async fn example() -> laravel::Result<()> {
    /// if let Some(_guard) = laravel::cache::lock("reports", Duration::from_secs(10)).acquire().await? {
    ///     // Released when `_guard` is dropped, at the end of this block.
    /// }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    pub async fn acquire(&self) -> Result<Option<LockGuard>> {
        let acquired = self.cache.store.acquire_lock(&self.name, &self.owner, self.ttl).await?;

        Ok(acquired.then(|| LockGuard {
            lock: self.clone(),
            held: true,
        }))
    }

    /// Acquire the lock, run `task` and release the lock: `None` when
    /// another owner holds it, so `task` didn't run.
    ///
    /// ```no_run
    /// # use std::time::Duration;
    /// # async fn example() -> laravel::Result<()> {
    /// let processed = laravel::cache::lock("processing", Duration::from_secs(10))
    ///     .run(|| async {
    ///         // ...
    ///         Ok(())
    ///     })
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written, or with `task`'s error, once
    /// the lock is released.
    pub async fn run<T, F, Fut>(&self, task: F) -> Result<Option<T>>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let Some(guard) = self.acquire().await? else {
            return Ok(None);
        };

        let result = task().await;
        guard.release().await?;
        result.map(Some)
    }

    /// Wait for the lock, for up to `wait`, trying every 250 milliseconds:
    /// a guard that releases it when it's dropped.
    ///
    /// # Errors
    ///
    /// Fails with [`LockTimeout`] when the lock isn't acquired in time,
    /// or when the store can't be written.
    pub async fn block(&self, wait: Duration) -> Result<LockGuard> {
        // The system's clock rather than the application's, which tests may
        // have stopped.
        let deadline = Instant::now() + wait;

        loop {
            if let Some(guard) = self.acquire().await? {
                return Ok(guard);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(LockTimeout {
                    name: self.name.clone(),
                }
                .into());
            }
            tokio::time::sleep(left.min(RETRY_AFTER)).await;
        }
    }

    /// Release the lock, when this owner holds it. Returns whether it did.
    /// For a [restored](super::restore_lock) lock; one this process
    /// acquired is released by its [`LockGuard`].
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    pub async fn release(&self) -> Result<bool> {
        self.cache.store.release_lock(&self.name, &self.owner).await
    }

    /// Release the lock, whoever holds it.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    pub async fn force_release(&self) -> Result<()> {
        self.cache.store.force_release_lock(&self.name).await
    }

    /// Restart the lock's time to live, when this owner holds it. Returns
    /// whether it does. A restored lock has no time to live, so refreshing
    /// one keeps it until it's released.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    pub async fn refresh(&self) -> Result<bool> {
        self.cache.store.refresh_lock(&self.name, &self.owner, self.ttl).await
    }

    /// Whether this owner holds the lock.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be read.
    pub async fn is_owned(&self) -> Result<bool> {
        Ok(self.cache.store.lock_owner(&self.name).await?.as_deref() == Some(self.owner.as_str()))
    }

    /// The lock's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The lock's owner, to [restore](super::restore_lock) it elsewhere.
    pub fn owner(&self) -> &str {
        &self.owner
    }
}

/// A held [`Lock`], released when it's dropped.
///
/// Dropping releases the lock in a background task, so prefer awaiting
/// [`release`](LockGuard::release), which reports a failure; a release on
/// drop that fails is [reported](crate::report), and the lock expires with
/// its time to live. To hand the lock to another process instead, such as a
/// queued job that [restores](super::restore_lock) it, [`keep`](LockGuard::keep) it.
#[derive(Debug)]
#[must_use = "the lock is released as soon as its guard is dropped"]
pub struct LockGuard {
    lock: Lock,
    /// Whether dropping the guard releases the lock.
    held: bool,
}

impl LockGuard {
    /// Release the lock. Returns whether this owner still held it.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    pub async fn release(mut self) -> Result<bool> {
        self.held = false;
        self.lock.release().await
    }

    /// Keep holding the lock after the guard is gone, until it's released
    /// elsewhere or expires.
    pub fn keep(mut self) -> Lock {
        self.held = false;
        self.lock.clone()
    }

    /// Restart the lock's time to live. Returns whether this owner still holds it.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    pub async fn refresh(&self) -> Result<bool> {
        self.lock.refresh().await
    }

    /// The lock's owner, to [restore](super::restore_lock) it elsewhere.
    pub fn owner(&self) -> &str {
        self.lock.owner()
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        // Without a runtime there's nothing to release it with: it expires.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if !self.held {
            return;
        }

        let lock = self.lock.clone();
        let release = async move {
            if let Err(error) = lock.release().await {
                crate::report(error);
            }
        };
        match Context::current() {
            Some(context) => runtime.spawn(context.scope(release)),
            None => runtime.spawn(release),
        };
    }
}

/// The error for a lock that [`Lock::block`] didn't acquire in time.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("The cache lock `{name}` wasn't acquired in time")]
pub struct LockTimeout {
    name: String,
}
