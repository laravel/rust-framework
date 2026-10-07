//! Named Redis connections.
//!
//! The cache uses these. An application can also run commands itself:
//!
//! ```no_run
//! use laravel::redis::AsyncCommands;
//!
//! # async fn example() -> laravel::Result<()> {
//! let mut connection = laravel::redis::connection("default").await?;
//! let _: () = connection.set("greeting", "hello").await?;
//! let greeting: Option<String> = connection.get("greeting").await?;
//! # let _ = greeting;
//! # Ok(())
//! # }
//! ```
//!
//! Connections open on first use, so the application boots while Redis is down.
//! Keys are not prefixed: a cache prefix applies only to the cache.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::panic::Location;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ::redis::aio::ConnectionManager;
use futures_util::FutureExt;

pub use ::redis::*;

use crate::config::Config;
use crate::context::Context;
use crate::error::{Error, Result};

/// How long one connection attempt waits.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// How long one command waits for a response.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(5);
/// Retries after the first attempt. One cycle is four tries, plus backoff.
/// Refused connections return immediately; a host that never answers waits
/// out each try.
const CONNECT_RETRIES: usize = 3;
/// Cap passed to the reconnect backoff. backon adds up to 100% jitter after
/// the cap, so a pause can run longer than this. The three pauses in one
/// cycle are about 100–200, 200–400 and 400–800 milliseconds.
const MAX_BACKOFF: Duration = Duration::from_millis(500);

/// A connection from `config.redis`, opened on first use.
///
/// # Errors
///
/// Fails when `name` isn't configured, or the server can't be reached.
///
/// # Panics
///
/// Panics when awaited outside of the application: see [`Context`].
#[track_caller]
pub fn connection(name: &str) -> impl Future<Output = Result<Handle>> + Send {
    let caller = Caller::new();
    let name = name.to_owned();

    async move {
        let connections = caller.connections("laravel::redis::connection()");

        match connections.get(&name) {
            Some(lazy) => lazy.open(),
            None => Err(Unavailable(missing(&name, None)).into()),
        }
    }
}

/// A client for a connection of its own.
///
/// [`connection`] is one multiplexed connection, shared with the cache, its
/// locks and sessions. Pub/sub, a blocking command such as `BLPOP`, and
/// `WATCH` need this client so they don't occupy that connection.
/// `get_async_pubsub` subscribes. Blocking commands and `WATCH` use
/// `get_multiplexed_async_connection_with_config` with
/// `AsyncConnectionConfig::new().set_response_timeout(None)`. The default
/// response timeout is 500 milliseconds, so a `BLPOP` of 2 seconds times out.
///
/// # Errors
///
/// Fails when `name` isn't configured, or its URL is invalid.
///
/// # Panics
///
/// Panics outside of the application: see [`Context`].
///
/// # Examples
///
/// ```no_run
/// use laravel::redis::AsyncConnectionConfig;
///
/// # async fn example() -> laravel::Result<()> {
/// let client = laravel::redis::client("default")?;
/// let mut pubsub = client.get_async_pubsub().await?;
/// pubsub.subscribe("orders").await?;
///
/// let mut jobs = client
///     .get_multiplexed_async_connection_with_config(&AsyncConnectionConfig::new().set_response_timeout(None))
///     .await?;
/// let _job: Option<(String, String)> = laravel::redis::cmd("BLPOP")
///     .arg("jobs")
///     .arg(2.0)
///     .query_async(&mut jobs)
///     .await?;
/// # let _ = pubsub;
/// # Ok(())
/// # }
/// ```
#[track_caller]
pub fn client(name: &str) -> Result<Client> {
    let connections = Caller::new().connections("laravel::redis::client()");

    match connections.get(name) {
        Some(lazy) => lazy.client(),
        None => Err(Unavailable(missing(name, None)).into()),
    }
}

/// Where [`connection`] was called, so the panic names that line.
struct Caller {
    location: &'static Location<'static>,
}

impl Caller {
    #[track_caller]
    fn new() -> Self {
        Self {
            location: Location::caller(),
        }
    }

    fn connections(&self, function: &'static str) -> Connections {
        let context = Context::expect_from(function, self.location);
        context.redis().clone()
    }
}

/// The application's Redis connections. Nothing connects until a command runs.
#[derive(Clone)]
pub(crate) struct Connections {
    by_name: Arc<BTreeMap<String, Arc<Lazy>>>,
}

impl fmt::Debug for Connections {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<_> = self.by_name.keys().collect();
        formatter.debug_struct("Connections").field("names", &names).finish()
    }
}

impl Connections {
    /// Connections from config, without opening any of them.
    pub(crate) fn from_config(config: &Config) -> Self {
        let by_name = config
            .redis
            .connections
            .iter()
            .map(|(name, connection)| {
                let lazy = match connection_info(connection) {
                    Ok(info) => Lazy::ready(info),
                    Err(error) => Lazy::failed(error),
                };
                (name.clone(), Arc::new(lazy))
            })
            .collect();

        Self {
            by_name: Arc::new(by_name),
        }
    }

    pub(crate) fn get(&self, name: &str) -> Option<Arc<Lazy>> {
        self.by_name.get(name).cloned()
    }

    /// The named connection, or a lazy error that names `variable`.
    pub(crate) fn required(&self, name: &str, variable: &str) -> Arc<Lazy> {
        self.get(name)
            .unwrap_or_else(|| Arc::new(Lazy::failed(missing(name, Some(variable)))))
    }
}

/// One connection: its address, and the client once someone has asked for it.
///
/// The mutex is held only to clone or replace that client, never across an
/// await. Building it does no I/O, so concurrent first callers share one connect.
pub(crate) struct Lazy {
    source: Source,
    state: Mutex<State>,
}

struct State {
    next: u64,
    current: Option<Stored>,
}

struct Stored {
    generation: u64,
    manager: ConnectionManager,
}

enum Source {
    Ready(ConnectionInfo),
    Failed(String),
}

impl Lazy {
    fn ready(info: ConnectionInfo) -> Self {
        Self {
            source: Source::Ready(info),
            state: Mutex::new(State { next: 0, current: None }),
        }
    }

    fn failed(message: String) -> Self {
        Self {
            source: Source::Failed(message),
            state: Mutex::new(State { next: 0, current: None }),
        }
    }

    /// The shared client. Concurrent first callers share one manager, and so one connect.
    fn manager(&self) -> ::redis::RedisResult<(u64, ConnectionManager)> {
        let Source::Ready(info) = &self.source else {
            return Err((::redis::ErrorKind::Client, "connection unavailable").into());
        };
        let info = info.clone();

        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(stored) = &state.current {
            return Ok((stored.generation, stored.manager.clone()));
        }

        let manager = connect(info)?;
        let generation = state.next;
        state.next += 1;
        state.current = Some(Stored {
            generation,
            manager: manager.clone(),
        });
        Ok((generation, manager))
    }

    /// A redis-rs client for a connection of its own. Does not use the shared manager.
    fn client(&self) -> Result<Client> {
        match &self.source {
            Source::Failed(message) => Err(Unavailable(message.clone()).into()),
            Source::Ready(info) => open_client(info.clone()).map_err(Error::from),
        }
    }

    /// Drop the cached client when `error` is an authentication failure from
    /// this generation. The next command builds another, so a password or ACL
    /// user fixed on the server works on the next command.
    fn forget_authentication(&self, generation: u64, error: &::redis::RedisError) {
        if !rejected_authentication(error) {
            return;
        }

        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state
            .current
            .as_ref()
            .is_some_and(|stored| stored.generation == generation)
        {
            state.current = None;
        }
    }

    fn database(&self) -> i64 {
        match &self.source {
            Source::Ready(info) => info.redis_settings().db(),
            Source::Failed(_) => 0,
        }
    }

    /// A handle whose commands drop this client after an authentication failure.
    pub(crate) fn open(self: &Arc<Self>) -> Result<Handle> {
        if let Source::Failed(message) = &self.source {
            return Err(Unavailable(message.clone()).into());
        }
        self.manager().map_err(Error::from)?;
        Ok(Handle { lazy: Arc::clone(self) })
    }
}

/// RESP2 maps a bad password to `ErrorKind::AuthenticationFailed`. RESP3
/// leaves the server's code on the `HELLO` error: `WRONGPASS` for bad
/// credentials, `NOAUTH` when the command was not authenticated. redis-rs
/// only rewrites an unknown `HELLO`. `NOPERM` is not an authentication
/// failure and stays on this client.
fn rejected_authentication(error: &::redis::RedisError) -> bool {
    error.kind() == ::redis::ErrorKind::AuthenticationFailed || matches!(error.code(), Some("WRONGPASS" | "NOAUTH"))
}

/// One shared connection to Redis.
///
/// Clones use the same multiplexed connection. Run commands with
/// `AsyncCommands` or `cmd`. An authentication failure drops the connection,
/// so the next command opens another. Pub/sub, blocking commands and `WATCH`
/// need [`client`] instead: this handle is shared with the cache and sessions.
///
/// # Examples
///
/// ```no_run
/// use laravel::redis::AsyncCommands;
///
/// # async fn example() -> laravel::Result<()> {
/// let mut redis: laravel::redis::Handle = laravel::redis::connection("default").await?;
/// let _: () = redis.set("greeting", "hello").await?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct Handle {
    lazy: Arc<Lazy>,
}

impl fmt::Debug for Handle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Handle")
            .field("db", &self.lazy.database())
            .finish()
    }
}

impl ::redis::aio::ConnectionLike for Handle {
    fn req_packed_command<'a>(&'a mut self, cmd: &'a ::redis::Cmd) -> ::redis::RedisFuture<'a, ::redis::Value> {
        async move {
            let (generation, mut inner) = self.lazy.manager()?;
            let result = inner.req_packed_command(cmd).await;
            if let Err(error) = &result {
                self.lazy.forget_authentication(generation, error);
            }
            result
        }
        .boxed()
    }

    fn req_packed_commands<'a>(
        &'a mut self,
        pipeline: &'a ::redis::Pipeline,
        offset: usize,
        count: usize,
    ) -> ::redis::RedisFuture<'a, Vec<::redis::Value>> {
        async move {
            let (generation, mut inner) = self.lazy.manager()?;
            let result = inner.req_packed_commands(pipeline, offset, count).await;
            if let Err(error) = &result {
                self.lazy.forget_authentication(generation, error);
            }
            result
        }
        .boxed()
    }

    fn get_db(&self) -> i64 {
        self.lazy.database()
    }
}

/// Run a read once more when an established connection drops. Writes and
/// scripts must not use this: a retried `hit` would count twice.
///
/// A failure while connecting is not retried. The manager already ran a
/// full connect cycle, and another read would run that cycle again.
pub(crate) async fn read<T, F, Fut>(mut operation: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    match operation().await {
        Err(error) if transient(&error) => operation().await,
        result => result,
    }
}

fn transient(error: &Error) -> bool {
    let Some(error) = error.downcast_ref::<::redis::RedisError>() else {
        return false;
    };

    !error.is_timeout() && !error.is_connection_refusal() && (error.is_connection_dropped() || error.is_io_error())
}

/// A connection that can't be used, reported on first use.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct Unavailable(String);

fn missing(name: &str, variable: Option<&str>) -> String {
    match variable {
        Some(variable) => format!("The Redis connection `{name}` isn't configured (`{variable}`)"),
        None => format!("The Redis connection `{name}` isn't configured"),
    }
}

/// Install aws-lc-rs when the process has no crypto provider yet.
///
/// redis-rs builds its rustls config from the process default. With `ring`
/// linked as well, that panics until a provider is installed. A provider the
/// application already installed stays. A lost race is ignored.
fn install_aws_lc_provider() {
    static ONCE: std::sync::Once = std::sync::Once::new();

    ONCE.call_once(|| {
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        }
    });
}

fn open_client(info: ConnectionInfo) -> ::redis::RedisResult<Client> {
    if matches!(info.addr(), ::redis::ConnectionAddr::TcpTls { .. }) {
        install_aws_lc_provider();
    }

    Client::open(info)
}

fn connect(info: ConnectionInfo) -> ::redis::RedisResult<ConnectionManager> {
    let client = open_client(info)?;
    let config = ::redis::aio::ConnectionManagerConfig::new()
        .set_connection_timeout(Some(CONNECT_TIMEOUT))
        .set_response_timeout(Some(RESPONSE_TIMEOUT))
        .set_number_of_retries(CONNECT_RETRIES)
        .set_max_delay(MAX_BACKOFF);

    // No I/O. Concurrent commands on one manager share its connect, and an
    // I/O failure is replaced inside it. An authentication failure is dropped
    // by [`Handle`], so the next command builds another manager.
    ConnectionManager::new_lazy_with_config(client, config)
}

/// Milliseconds for `PX` and `PEXPIRE`, rounded up, at least 1.
///
/// `None` above half of `i64::MAX` milliseconds. Redis 7 rejects a `PEXPIRE`
/// whose deadline overflows, and a window that long is kept with no expiry.
pub(crate) fn px_millis(ttl: Duration) -> Option<u64> {
    const MAX: u128 = (i64::MAX as u128) / 2;
    let millis = ttl.as_nanos().div_ceil(1_000_000).max(1);

    if millis > MAX {
        return None;
    }

    u64::try_from(millis).ok()
}

pub(crate) fn connection_info(connection: &crate::config::redis::Connection) -> Result<ConnectionInfo, String> {
    let Some(url) = &connection.url else {
        let mut redis = RedisConnectionInfo::default().set_db(connection.database);
        if let Some(username) = &connection.username {
            redis = redis.set_username(username);
        }
        if let Some(password) = &connection.password {
            redis = redis.set_password(password);
        }

        return (connection.host.as_str(), connection.port)
            .into_connection_info()
            .map(|info| info.set_redis_settings(redis))
            .map_err(|error| error.to_string());
    };

    let info = url
        .parse::<ConnectionInfo>()
        .map_err(|error: ::redis::RedisError| error.to_string())?;
    let mut redis = info.redis_settings().clone();

    if !url_specifies_database(url) {
        redis = redis.set_db(connection.database);
    }
    if redis.username().is_none()
        && let Some(username) = &connection.username
    {
        redis = redis.set_username(username);
    }
    if redis.password().is_none()
        && let Some(password) = &connection.password
    {
        redis = redis.set_password(password);
    }

    Ok(info.set_redis_settings(redis))
}

/// Whether `url` names a database. TCP URLs use the path (`/0` wins, an
/// empty path doesn't). Unix URLs use the `db` query; the socket path isn't
/// a database.
fn url_specifies_database(url: &str) -> bool {
    let Some(parsed) = ::redis::parse_redis_url(url) else {
        return false;
    };

    match parsed.scheme() {
        "unix" | "redis+unix" | "valkey+unix" => parsed.query_pairs().any(|(key, _)| key == "db"),
        _ => !parsed.path().trim_start_matches('/').is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::redis::Connection;

    fn parts(database: i64) -> Connection {
        Connection {
            url: None,
            host: "127.0.0.1".to_owned(),
            port: 6379,
            username: None,
            password: None,
            database,
        }
    }

    #[test]
    fn a_url_without_a_database_uses_the_configured_one() {
        let mut connection = parts(1);
        connection.url = Some("redis://127.0.0.1:6390".to_owned());
        connection.password = Some("s3cret".to_owned());

        let info = connection_info(&connection).unwrap();

        assert_eq!(info.redis_settings().db(), 1);
        assert_eq!(info.redis_settings().password(), Some("s3cret"));
        assert!(matches!(info.addr(), ::redis::ConnectionAddr::Tcp(host, 6390) if host == "127.0.0.1"));
    }

    #[test]
    fn a_database_path_in_the_url_wins() {
        let mut connection = parts(1);
        connection.url = Some("rediss://ada:s3cret@127.0.0.1:6390/4".to_owned());
        connection.password = Some("other".to_owned());

        let info = connection_info(&connection).unwrap();

        assert_eq!(info.redis_settings().db(), 4);
        assert_eq!(info.redis_settings().username(), Some("ada"));
        assert_eq!(info.redis_settings().password(), Some("s3cret"));
        assert!(matches!(
            info.addr(),
            ::redis::ConnectionAddr::TcpTls { host, port: 6390, insecure: false, .. } if host == "127.0.0.1"
        ));
    }

    #[test]
    fn host_and_port_build_a_connection_without_a_url() {
        let mut connection = parts(2);
        connection.username = Some("ada".to_owned());

        let info = connection_info(&connection).unwrap();

        assert_eq!(info.redis_settings().db(), 2);
        assert_eq!(info.redis_settings().username(), Some("ada"));
        assert!(info.redis_settings().password().is_none());
    }

    #[test]
    fn a_bad_url_fails_before_any_connection() {
        let mut connection = parts(0);
        connection.url = Some("not a url".to_owned());

        assert!(connection_info(&connection).is_err());
    }

    #[test]
    fn a_unix_socket_uses_the_configured_database() {
        let mut connection = parts(1);
        connection.url = Some("unix:///tmp/redis.sock".to_owned());

        let info = connection_info(&connection).unwrap();

        assert_eq!(info.redis_settings().db(), 1);
        assert!(matches!(info.addr(), ::redis::ConnectionAddr::Unix(path) if path.ends_with("redis.sock")));
    }

    #[test]
    fn a_unix_socket_db_query_wins() {
        let mut connection = parts(1);
        connection.url = Some("redis+unix:///tmp/redis.sock?db=4".to_owned());

        assert_eq!(connection_info(&connection).unwrap().redis_settings().db(), 4);
    }

    #[test]
    fn ttls_round_up_and_huge_ones_have_no_expiry() {
        assert_eq!(px_millis(Duration::from_nanos(1)), Some(1));
        assert_eq!(px_millis(Duration::from_millis(1500)), Some(1500));
        assert_eq!(
            px_millis(Duration::from_millis(i64::MAX as u64 / 2)),
            Some(i64::MAX as u64 / 2)
        );
        assert_eq!(px_millis(Duration::from_millis(i64::MAX as u64 - 1000)), None);
        assert_eq!(px_millis(Duration::MAX), None);
    }

    #[test]
    fn stream_geo_and_acl_commands_are_on_the_facade() {
        #[allow(clippy::let_underscore_future)]
        fn assert_commands<C: AsyncCommands>(connection: &mut C) {
            let _ = connection.xadd::<_, _, _, _, Option<String>>("stream", "*", &[("field", "value")]);
            let _ = connection.geo_add::<_, _, usize>("places", &[(0.0, 0.0, "member")]);
            let _ = connection.acl_whoami::<String>();
        }

        let check: fn(&mut ConnectionManager) = assert_commands;
        let _ = check;
    }

    #[test]
    fn a_rustls_client_config_builds_without_installing_a_provider() {
        let _ = rustls::ClientConfig::builder();
    }

    #[tokio::test]
    async fn a_rediss_connect_installs_a_provider_when_none_is_set() {
        // `new_lazy_with_config` wants a runtime. It does not connect.
        // Another test in this process may already have installed a provider.
        // The connect still has to leave one set, whichever that is.
        let info = "rediss://127.0.0.1:1".parse::<ConnectionInfo>().unwrap();

        connect(info).unwrap();

        assert!(rustls::crypto::CryptoProvider::get_default().is_some());
    }

    #[test]
    fn missing_connections_name_the_variable() {
        let message = missing("missing", Some("REDIS_CACHE_CONNECTION"));

        assert!(message.contains("missing"), "{message}");
        assert!(message.contains("REDIS_CACHE_CONNECTION"), "{message}");
    }
}
