use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use ::redis::aio::{ConnectionLike, ConnectionManager, ConnectionManagerConfig, MultiplexedConnection, PubSubStream};
use ::redis::cluster::ClusterClient;
use ::redis::cluster_async::ClusterConnection;
use ::redis::{Arg, AsyncConnectionConfig, Client, Cmd, Pipeline, RedisFuture, RedisResult, ToRedisArgs, Value};
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};

use crate::config::redis::{ConnectionConfig, Source};
use crate::{Error, Result};

/// A named Redis connection: one server, or a cluster.
///
/// Clones share one multiplexed connection, which opens on the first command and reconnects after it's lost.
/// The command that was running when the connection was lost fails. Commands that are safe to repeat, such as
/// `GET` and `HGETALL`, run once more on the new connection instead.
///
/// Every command of the [`client`](crate::redis::client) crate runs on a connection: the typed
/// [`Commands`](crate::redis::Commands), [pipelines](crate::redis::client::Pipeline) and
/// [scripts](crate::redis::client::Script).
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// use laravel::redis::{self, Commands, client};
///
/// let mut redis = redis::connection()?;
/// redis.set("name", "Taylor").await?;
///
/// let (visits, total): (i64, i64) = client::pipe()
///     .atomic()
///     .incr("user_visits", 1)
///     .incr("total_visits", 1)
///     .query_async(&mut redis)
///     .await?;
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct Connection(Arc<Inner>);

struct Inner {
    name: String,
    target: Target,
}

enum Target {
    Server(Server),
    Cluster(Cluster),
}

impl Connection {
    pub(super) fn new(name: &str, config: &ConnectionConfig) -> Result<Self> {
        install_crypto_provider();

        let invalid = |error| Error::msg(500, format!("Redis connection `{name}` is invalid: {error}"));
        let target = match &config.source {
            Source::Url(url) => Target::Server(Server::new(url, config).map_err(invalid)?),
            Source::Cluster(_) if config.database.is_some_and(|database| database != 0) => {
                return Err(Error::msg(
                    500,
                    format!("Redis connection `{name}` is a cluster, which only has database 0"),
                ));
            }
            Source::Cluster(nodes) => Target::Cluster(Cluster::new(nodes, config).map_err(invalid)?),
        };

        Ok(Self(Arc::new(Inner {
            name: name.to_owned(),
            target,
        })))
    }

    /// The connection's name.
    pub fn name(&self) -> &str {
        &self.0.name
    }

    /// Open a connection of its own, for commands that would hold up the shared connection, such as `BLPOP`,
    /// or that keep state on it, such as `WATCH`.
    ///
    /// It selects the same database, has no response timeout, and closes once dropped. It doesn't reconnect,
    /// so a `WATCH` can't be lost without an error.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::redis::{self, Commands};
    ///
    /// let mut worker = redis::connection()?.dedicated().await?;
    /// let job = worker.blpop("queue:default", 5.0).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the connection can't be opened, or is a cluster.
    pub async fn dedicated(&self) -> Result<MultiplexedConnection> {
        let server = self.server("dedicated connections")?;
        let config = AsyncConnectionConfig::new()
            .set_connection_timeout(Some(server.connect_timeout))
            .set_response_timeout(None);

        Ok(server
            .client
            .get_multiplexed_async_connection_with_config(&config)
            .await?)
    }

    /// Subscribe to channels, on a connection of its own, and receive their messages as a stream.
    /// Dropping the stream unsubscribes.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use futures_util::StreamExt;
    /// use laravel::redis;
    ///
    /// let mut messages = redis::connection()?.subscribe("orders").await?;
    /// while let Some(message) = messages.next().await {
    ///     let payload: String = message.get_payload()?;
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the connection can't be opened, or is a cluster.
    pub async fn subscribe(&self, channels: impl ToRedisArgs) -> Result<PubSubStream> {
        let mut pubsub = self.server("subscriptions")?.pubsub().await?;
        pubsub.subscribe(channels).await?;

        Ok(pubsub.into_on_message())
    }

    /// Subscribe to the channels that match patterns, such as `users.*`, as [`subscribe`](Self::subscribe) does.
    ///
    /// # Errors
    /// Fails when the connection can't be opened, or is a cluster.
    pub async fn psubscribe(&self, patterns: impl ToRedisArgs) -> Result<PubSubStream> {
        let mut pubsub = self.server("subscriptions")?.pubsub().await?;
        pubsub.psubscribe(patterns).await?;

        Ok(pubsub.into_on_message())
    }

    fn server(&self, feature: &str) -> Result<&Server> {
        match &self.0.target {
            Target::Server(server) => Ok(server),
            Target::Cluster(_) => Err(Error::msg(
                500,
                format!(
                    "Redis connection `{}` is a cluster, which doesn't support {feature}",
                    self.0.name
                ),
            )),
        }
    }
}

impl ConnectionLike for Connection {
    fn req_packed_command<'a>(&'a mut self, cmd: &'a Cmd) -> RedisFuture<'a, Value> {
        Box::pin(async move {
            match self.0.target.send(cmd).await {
                Err(error) if error.is_connection_dropped() && is_safe_to_repeat(cmd) => self.0.target.send(cmd).await,
                result => result,
            }
        })
    }

    fn req_packed_commands<'a>(
        &'a mut self,
        pipeline: &'a Pipeline,
        offset: usize,
        count: usize,
    ) -> RedisFuture<'a, Vec<Value>> {
        Box::pin(async move {
            match &self.0.target {
                Target::Server(server) => server.shared().req_packed_commands(pipeline, offset, count).await,
                Target::Cluster(cluster) => {
                    cluster
                        .connection()
                        .await?
                        .req_packed_commands(pipeline, offset, count)
                        .await
                }
            }
        })
    }

    fn get_db(&self) -> i64 {
        match &self.0.target {
            Target::Server(server) => server.client.get_connection_info().redis_settings().db(),
            Target::Cluster(_) => 0,
        }
    }
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("name", &self.0.name)
            .finish_non_exhaustive()
    }
}

impl Target {
    async fn send(&self, cmd: &Cmd) -> RedisResult<Value> {
        match self {
            Self::Server(server) => server.shared().req_packed_command(cmd).await,
            Self::Cluster(cluster) => cluster.connection().await?.req_packed_command(cmd).await,
        }
    }
}

struct Server {
    client: Client,
    connect_timeout: Duration,
    response_timeout: Option<Duration>,
    shared: OnceLock<ConnectionManager>,
}

impl Server {
    fn new(url: &str, config: &ConnectionConfig) -> RedisResult<Self> {
        let mut info = ::redis::IntoConnectionInfo::into_connection_info(url)?;
        if let Some(database) = config.database {
            let settings = info.redis_settings().clone().set_db(database.into());
            info = info.set_redis_settings(settings);
        }

        Ok(Self {
            client: Client::open(info)?,
            connect_timeout: config.connect_timeout,
            response_timeout: config.response_timeout,
            shared: OnceLock::new(),
        })
    }

    fn shared(&self) -> ConnectionManager {
        // Created on first use rather than at lookup, since it needs a Tokio runtime...
        self.shared
            .get_or_init(|| {
                // Three retries, at most a second apart, so commands fail within seconds while Redis is down...
                let config = ConnectionManagerConfig::new()
                    .set_connection_timeout(Some(self.connect_timeout))
                    .set_response_timeout(self.response_timeout)
                    .set_number_of_retries(3)
                    .set_max_delay(Duration::from_secs(1));

                ConnectionManager::new_lazy_with_config(self.client.clone(), config)
                    .expect("the configuration subscribes to nothing, so it has no push sender to require")
            })
            .clone()
    }

    async fn pubsub(&self) -> Result<::redis::aio::PubSub> {
        let connecting = tokio::time::timeout(self.connect_timeout, self.client.get_async_pubsub());

        connecting
            .await
            .map_err(|_| Error::msg(500, "Opening a Redis subscription timed out"))?
            .map_err(Into::into)
    }
}

type Connecting = Shared<BoxFuture<'static, RedisResult<ClusterConnection>>>;

struct Cluster {
    client: ClusterClient,
    connecting: Mutex<Option<Connecting>>,
}

impl Cluster {
    fn new(nodes: &[String], config: &ConnectionConfig) -> RedisResult<Self> {
        let mut builder = ClusterClient::builder(nodes.to_vec()).connection_timeout(config.connect_timeout);
        if let Some(timeout) = config.response_timeout {
            builder = builder.response_timeout(timeout);
        }

        Ok(Self {
            client: builder.build()?,
            connecting: Mutex::new(None),
        })
    }

    async fn connection(&self) -> RedisResult<ClusterConnection> {
        // Callers share one attempt, so one that stops waiting doesn't cancel it for the others...
        // After a failed attempt, the next caller starts another...
        let connecting = {
            let mut connecting = self.connecting.lock().unwrap_or_else(PoisonError::into_inner);
            match &*connecting {
                Some(attempt) if !matches!(attempt.peek(), Some(Err(_))) => attempt.clone(),
                _ => {
                    let client = self.client.clone();
                    let attempt = async move { client.get_async_connection().await }.boxed().shared();
                    *connecting = Some(attempt.clone());
                    attempt
                }
            }
        };

        connecting.await
    }
}

fn install_crypto_provider() {
    // Dependencies enable both of rustls's crypto providers, so TLS connections panic unless one is installed...
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        // Another thread may install one first, which is just as good...
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}

/// Whether a command can run again after a lost connection, whether or not it ran the first time:
/// reads, and writes that store the same values again.
fn is_safe_to_repeat(cmd: &Cmd) -> bool {
    let mut args = cmd.args_iter();
    let Some(Arg::Simple(name)) = args.next() else {
        return false;
    };

    // `SET` with options such as `NX` or `GET` can behave differently the second time...
    if name.eq_ignore_ascii_case(b"set") {
        return args.len() == 2;
    }

    SAFE_TO_REPEAT
        .iter()
        .any(|safe| name.eq_ignore_ascii_case(safe.as_bytes()))
}

const SAFE_TO_REPEAT: &[&str] = &[
    "bitcount",
    "bitpos",
    "dbsize",
    "dump",
    "exists",
    "geodist",
    "geohash",
    "geopos",
    "geosearch",
    "get",
    "getbit",
    "getrange",
    "hexists",
    "hget",
    "hgetall",
    "hkeys",
    "hlen",
    "hmget",
    "hmset",
    "hstrlen",
    "hvals",
    "keys",
    "lindex",
    "llen",
    "lpos",
    "lrange",
    "mget",
    "mset",
    "ping",
    "pttl",
    "randomkey",
    "scard",
    "sdiff",
    "sinter",
    "sismember",
    "smembers",
    "smismember",
    "srandmember",
    "strlen",
    "sunion",
    "time",
    "ttl",
    "type",
    "xinfo",
    "xlen",
    "xpending",
    "xrange",
    "xrevrange",
    "zcard",
    "zcount",
    "zlexcount",
    "zmscore",
    "zrange",
    "zrank",
    "zrevrank",
    "zscore",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeats_reads_and_plain_sets_only() {
        assert!(is_safe_to_repeat(::redis::cmd("GET").arg("name")));
        assert!(is_safe_to_repeat(::redis::cmd("hgetall").arg("user:1")));
        assert!(is_safe_to_repeat(::redis::cmd("SET").arg("name").arg("Taylor")));

        assert!(!is_safe_to_repeat(
            ::redis::cmd("SET").arg("name").arg("Taylor").arg("NX")
        ));
        assert!(!is_safe_to_repeat(::redis::cmd("INCR").arg("visits")));
        assert!(!is_safe_to_repeat(::redis::cmd("LPUSH").arg("queue").arg("job")));
        assert!(!is_safe_to_repeat(::redis::cmd("EVALSHA").arg("abc").arg(0)));
    }
}
