use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ::redis::aio::{ConnectionLike, ConnectionManager, ConnectionManagerConfig, MultiplexedConnection};
use ::redis::cluster::ClusterClient;
use ::redis::cluster_async::ClusterConnection;
use ::redis::{
    Arg, AsyncConnectionConfig, Client, Cmd, FromRedisValue, Pipeline, RedisFuture, RedisResult, ServerErrorKind,
    ToRedisArgs, Value,
};
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use serde::Serialize;
use tracing::Instrument;

use super::message;
use super::pending::{PendingCommand, PendingScript};
use super::subscription::{Subscription, Topics};
use crate::config::redis::{ConnectionConfig, Source};
use crate::{Error, Result};

/// A named Redis connection: one server, or a cluster.
///
/// Clones share one multiplexed connection, which opens on the first command. A connection is lost when its socket
/// closes, or when the server answers `READONLY`, as a primary does after a failover demotes it. The command that
/// was running fails, and the next command opens a new connection. Commands that are safe to repeat, such as `GET`
/// and `HGETALL`, run once more on the new connection instead of failing.
///
/// Every command of the [`client`](crate::redis::client) crate runs on a connection: the typed
/// [`Commands`](crate::redis::Commands), [pipelines](crate::redis::client::Pipeline) and
/// [scripts](crate::redis::client::Script). [`command`](Self::command) runs any other command, and
/// [`eval`](Self::eval) runs a Lua script.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// use laravel::redis::{self, Commands};
///
/// let mut redis = redis::default_connection()?;
/// redis.set("name", "Taylor").await?;
/// let name = redis.get("name").await?;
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

    /// Run commands in one transaction, with `MULTI` and `EXEC`, and return their results.
    ///
    /// No other client's command runs between them. They run once Redis receives the whole transaction, so one
    /// command can't use another's result. Use a [script](Self::eval) for that. Commands marked
    /// `ignore` leave their results out.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::redis;
    ///
    /// let (user_visits, total_visits): (i64, i64) = redis::default_connection()?
    ///     .transaction(|tx| {
    ///         tx.incr("user_visits", 1).incr("total_visits", 1);
    ///     })
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when a command fails, or the results don't decode as `T`.
    pub async fn transaction<T: FromRedisValue>(&self, commands: impl FnOnce(&mut Pipeline)) -> Result<T> {
        let mut transaction = ::redis::pipe();
        transaction.atomic();
        commands(&mut transaction);

        Ok(transaction.query_async(&mut self.clone()).await?)
    }

    /// Send commands in one round trip, and return their results. Redis runs them in order, but may run other
    /// clients' commands between them. Commands marked `ignore` leave their results out.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::redis;
    ///
    /// let () = redis::default_connection()?
    ///     .pipeline(|pipe| {
    ///         for i in 0..1000 {
    ///             pipe.set(format!("key:{i}"), i).ignore();
    ///         }
    ///     })
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when a command fails, or the results don't decode as `T`.
    pub async fn pipeline<T: FromRedisValue>(&self, commands: impl FnOnce(&mut Pipeline)) -> Result<T> {
        let mut pipeline = ::redis::pipe();
        commands(&mut pipeline);

        Ok(pipeline.query_async(&mut self.clone()).await?)
    }

    /// Build a command that has no [`Commands`](crate::redis::Commands) method, then `.await` it for the reply.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::redis;
    ///
    /// let redis = redis::default_connection()?;
    /// let info: String = redis.command("CLIENT").arg("INFO").await?;
    /// let () = redis.command("CLIENT").arg("SETNAME").arg("worker").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Awaiting it fails when the command fails, or the reply doesn't decode as `T`.
    pub fn command<T>(&self, name: &str) -> PendingCommand<T> {
        PendingCommand::new(self.clone(), name)
    }

    /// Build a call to a Lua script, then `.await` it for the script's return value.
    ///
    /// The script runs on the server as one atomic operation, and reads its keys from `KEYS` and other values
    /// from `ARGV`. Each call sends the script's SHA-1 hash, and sends the whole script only when the server
    /// hasn't cached it yet.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::redis;
    ///
    /// let visits: i64 = redis::default_connection()?
    ///     .eval("return redis.call('INCRBY', KEYS[1], ARGV[1])")
    ///     .key("visits")
    ///     .arg(5)
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Awaiting it fails when the script fails, or its return value doesn't decode as `T`.
    pub fn eval<T>(&self, script: &str) -> PendingScript<T> {
        PendingScript::new(self.clone(), script)
    }

    /// Publish a message on a channel, and return how many subscribers received it.
    ///
    /// Strings, numbers, booleans and fieldless enum variants are sent as they are. Structs, maps and
    /// collections are sent as JSON, which [`Message::json`](crate::redis::Message::json) reads.
    ///
    /// ```no_run
    /// # #[derive(serde::Serialize)] struct OrderShipped { id: u64 }
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::redis;
    ///
    /// redis::default_connection()?.publish("orders", OrderShipped { id: 42 }).await?;
    /// redis::default_connection()?.publish("news", "We're open").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the message doesn't serialize, or the command fails.
    pub async fn publish(&mut self, channel: &str, message: impl Serialize) -> Result<usize> {
        // `&mut self`, like `Commands::publish`, so calls resolve to this method even with that trait imported...
        let body = message::body(message)?;

        Ok(::redis::cmd("PUBLISH").arg(channel).arg(body).query_async(self).await?)
    }

    /// Open a dedicated connection for commands that would hold up the shared connection, such as `BLPOP`,
    /// or that keep state on it, such as `WATCH`.
    ///
    /// The dedicated connection selects the same database, has no response timeout, and closes once dropped.
    /// It doesn't reconnect, so a `WATCH` can't be lost without an error.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::redis::{self, Commands};
    ///
    /// let mut worker = redis::default_connection()?.dedicated().await?;
    /// let job = worker.blpop("queue:default", 5.0).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the connection can't be opened, or when it's a cluster.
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

    /// Subscribe to channels on a dedicated connection, and receive their [messages](crate::redis::Message) as
    /// a stream. Dropping the stream unsubscribes. After a lost connection, the subscription reconnects for up to
    /// 30 seconds, as [`Subscription`] describes.
    ///
    /// ```no_run
    /// # #[derive(serde::Deserialize)] struct OrderShipped { id: u64 }
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::stream::StreamExt;
    /// use laravel::redis;
    ///
    /// let mut messages = redis::default_connection()?.subscribe(&["orders", "refunds"]).await?;
    /// while let Some(message) = messages.next().await {
    ///     let order: OrderShipped = message.json()?;
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the connection can't be opened, or when it's a cluster.
    pub async fn subscribe(&self, channels: impl ToRedisArgs) -> Result<Subscription> {
        let topics = Topics {
            channels: channels.to_redis_args(),
            patterns: Vec::new(),
        };

        self.listen("subscriptions", topics).await
    }

    /// Subscribe to the channels that match patterns, such as `users.*`, as [`subscribe`](Self::subscribe) does.
    /// Each message's [`pattern`](crate::redis::Message::pattern) is the pattern it matched.
    ///
    /// # Errors
    /// Fails when the connection can't be opened, or when it's a cluster.
    pub async fn psubscribe(&self, patterns: impl ToRedisArgs) -> Result<Subscription> {
        let topics = Topics {
            channels: Vec::new(),
            patterns: patterns.to_redis_args(),
        };

        self.listen("subscriptions", topics).await
    }

    async fn listen(&self, feature: &str, topics: Topics) -> Result<Subscription> {
        let server = self.server(feature)?;

        Subscription::open(server.client.clone(), server.connect_timeout, topics).await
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
        let span = self.span(Some(cmd));
        let send = async move {
            let started = Instant::now();
            let reply = match self.0.target.send(cmd).await {
                reply if is_lost_connection(&reply) && is_safe_to_repeat(cmd) => self.0.target.send(cmd).await,
                reply => reply,
            };
            self.log(Some(cmd), 1, || error_of(&reply), started);

            reply
        };

        Box::pin(send.instrument(span))
    }

    fn req_packed_commands<'a>(
        &'a mut self,
        pipeline: &'a Pipeline,
        offset: usize,
        count: usize,
    ) -> RedisFuture<'a, Vec<Value>> {
        let span = self.span(None);
        let send = async move {
            let started = Instant::now();
            let replies = match &self.0.target {
                Target::Server(server) => {
                    let shared = server.shared();
                    let replies = (*shared).clone().req_packed_commands(pipeline, offset, count).await;
                    let lost = match &replies {
                        Ok(replies) => replies.iter().any(is_read_only),
                        Err(error) => error.is_connection_dropped(),
                    };
                    if lost {
                        server.forget(&shared);
                    }

                    replies
                }
                Target::Cluster(cluster) => match cluster.connection().await {
                    Ok(mut connection) => connection.req_packed_commands(pipeline, offset, count).await,
                    Err(error) => Err(error),
                },
            };
            let error = || match &replies {
                Ok(replies) => replies.iter().find_map(server_error),
                Err(error) => Some(error.to_string()),
            };
            self.log(None, pipeline.len(), error, started);

            replies
        };

        Box::pin(send.instrument(span))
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

impl Connection {
    /// A `debug` span for tracing tools, for a command, or for a pipeline when there's no command. The span is
    /// named by the command, such as `GET`. Arguments are left out, since they may hold secrets.
    fn span(&self, cmd: Option<&Cmd>) -> tracing::Span {
        let span = tracing::debug_span!(
            target: crate::foundation::logging::REDIS_TARGET,
            "redis",
            otel.name = tracing::field::Empty,
            otel.kind = "client",
            db.system.name = "redis",
            db.operation.name = tracing::field::Empty,
        );
        if !span.is_disabled() {
            let command = cmd.map_or_else(|| "PIPELINE".to_owned(), command_name);
            span.record("otel.name", command.as_str());
            span.record("db.operation.name", command.as_str());
        }

        span
    }

    /// Log a command, or a pipeline when there's no command, at `debug`. Arguments are left out, since they may
    /// hold secrets.
    fn log(&self, cmd: Option<&Cmd>, commands: usize, error: impl FnOnce() -> Option<String>, started: Instant) {
        if !tracing::enabled!(target: "laravel::redis", tracing::Level::DEBUG) {
            return;
        }

        let command = cmd.map_or_else(|| "PIPELINE".to_owned(), command_name);
        let duration_ms = crate::foundation::logging::duration_ms(started.elapsed());
        match error() {
            None => tracing::debug!(
                target: "laravel::redis",
                connection = %self.0.name,
                command,
                commands,
                duration_ms,
                "Redis command executed",
            ),
            Some(error) => tracing::debug!(
                target: "laravel::redis",
                connection = %self.0.name,
                command,
                commands,
                duration_ms,
                error,
                "Redis command failed",
            ),
        }
    }
}

/// A command's name, such as `GET`.
fn command_name(cmd: &Cmd) -> String {
    match cmd.args_iter().next() {
        Some(Arg::Simple(name)) => String::from_utf8_lossy(name).to_ascii_uppercase(),
        _ => String::new(),
    }
}

fn error_of(reply: &RedisResult<Value>) -> Option<String> {
    match reply {
        Ok(value) => server_error(value),
        Err(error) => Some(error.to_string()),
    }
}

fn server_error(value: &Value) -> Option<String> {
    match value {
        Value::ServerError(error) => Some(error.to_string()),
        _ => None,
    }
}

impl Target {
    async fn send(&self, cmd: &Cmd) -> RedisResult<Value> {
        match self {
            Self::Server(server) => {
                let shared = server.shared();
                let reply = (*shared).clone().req_packed_command(cmd).await;
                if is_lost_connection(&reply) {
                    server.forget(&shared);
                }

                reply
            }
            Self::Cluster(cluster) => cluster.connection().await?.req_packed_command(cmd).await,
        }
    }
}

struct Server {
    client: Client,
    connect_timeout: Duration,
    response_timeout: Option<Duration>,
    shared: Mutex<Option<Arc<ConnectionManager>>>,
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
            shared: Mutex::new(None),
        })
    }

    fn shared(&self) -> Arc<ConnectionManager> {
        // Created on first use rather than at lookup, since it needs a Tokio runtime...
        let mut shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        let shared = shared.get_or_insert_with(|| {
            // Three retries, at most a second apart, so commands fail within seconds while Redis is down...
            let config = ConnectionManagerConfig::new()
                .set_connection_timeout(Some(self.connect_timeout))
                .set_response_timeout(self.response_timeout)
                .set_number_of_retries(3)
                .set_max_delay(Duration::from_secs(1));

            let manager = ConnectionManager::new_lazy_with_config(self.client.clone(), config)
                .expect("the configuration subscribes to nothing, so it has no push sender to require");

            Arc::new(manager)
        });

        Arc::clone(shared)
    }

    /// After a lost connection, give the next command a fresh connection, which looks the host up again...
    /// A demoted primary keeps its socket open but answers writes with `READONLY`, so reconnecting in place
    /// would stay on it. Only the connection that failed is forgotten, not one another command already replaced...
    fn forget(&self, used: &Arc<ConnectionManager>) {
        let mut shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        if shared.as_ref().is_some_and(|current| Arc::ptr_eq(current, used)) {
            *shared = None;
        }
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
        // Another thread may install a provider first, and that provider works too...
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}

/// Whether a reply means the connection is lost, because the socket dropped or the server became a read-only
/// replica, as a primary does when a failover demotes it. Server errors arrive as replies, not as `Err`.
fn is_lost_connection(reply: &RedisResult<Value>) -> bool {
    match reply {
        Ok(value) => is_read_only(value),
        Err(error) => error.is_connection_dropped(),
    }
}

fn is_read_only(value: &Value) -> bool {
    matches!(value, Value::ServerError(error) if error.kind() == Some(ServerErrorKind::ReadOnly))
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
