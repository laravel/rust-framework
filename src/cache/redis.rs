use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures_util::future::try_join_all;

use super::store::{Hits, LockStore, Store, parse_integer};
use crate::config::cache::RedisStore as RedisStoreConfig;
use crate::error::Result;
use crate::redis::client::{ExistenceCheck, Script, SetExpiry, SetOptions};
use crate::redis::{Commands, Connection, RedisManager, milliseconds};

pub(super) struct RedisStore {
    redis: Arc<RedisManager>,
    connection: String,
    lock_connection: String,
}

static INCREMENT: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r"if redis.call('exists', KEYS[1]) == 1 then return redis.call('incrby', KEYS[1], ARGV[1]) end
        return false",
    )
});

static INCREMENT_OR_ADD: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r"redis.call('set', KEYS[1], 0, 'NX', 'PX', ARGV[2])
        return redis.call('incrby', KEYS[1], ARGV[1])",
    )
});

static HIT: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r"redis.call('set', KEYS[1], 0, 'NX', 'PX', ARGV[2])
        local count = redis.call('incrby', KEYS[1], ARGV[1])
        return {count, redis.call('pttl', KEYS[1])}",
    )
});

static HITS: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r"local count = redis.call('get', KEYS[1])
        if not count then return false end
        return {count, redis.call('pttl', KEYS[1])}",
    )
});

static RELEASE_LOCK: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r"if redis.call('get', KEYS[1]) == ARGV[1] then return redis.call('del', KEYS[1]) end
        return 0",
    )
});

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

// `PTTL` is negative for a key without an expiry...
fn expires_in(milliseconds: i64) -> Duration {
    u64::try_from(milliseconds).map_or(Duration::MAX, Duration::from_millis)
}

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

    async fn hit(&self, key: &str, by: i64, decay: Duration) -> Result<Hits> {
        let mut connection = self.connection()?;
        let (count, expires): (i64, i64) = HIT
            .key(key)
            .arg(by)
            .arg(milliseconds(decay))
            .invoke_async(&mut connection)
            .await?;

        Ok(Hits::new(count, expires_in(expires)))
    }

    async fn hits(&self, key: &str) -> Result<Option<Hits>> {
        let mut connection = self.connection()?;
        let hits: Option<(String, i64)> = HITS.key(key).invoke_async(&mut connection).await?;
        let Some((count, expires)) = hits else {
            return Ok(None);
        };

        Ok(Some(Hits::new(parse_integer(key, &count)?, expires_in(expires))))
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
        let connection = self.connection()?;
        let ttl = milliseconds(ttl);
        try_join_all(values.into_iter().map(|(key, value)| {
            let mut connection = connection.clone();
            async move { connection.pset_ex(key, value, ttl).await }
        }))
        .await?;

        Ok(())
    }

    fn locks(&self) -> Option<&impl LockStore> {
        Some(self)
    }
}

impl LockStore for RedisStore {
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
