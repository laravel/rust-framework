//! The `redis` store.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use ::redis::FromRedisValue;
use ::redis::Script;
use ::redis::aio::ConnectionManager;

use super::parse_integer;
use super::store::{Hits, NotAnInteger, Overflow, Store};
use crate::config::cache::RedisCache;
use crate::error::{Error, Result};
use crate::redis::{Connections, Lazy, read};

macro_rules! command {
    ($name:literal $(, $arg:expr)* $(,)?) => {{
        #[allow(unused_mut)]
        let mut command = ::redis::cmd($name);
        $(command.arg($arg);)*
        command
    }};
}

/// `GET` then `DEL` when the owner still holds the lock.
static RELEASE: LazyLock<Script> = LazyLock::new(|| {
    Script::new("if redis.call('GET', KEYS[1]) == ARGV[1] then return redis.call('DEL', KEYS[1]) else return 0 end")
});

/// `GET` then `PEXPIRE` when the owner still holds the lock.
static REFRESH: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        "if redis.call('GET', KEYS[1]) == ARGV[1] then return redis.call('PEXPIRE', KEYS[1], ARGV[2]) else return 0 end",
    )
});

/// `GET` then `PERSIST` when the owner still holds the lock.
static PERSIST: LazyLock<Script> = LazyLock::new(|| {
    Script::new("if redis.call('GET', KEYS[1]) == ARGV[1] then return redis.call('PERSIST', KEYS[1]) else return 0 end")
});

/// One `INCR`, then `PEXPIRE` when the key has no TTL, then the count and `PTTL`.
static HIT: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        "local n = redis.call('INCR', KEYS[1]) if redis.call('PTTL', KEYS[1]) < 0 then redis.call('PEXPIRE', KEYS[1], ARGV[1]) end return {n, redis.call('PTTL', KEYS[1])}",
    )
});

/// Values on one connection, locks on another. `flush` runs `FLUSHDB` on the
/// value connection only. The same database for both deletes locks too.
pub(crate) struct RedisStore {
    values: Arc<Lazy>,
    locks: Arc<Lazy>,
    prefix: String,
}

impl RedisStore {
    pub(crate) fn new(prefix: &str, redis: &RedisCache, connections: &Connections) -> Self {
        Self {
            values: connections.required(&redis.connection, "REDIS_CACHE_CONNECTION"),
            locks: connections.required(&redis.lock_connection, "REDIS_CACHE_LOCK_CONNECTION"),
            prefix: prefix.to_owned(),
        }
    }

    fn value_key(&self, key: &str) -> String {
        value_key(&self.prefix, key)
    }

    fn lock_key(&self, name: &str) -> String {
        lock_key(&self.prefix, name)
    }
}

impl Store for RedisStore {
    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        let values = Arc::clone(&self.values);
        let key = self.value_key(key);

        read(move || {
            let values = Arc::clone(&values);
            let key = key.clone();
            async move {
                let mut connection = values.manager().await?;
                query(&mut connection, command!("GET", key)).await
            }
        })
        .await
    }

    async fn many(&self, keys: &[&str]) -> Result<Vec<Option<Vec<u8>>>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }

        let values = Arc::clone(&self.values);
        let keys: Vec<String> = keys.iter().map(|key| self.value_key(key)).collect();

        read(move || {
            let values = Arc::clone(&values);
            let keys = keys.clone();
            async move {
                let mut connection = values.manager().await?;
                query(&mut connection, command!("MGET", keys)).await
            }
        })
        .await
    }

    async fn put(&self, key: &str, value: Vec<u8>, ttl: Duration) -> Result<bool> {
        let mut connection = self.values.manager().await?;
        query::<()>(
            &mut connection,
            set_command(&self.value_key(key), &value, Some(ttl), false),
        )
        .await?;
        Ok(true)
    }

    async fn put_many(&self, values: Vec<(String, Vec<u8>)>, ttl: Duration) -> Result<bool> {
        if values.is_empty() {
            return Ok(true);
        }

        let mut connection = self.values.manager().await?;
        let mut pipe = ::redis::pipe();
        pipe.atomic();
        let millis = px_millis(ttl);

        for (key, value) in &values {
            pipe.cmd("SET").arg(self.value_key(key)).arg(value.as_slice());
            if let Some(millis) = millis {
                pipe.arg("PX").arg(millis);
            }
        }

        pipe.query_async::<Vec<()>>(&mut connection).await?;
        Ok(true)
    }

    async fn forever(&self, key: &str, value: Vec<u8>) -> Result<bool> {
        let mut connection = self.values.manager().await?;
        query::<()>(&mut connection, set_command(&self.value_key(key), &value, None, false)).await?;
        Ok(true)
    }

    async fn add(&self, key: &str, value: Vec<u8>, ttl: Option<Duration>) -> Result<bool> {
        let mut connection = self.values.manager().await?;
        query(&mut connection, set_command(&self.value_key(key), &value, ttl, true)).await
    }

    async fn increment(&self, key: &str, by: i64) -> Result<i64> {
        let mut connection = self.values.manager().await?;
        let redis_key = self.value_key(key);

        command!("INCRBY", redis_key, by)
            .query_async(&mut connection)
            .await
            .map_err(|error| counter_error(key, error))
    }

    async fn touch(&self, key: &str, ttl: Duration) -> Result<bool> {
        let mut connection = self.values.manager().await?;
        let key = self.value_key(key);

        match px_millis(ttl) {
            Some(millis) => query(&mut connection, command!("PEXPIRE", key, millis, "XX")).await,
            None => {
                let exists = query::<bool>(&mut connection, command!("EXISTS", &key)).await?;
                if exists {
                    query::<bool>(&mut connection, command!("PERSIST", key)).await?;
                }
                Ok(exists)
            }
        }
    }

    async fn forget(&self, key: &str) -> Result<bool> {
        let mut connection = self.values.manager().await?;
        query(&mut connection, command!("DEL", self.value_key(key))).await
    }

    async fn flush(&self) -> Result<bool> {
        let mut connection = self.values.manager().await?;
        query::<()>(&mut connection, command!("FLUSHDB")).await?;
        Ok(true)
    }

    async fn pull(&self, key: &str) -> Result<Option<Vec<u8>>> {
        let mut connection = self.values.manager().await?;
        query(&mut connection, command!("GETDEL", self.value_key(key))).await
    }

    async fn acquire_lock(&self, name: &str, owner: &str, ttl: Option<Duration>) -> Result<bool> {
        let mut connection = self.locks.manager().await?;
        query(
            &mut connection,
            set_command(&self.lock_key(name), owner.as_bytes(), ttl, true),
        )
        .await
    }

    async fn release_lock(&self, name: &str, owner: &str) -> Result<bool> {
        let mut connection = self.locks.manager().await?;
        let mut call = RELEASE.key(self.lock_key(name));
        call.arg(owner);
        call.invoke_async(&mut connection).await.map_err(Error::from)
    }

    async fn force_release_lock(&self, name: &str) -> Result<()> {
        let mut connection = self.locks.manager().await?;
        query::<()>(&mut connection, command!("DEL", self.lock_key(name))).await
    }

    async fn refresh_lock(&self, name: &str, owner: &str, ttl: Option<Duration>) -> Result<bool> {
        let mut connection = self.locks.manager().await?;
        let key = self.lock_key(name);

        match ttl.and_then(px_millis) {
            Some(millis) => {
                let mut call = REFRESH.key(key);
                call.arg(owner).arg(millis);
                call.invoke_async(&mut connection).await.map_err(Error::from)
            }
            None => {
                let mut call = PERSIST.key(key);
                call.arg(owner);
                call.invoke_async(&mut connection).await.map_err(Error::from)
            }
        }
    }

    async fn lock_owner(&self, name: &str) -> Result<Option<String>> {
        let locks = Arc::clone(&self.locks);
        let key = self.lock_key(name);

        read(move || {
            let locks = Arc::clone(&locks);
            let key = key.clone();
            async move {
                let mut connection = locks.manager().await?;
                query(&mut connection, command!("GET", key)).await
            }
        })
        .await
    }

    async fn hit(&self, key: &str, window: Duration) -> Result<Hits> {
        let mut connection = self.values.manager().await?;
        let mut call = HIT.key(self.value_key(key));
        call.arg(px_millis(window).unwrap_or(i64::MAX as u64));

        let (count, pttl) = call
            .invoke_async::<(i64, i64)>(&mut connection)
            .await
            .map_err(|error| counter_error(key, error))?;
        let count = u64::try_from(count).map_err(|_| NotAnInteger::new(key))?;

        Ok(Hits {
            count,
            resets_in: resets_in(pttl),
        })
    }

    async fn hits(&self, key: &str) -> Result<Option<Hits>> {
        let values = Arc::clone(&self.values);
        let redis_key = self.value_key(key);
        let key = key.to_owned();

        read(move || {
            let values = Arc::clone(&values);
            let redis_key = redis_key.clone();
            let key = key.clone();
            async move {
                let mut connection = values.manager().await?;
                let mut pipe = ::redis::pipe();
                pipe.cmd("GET").arg(&redis_key).cmd("PTTL").arg(&redis_key);
                let (value, pttl): (Option<Vec<u8>>, i64) = pipe.query_async(&mut connection).await?;

                let Some(value) = value else {
                    return Ok(None);
                };
                if pttl == -2 {
                    return Ok(None);
                }

                Ok(Some(Hits {
                    count: parse_integer(&value).ok_or_else(|| NotAnInteger::new(&key))?,
                    resets_in: resets_in(pttl),
                }))
            }
        })
        .await
    }
}

fn value_key(prefix: &str, key: &str) -> String {
    format!("{prefix}{key}")
}

fn lock_key(prefix: &str, name: &str) -> String {
    format!("{prefix}lock:{name}")
}

/// Milliseconds for `PX` and `PEXPIRE`, rounded up, at least 1.
/// `None` when the count doesn't fit in Redis's signed 64-bit milliseconds,
/// which is kept with no expiry.
fn px_millis(ttl: Duration) -> Option<u64> {
    let millis = ttl.as_nanos().div_ceil(1_000_000).max(1);
    let millis = u64::try_from(millis).ok()?;
    i64::try_from(millis).ok()?;
    Some(millis)
}

fn set_command(key: &str, value: &[u8], ttl: Option<Duration>, nx: bool) -> ::redis::Cmd {
    let mut command = ::redis::cmd("SET");
    command.arg(key).arg(value);
    if nx {
        command.arg("NX");
    }
    if let Some(ttl) = ttl
        && let Some(millis) = px_millis(ttl)
    {
        command.arg("PX").arg(millis);
    }
    command
}

fn resets_in(pttl: i64) -> Duration {
    if pttl < 0 {
        Duration::MAX
    } else {
        Duration::from_millis(u64::try_from(pttl).unwrap_or(0))
    }
}

/// `INCRBY` and the hit script report these two server messages on Valkey and Redis 7.
pub(crate) fn counter_error(key: &str, error: ::redis::RedisError) -> Error {
    let detail = error.detail().unwrap_or("");

    if detail.contains("value is not an integer or out of range") {
        return NotAnInteger::new(key).into();
    }
    if detail.contains("increment or decrement would overflow") {
        return Overflow::new(key).into();
    }

    error.into()
}

async fn query<T: FromRedisValue>(connection: &mut ConnectionManager, command: ::redis::Cmd) -> Result<T> {
    command.query_async(connection).await.map_err(Error::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_keep_the_cache_prefix_and_locks_have_their_own() {
        assert_eq!(value_key("laravel-cache-", "greeting"), "laravel-cache-greeting");
        assert_eq!(lock_key("laravel-cache-", "report"), "laravel-cache-lock:report");
    }

    #[test]
    fn ttls_round_up_to_a_millisecond_and_huge_ones_have_no_expiry() {
        assert_eq!(px_millis(Duration::from_nanos(1)), Some(1));
        assert_eq!(px_millis(Duration::from_micros(500)), Some(1));
        assert_eq!(px_millis(Duration::from_millis(1500)), Some(1500));
        assert_eq!(px_millis(Duration::MAX), None);
    }

    #[test]
    fn integer_errors_name_the_key() {
        let not_integer = counter_error("visits", server_error("ERR value is not an integer or out of range"));
        let overflow = counter_error("visits", server_error("ERR increment or decrement would overflow"));
        let other = counter_error("visits", server_error("ERR unknown command"));

        assert!(not_integer.is::<NotAnInteger>());
        assert!(not_integer.to_string().contains("visits"));
        assert!(overflow.is::<Overflow>());
        assert!(!other.is::<NotAnInteger>());
        assert!(other.is::<::redis::RedisError>());
    }

    fn server_error(line: &str) -> ::redis::RedisError {
        let bytes = format!("-{line}\r\n").into_bytes();
        ::redis::parse_redis_value(&bytes).unwrap().extract_error().unwrap_err()
    }
}
