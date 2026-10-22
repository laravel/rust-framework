//! The `redis` driver: values and locks in Redis, through the application's Redis connections.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures_util::future::try_join_all;

use super::store::Store;
use crate::config::cache::RedisStore as RedisStoreConfig;
use crate::error::Result;
use crate::redis::client::{ExistenceCheck, Script, SetExpiry, SetOptions};
use crate::redis::{Commands, Connection, RedisManager, milliseconds};

/// Keeps values on one Redis connection and locks on another, each a string key that Redis expires.
///
/// The store looks up its connections for each operation, so replaced definitions apply.
pub(super) struct RedisStore {
    redis: Arc<RedisManager>,
    connection: String,
    lock_connection: String,
}

/// Adds to an integer only when the key exists, keeping its expiry.
static INCREMENT: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r"if redis.call('exists', KEYS[1]) == 1 then return redis.call('incrby', KEYS[1], ARGV[1]) end
        return false",
    )
});

/// Adds to an integer, first storing zero for the lifetime when the key is missing.
static INCREMENT_OR_ADD: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r"redis.call('set', KEYS[1], 0, 'NX', 'PX', ARGV[2])
        return redis.call('incrby', KEYS[1], ARGV[1])",
    )
});

/// Deletes a lock only when its owner holds it.
static RELEASE_LOCK: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r"if redis.call('get', KEYS[1]) == ARGV[1] then return redis.call('del', KEYS[1]) end
        return 0",
    )
});

/// Gives a lock a new lifetime only when its owner holds it.
static REFRESH_LOCK: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r"if redis.call('get', KEYS[1]) == ARGV[1] then return redis.call('pexpire', KEYS[1], ARGV[2]) end
        return 0",
    )
});

impl RedisStore {
    pub(super) fn new(redis: Arc<RedisManager>, config: &RedisStoreConfig) -> Self {
        Self {
            redis,
            connection: config.connection.clone(),
            lock_connection: config.lock_connection.clone(),
        }
    }

    fn connection(&self) -> Result<Connection> {
        self.redis.connection(&self.connection)
    }

    fn lock_connection(&self) -> Result<Connection> {
        self.redis.connection(&self.lock_connection)
    }
}

/// `SET` options storing a value only when the key has none, for `ttl`.
fn only_new(ttl: Duration) -> SetOptions {
    SetOptions::default()
        .conditional_set(ExistenceCheck::NX)
        .with_expiration(SetExpiry::PX(milliseconds(ttl)))
}

impl Store for RedisStore {
    async fn get(&self, key: &str) -> Result<Option<String>> {
        Ok(self.connection()?.get(key).await?)
    }

    async fn put(&self, key: &str, value: String, ttl: Duration) -> Result<()> {
        Ok(self.connection()?.pset_ex(key, value, milliseconds(ttl)).await?)
    }

    async fn add(&self, key: &str, value: String, ttl: Duration) -> Result<bool> {
        let stored = self.connection()?.set_options(key, value, only_new(ttl)).await?;

        Ok(stored.is_some())
    }

    async fn increment(&self, key: &str, by: i64) -> Result<Option<i64>> {
        Ok(INCREMENT.key(key).arg(by).invoke_async(&mut self.connection()?).await?)
    }

    async fn forget(&self, key: &str) -> Result<bool> {
        Ok(self.connection()?.del(key).await? > 0)
    }

    async fn flush(&self) -> Result<()> {
        Ok(self.connection()?.flushdb().await?)
    }

    async fn increment_or_add(&self, key: &str, by: i64, ttl: Duration) -> Result<i64> {
        let mut connection = self.connection()?;

        Ok(INCREMENT_OR_ADD
            .key(key)
            .arg(by)
            .arg(milliseconds(ttl))
            .invoke_async(&mut connection)
            .await?)
    }

    async fn touch(&self, key: &str, ttl: Duration) -> Result<bool> {
        let ttl = i64::try_from(milliseconds(ttl)).unwrap_or(i64::MAX);

        Ok(self.connection()?.pexpire(key, ttl).await?)
    }

    async fn many(&self, keys: &[String]) -> Result<Vec<Option<String>>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }

        Ok(self.connection()?.mget(keys).await?)
    }

    async fn put_many(&self, values: Vec<(String, String)>, ttl: Duration) -> Result<()> {
        // Send the writes concurrently, so the shared connection pipelines them and a cluster routes each by its key...
        let connection = self.connection()?;
        let ttl = milliseconds(ttl);
        try_join_all(values.into_iter().map(|(key, value)| {
            let mut connection = connection.clone();
            async move { connection.pset_ex(key, value, ttl).await }
        }))
        .await?;

        Ok(())
    }

    async fn acquire_lock(&self, name: &str, owner: &str, ttl: Duration) -> Result<bool> {
        let acquired = self.lock_connection()?.set_options(name, owner, only_new(ttl)).await?;

        Ok(acquired.is_some())
    }

    async fn release_lock(&self, name: &str, owner: &str) -> Result<bool> {
        let mut connection = self.lock_connection()?;

        Ok(RELEASE_LOCK.key(name).arg(owner).invoke_async(&mut connection).await?)
    }

    async fn force_release_lock(&self, name: &str) -> Result<()> {
        self.lock_connection()?.del(name).await?;

        Ok(())
    }

    async fn refresh_lock(&self, name: &str, owner: &str, ttl: Duration) -> Result<bool> {
        let mut connection = self.lock_connection()?;

        Ok(REFRESH_LOCK
            .key(name)
            .arg(owner)
            .arg(milliseconds(ttl))
            .invoke_async(&mut connection)
            .await?)
    }

    async fn lock_owner(&self, name: &str) -> Result<Option<String>> {
        Ok(self.lock_connection()?.get(name).await?)
    }
}
