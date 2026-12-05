//! The `redis` driver: jobs in Redis, through the application's Redis connections.
//!
//! Each queue keeps its jobs under keys that share the queue's name as a hash tag, so a cluster
//! keeps them on one node:
//!
//! | Key | Type | Holds |
//! | --- | --- | --- |
//! | `queues:{name}` | List | The available jobs, in the order they became available |
//! | `queues:{name}:delayed` | Sorted set | The jobs waiting out a delay, scored by when they're due |
//! | `queues:{name}:reserved` | Sorted set | The reserved jobs, scored by when their reservations lapse |
//! | `queues:{name}:payloads` | Hash | Each job's payload |
//! | `queues:{name}:attempts` | Hash | How many times each job has been reserved |
//! | `queues:{name}:notify` | List | A token for each available job, which waiting workers block on |

use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, UNIX_EPOCH};

use super::{Driver, LEASE, QueueSizes, Reservation, ReservedJob};
use crate::config::queue::{RedisPayloadCodec, RedisQueue};
use crate::error::Result;
use crate::redis::client::Script;
use crate::redis::client::aio::MultiplexedConnection;
use crate::redis::{Commands, Connection, RedisManager};

const BULK_JOBS: usize = 1000;

const BLOCK_SLACK: Duration = Duration::from_secs(5);

const KEYS: &str = r"
local available, delayed, reserved = KEYS[1], KEYS[2], KEYS[3]
local payloads, attempts, notify = KEYS[4], KEYS[5], KEYS[6]
";

static PUSH: LazyLock<Script> = LazyLock::new(|| {
    script(
        r"
        local id = ARGV[1]
        redis.call('hset', payloads, id, ARGV[2])
        if ARGV[3] then
            redis.call('zadd', delayed, ARGV[3], id)
        else
            redis.call('rpush', available, id)
            redis.call('rpush', notify, 1)
        end
        ",
    )
});

static BULK: LazyLock<Script> = LazyLock::new(|| {
    script(
        r"
        for i = 1, #ARGV, 2 do
            redis.call('hset', payloads, ARGV[i], ARGV[i + 1])
            redis.call('rpush', available, ARGV[i])
            redis.call('rpush', notify, 1)
        end
        ",
    )
});

static SIZES: LazyLock<Script> = LazyLock::new(|| {
    script(
        r"
        local due = redis.call('zcount', delayed, '-inf', ARGV[1])
        local lapsed = redis.call('zcount', reserved, '-inf', ARGV[1])
        local first = redis.call('lindex', available, 0)
        return {
            redis.call('llen', available) + due + lapsed,
            redis.call('zcard', delayed) - due,
            redis.call('zcard', reserved) - lapsed,
            first and redis.call('hget', payloads, first) or false,
        }
        ",
    )
});

static RESERVE: LazyLock<Script> = LazyLock::new(|| {
    script(
        r"
        -- A hundred at a time, so a large delayed dispatch coming due doesn't block the server...
        local due = redis.call('zrangebyscore', delayed, '-inf', ARGV[1], 'limit', 0, 100)
        if #due > 0 then
            redis.call('zremrangebyrank', delayed, 0, #due - 1)
            for _, id in ipairs(due) do
                redis.call('rpush', available, id)
                redis.call('rpush', notify, 1)
            end
        end

        local id = redis.call('zrangebyscore', reserved, '-inf', ARGV[1], 'limit', 0, 1)[1]
        if id then
            if ARGV[3] == '0' and redis.call('llen', available) > redis.call('llen', notify) then
                redis.call('rpush', notify, 1)
            end
        else
            id = redis.call('lpop', available)
            if not id then
                redis.call('del', notify)
                return false
            end
            if ARGV[3] ~= '0' then
                redis.call('lpop', notify)
            end
        end

        redis.call('zadd', reserved, ARGV[2], id)
        return {id, redis.call('hincrby', attempts, id, 1), redis.call('hget', payloads, id)}
        ",
    )
});

const OWNED: &str = r"
if redis.call('hget', attempts, ARGV[1]) ~= ARGV[2] or not redis.call('zscore', reserved, ARGV[1]) then
    return 0
end
";

static RENEW: LazyLock<Script> = LazyLock::new(|| {
    owned_script(
        r"
        redis.call('zadd', reserved, ARGV[3], ARGV[1])
        return 1
        ",
    )
});

static DELETE: LazyLock<Script> = LazyLock::new(|| {
    owned_script(
        r"
        redis.call('zrem', reserved, ARGV[1])
        redis.call('hdel', payloads, ARGV[1])
        redis.call('hdel', attempts, ARGV[1])
        return 1
        ",
    )
});

static RELEASE: LazyLock<Script> = LazyLock::new(|| {
    owned_script(
        r"
        redis.call('zrem', reserved, ARGV[1])
        if ARGV[3] then
            redis.call('zadd', delayed, ARGV[3], ARGV[1])
        else
            redis.call('rpush', available, ARGV[1])
            redis.call('rpush', notify, 1)
        end
        return 1
        ",
    )
});

static CLEAR: LazyLock<Script> = LazyLock::new(|| {
    script(
        r"
        local count = redis.call('llen', available) + redis.call('zcard', delayed) + redis.call('zcard', reserved)
        redis.call('del', available, delayed, reserved, payloads, attempts, notify)
        return count
        ",
    )
});

fn script(body: &str) -> Script {
    Script::new(&format!("{KEYS}{body}"))
}

fn owned_script(body: &str) -> Script {
    Script::new(&format!("{KEYS}{OWNED}{body}"))
}

pub(crate) struct RedisDriver {
    redis: Arc<RedisManager>,
    connection: String,
    block_for: Option<Duration>,
    codec: Option<RedisPayloadCodec>,
    /// The dedicated connection for `BLPOP`. A wait takes it out and puts it back once Redis
    /// answers, so a wait that's dropped closes its connection instead of leaving it blocked.
    blocking: Mutex<Option<MultiplexedConnection>>,
}

impl RedisDriver {
    pub(crate) fn new(redis: Arc<RedisManager>, config: &RedisQueue) -> Self {
        Self {
            redis,
            connection: config.connection.clone(),
            block_for: config
                .block_for
                .map(Duration::from)
                .filter(|block_for| !block_for.is_zero()),
            codec: config.codec.clone(),
            blocking: Mutex::new(None),
        }
    }

    fn connection(&self) -> Result<Connection> {
        self.redis.connection(&self.connection)
    }

    fn encode(&self, payload: String) -> Result<Vec<u8>> {
        encode_payload(self.codec.as_ref(), payload)
    }

    fn decode(&self, bytes: Vec<u8>) -> Result<String> {
        decode_payload(self.codec.as_ref(), &self.connection, bytes)
    }

    async fn take(&self, connection: &Connection, queues: &[String], woken: Option<&str>) -> Result<Option<RedisJob>> {
        for queue in queues {
            let now = unix_millis();
            let pop_notify = u8::from(woken != Some(key(queue, ":notify").as_str()));
            let reserved: Option<(String, u32, Vec<u8>)> = RESERVE
                .key(&keys(queue))
                .arg(now)
                .arg(now.saturating_add(millis(LEASE)))
                .arg(pop_notify)
                .invoke_async(&mut connection.clone())
                .await?;

            if let Some((id, attempts, payload)) = reserved {
                return Ok(Some(RedisJob {
                    connection: connection.clone(),
                    queue: queue.clone(),
                    id,
                    attempts,
                    payload: self.decode(payload)?,
                }));
            }
        }

        Ok(None)
    }

    async fn wait(&self, queues: &[String], block_for: Duration) -> Result<Option<String>> {
        let taken = self.blocking.lock().unwrap_or_else(PoisonError::into_inner).take();
        let mut blocking = match taken {
            Some(blocking) => blocking,
            None => self.connection()?.dedicated().await?,
        };
        let notify: Vec<String> = queues.iter().map(|queue| key(queue, ":notify")).collect();

        let notified: Option<[String; 2]> =
            tokio::time::timeout(block_for + BLOCK_SLACK, blocking.blpop(notify, block_for.as_secs_f64()))
                .await
                .map_err(|_| {
                    crate::error::fail(format!(
                        "Redis connection `{}` didn't answer `BLPOP` in time",
                        self.connection
                    ))
                })??;
        *self.blocking.lock().unwrap_or_else(PoisonError::into_inner) = Some(blocking);

        Ok(notified.map(|[notify, _]| notify))
    }
}

impl Driver for RedisDriver {
    type Job = RedisJob;

    async fn push(&self, queue: &str, payload: String, delay: Duration) -> Result<()> {
        let payload = self.encode(payload)?;
        let mut push = PUSH.key(&keys(queue));
        push.arg(crate::str::uuid7().to_string()).arg(payload);
        if !delay.is_zero() {
            push.arg(unix_millis().saturating_add(millis(delay)));
        }
        let () = push.invoke_async(&mut self.connection()?).await?;

        Ok(())
    }

    async fn reserve(&self, queues: &[String]) -> Result<Option<RedisJob>> {
        if queues.is_empty() {
            return Ok(None);
        }
        let connection = self.connection()?;
        if let Some(job) = self.take(&connection, queues, None).await? {
            return Ok(Some(job));
        }

        let Some(block_for) = self.block_for else {
            return Ok(None);
        };
        let Some(notify) = self.wait(queues, block_for).await? else {
            return Ok(None);
        };

        let job = self.take(&connection, queues, Some(&notify)).await?;
        // A higher-priority queue won, so put the waited queue's token back...
        if job.as_ref().is_some_and(|job| key(&job.queue, ":notify") != notify) {
            let () = crate::redis::client::cmd("RPUSH")
                .arg(notify)
                .arg(1)
                .query_async(&mut connection.clone())
                .await?;
        }

        Ok(job)
    }

    async fn clear(&self, queue: &str) -> Result<u64> {
        Ok(CLEAR.key(&keys(queue)).invoke_async(&mut self.connection()?).await?)
    }

    async fn bulk(&self, queue: &str, payloads: Vec<String>) -> Result<()> {
        let encoded = payloads
            .into_iter()
            .map(|payload| self.encode(payload))
            .collect::<Result<Vec<_>>>()?;
        let mut connection = self.connection()?;
        let keys = keys(queue);
        for chunk in encoded.chunks(BULK_JOBS) {
            let mut bulk = BULK.key(&keys);
            for payload in chunk {
                bulk.arg(crate::str::uuid7().to_string()).arg(payload.as_slice());
            }
            let () = bulk.invoke_async(&mut connection).await?;
        }

        Ok(())
    }

    async fn sizes(&self, queue: &str) -> Result<Option<QueueSizes>> {
        let (pending, delayed, reserved, first): (u64, u64, u64, Option<Vec<u8>>) = SIZES
            .key(&keys(queue))
            .arg(unix_millis())
            .invoke_async(&mut self.connection()?)
            .await?;

        Ok(Some(QueueSizes {
            pending,
            delayed,
            reserved,
            oldest_pending: first
                .and_then(|bytes| self.decode(bytes).ok())
                .as_deref()
                .and_then(dispatched_at),
            approximate: false,
        }))
    }
}

fn dispatched_at(payload: &str) -> Option<jiff::Timestamp> {
    #[derive(serde::Deserialize)]
    struct Dispatched {
        dispatched_at: i64,
    }

    let dispatched: Dispatched = serde_json::from_str(payload).ok()?;
    jiff::Timestamp::from_second(dispatched.dispatched_at).ok()
}

pub(crate) struct RedisJob {
    connection: Connection,
    queue: String,
    id: String,
    attempts: u32,
    payload: String,
}

impl RedisJob {
    async fn run_owned(&self, script: &Script, extra: Option<u64>) -> Result<Reservation> {
        let mut invocation = script.key(&keys(&self.queue));
        invocation.arg(&self.id).arg(self.attempts).arg(extra);
        let owned: bool = invocation.invoke_async(&mut self.connection.clone()).await?;

        Ok(Reservation::held_if(owned))
    }
}

impl ReservedJob for RedisJob {
    fn queue(&self) -> &str {
        &self.queue
    }

    fn payload(&self) -> &str {
        &self.payload
    }

    fn attempts(&self) -> u32 {
        self.attempts
    }

    async fn renew(&self) -> Result<Reservation> {
        self.run_owned(&RENEW, Some(unix_millis().saturating_add(millis(LEASE))))
            .await
    }

    async fn delete(&self) -> Result<Reservation> {
        self.run_owned(&DELETE, None).await
    }

    async fn release(&self, delay: Duration) -> Result<Reservation> {
        let available_at = (!delay.is_zero()).then(|| unix_millis().saturating_add(millis(delay)));

        self.run_owned(&RELEASE, available_at).await
    }
}

fn keys(queue: &str) -> [String; 6] {
    ["", ":delayed", ":reserved", ":payloads", ":attempts", ":notify"].map(|suffix| key(queue, suffix))
}

fn key(queue: &str, suffix: &str) -> String {
    format!("queues:{{{queue}}}{suffix}")
}

fn encode_payload(codec: Option<&RedisPayloadCodec>, payload: String) -> Result<Vec<u8>> {
    match codec {
        Some(codec) => codec.encode(&payload),
        None => Ok(payload.into_bytes()),
    }
}

fn decode_payload(codec: Option<&RedisPayloadCodec>, connection: &str, bytes: Vec<u8>) -> Result<String> {
    match codec {
        Some(codec) => codec.decode(&bytes),
        None => String::from_utf8(bytes).map_err(|error| {
            crate::error::fail(format!(
                "a queued job payload on Redis connection `{connection}` isn't valid UTF-8: {error}"
            ))
        }),
    }
}

fn unix_millis() -> u64 {
    millis(
        crate::clock::system_now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default(),
    )
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos().div_ceil(1_000_000)).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::queue::PayloadCodec;

    #[derive(Debug)]
    struct BinaryCodecWithJsonFallback;

    impl BinaryCodecWithJsonFallback {
        const MAGIC: [u8; 4] = [0xff, 0x00, b'M', b'P'];
    }

    impl PayloadCodec for BinaryCodecWithJsonFallback {
        fn encode(&self, payload: &str) -> Result<Vec<u8>> {
            let mut out = Vec::with_capacity(Self::MAGIC.len() + payload.len());
            out.extend_from_slice(&Self::MAGIC);
            for byte in payload.as_bytes() {
                out.push(byte ^ 0xa5);
            }
            Ok(out)
        }

        fn decode(&self, bytes: &[u8]) -> Result<String> {
            if bytes.starts_with(b"{") {
                return String::from_utf8(bytes.to_vec())
                    .map_err(|error| crate::error::fail(format!("invalid JSON payload: {error}")));
            }
            let Some(rest) = bytes.strip_prefix(&Self::MAGIC) else {
                return Err(crate::error::fail("unrecognized payload framing"));
            };
            let plain: Vec<u8> = rest.iter().map(|byte| byte ^ 0xa5).collect();
            String::from_utf8(plain).map_err(|error| crate::error::fail(format!("invalid UTF-8 payload: {error}")))
        }
    }

    #[test]
    fn default_codec_round_trips_json_and_rejects_invalid_utf8() {
        let payload = r#"{"id":"1","amount":"12.3400","dispatched_at":1700000000}"#;
        let encoded = encode_payload(None, payload.to_owned()).unwrap();
        assert_eq!(encoded, payload.as_bytes());

        let decoded = decode_payload(None, "default", encoded).unwrap();
        assert_eq!(decoded, payload);
        assert_eq!(
            dispatched_at(&decoded),
            Some(jiff::Timestamp::from_second(1_700_000_000).unwrap())
        );

        let err = decode_payload(None, "default", vec![0xff, 0xfe]).unwrap_err();
        assert!(err.to_string().contains("default"));
    }

    #[test]
    fn custom_codec_round_trips_non_utf8_binary_bytes_and_drains_legacy_json() {
        let queue = RedisQueue::new().codec(BinaryCodecWithJsonFallback);
        let cloned = queue.clone();
        assert_eq!(queue, cloned);
        assert_ne!(queue, RedisQueue::new());

        let codec = queue.codec.as_ref();
        let payload = r#"{"id":"1","amount":"99.9500","dispatched_at":1700000123}"#;
        let encoded = encode_payload(codec, payload.to_owned()).unwrap();
        assert!(std::str::from_utf8(&encoded).is_err());

        let decoded = decode_payload(codec, "default", encoded).unwrap();
        assert_eq!(decoded, payload);
        assert_eq!(
            dispatched_at(&decoded),
            Some(jiff::Timestamp::from_second(1_700_000_123).unwrap())
        );

        // Existing JSON jobs stored before opting into the codec still decode cleanly.
        let legacy = decode_payload(codec, "default", payload.as_bytes().to_vec()).unwrap();
        assert_eq!(legacy, payload);
    }
}
