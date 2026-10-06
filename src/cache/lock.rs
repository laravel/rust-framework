//! Atomic locks.

use std::time::{Duration, Instant};

use super::Cache;
use crate::error::Result;

/// How long [`Lock::block`] waits between attempts.
const RETRY_AFTER: Duration = Duration::from_millis(250);

/// A lock held in a cache store, so processes sharing the store take turns:
/// PHP Laravel's `Cache::lock`. See [`laravel::cache::lock`](super::lock).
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
    pub(super) fn new(cache: Cache, name: &str, ttl: Duration, owner: Option<&str>) -> Self {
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
            ttl: (!ttl.is_zero()).then_some(ttl),
        }
    }

    /// Acquire the lock, unless another owner holds it. Returns whether it did.
    ///
    /// # Errors
    ///
    /// Fails when the store can't be written.
    pub async fn get(&self) -> Result<bool> {
        self.cache.store.acquire_lock(&self.name, &self.owner, self.ttl).await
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
        if !self.get().await? {
            return Ok(None);
        }

        let result = task().await;
        self.release().await?;
        result.map(Some)
    }

    /// Wait for the lock, for up to `wait`, trying every 250 milliseconds.
    ///
    /// # Errors
    ///
    /// Fails with [`LockTimeout`] when the lock isn't acquired in time,
    /// or when the store can't be written.
    pub async fn block(&self, wait: Duration) -> Result<()> {
        // The system's clock rather than the application's, which tests may
        // have stopped.
        let deadline = Instant::now() + wait;

        while !self.get().await? {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(LockTimeout {
                    name: self.name.clone(),
                }
                .into());
            }
            tokio::time::sleep(left.min(RETRY_AFTER)).await;
        }

        Ok(())
    }

    /// Release the lock, when this owner holds it. Returns whether it did.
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
    /// whether it does.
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

/// The error for a lock that [`Lock::block`] didn't acquire in time.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("The cache lock `{name}` wasn't acquired in time")]
pub struct LockTimeout {
    name: String,
}
