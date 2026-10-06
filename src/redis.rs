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
use std::sync::Arc;
use std::time::Duration;

use ::redis::aio::ConnectionManager;

pub use ::redis::*;

use crate::config::Config;
use crate::context::Context;
use crate::error::{Error, Result};

/// How long one connection attempt waits.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// How long one command waits for a response.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(5);
/// Connection attempts before giving up. Refused connections return immediately;
/// a host that never answers can take this many timeouts.
const CONNECT_RETRIES: usize = 3;
/// The longest pause between connection attempts.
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
pub fn connection(name: &str) -> impl Future<Output = Result<ConnectionManager>> + Send {
    let caller = Caller::new();
    let name = name.to_owned();

    async move {
        let connections = caller.connections();

        match connections.get(&name) {
            Some(lazy) => lazy.manager().await,
            None => Err(Unavailable(missing(&name, None)).into()),
        }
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

    fn connections(&self) -> Connections {
        let context = Context::expect_from("laravel::redis::connection()", self.location);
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

/// One connection: its address, and the client once someone has opened it.
pub(crate) struct Lazy {
    source: Source,
    cell: tokio::sync::OnceCell<ConnectionManager>,
}

enum Source {
    Ready(ConnectionInfo),
    Failed(String),
}

impl Lazy {
    fn ready(info: ConnectionInfo) -> Self {
        Self {
            source: Source::Ready(info),
            cell: tokio::sync::OnceCell::new(),
        }
    }

    fn failed(message: String) -> Self {
        Self {
            source: Source::Failed(message),
            cell: tokio::sync::OnceCell::new(),
        }
    }

    /// The client. Concurrent first callers share one attempt, and a failed
    /// or cancelled attempt isn't kept.
    pub(crate) async fn manager(&self) -> Result<ConnectionManager> {
        let info = match &self.source {
            Source::Failed(message) => return Err(Unavailable(message.clone()).into()),
            Source::Ready(info) => info.clone(),
        };

        self.cell
            .get_or_try_init(|| connect(info))
            .await
            .cloned()
            .map_err(Error::from)
    }
}

/// Run a read once more when the connection dropped. Writes and scripts
/// must not use this: a retried `hit` would count twice.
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
    error
        .downcast_ref::<::redis::RedisError>()
        .is_some_and(|error| error.is_connection_dropped() || error.is_io_error())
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

async fn connect(info: ConnectionInfo) -> ::redis::RedisResult<ConnectionManager> {
    install_ring_provider();

    let client = ::redis::Client::open(info)?;
    let config = ::redis::aio::ConnectionManagerConfig::new()
        .set_connection_timeout(Some(CONNECT_TIMEOUT))
        .set_response_timeout(Some(RESPONSE_TIMEOUT))
        .set_number_of_retries(CONNECT_RETRIES)
        .set_max_delay(MAX_BACKOFF);

    ConnectionManager::new_with_config(client, config).await
}

/// rustls 0.23 panics on TLS if no process-wide provider is installed, and
/// again if two providers are installed. Install ring once, unless one exists.
fn install_ring_provider() {
    static INSTALL: std::sync::Once = std::sync::Once::new();

    INSTALL.call_once(|| {
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::ring::default_provider().install_default();
        }
    });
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

    if !url_has_database(url) {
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

/// Whether `url` has a `/database` path. An empty path doesn't: the configured
/// database applies. `redis://host/0` does, and that `0` wins.
fn url_has_database(url: &str) -> bool {
    let Some((_, rest)) = url.split_once("://") else {
        return false;
    };
    let rest = rest.rsplit_once('@').map_or(rest, |(_, host)| host);
    let Some((_, path)) = rest.split_once('/') else {
        return false;
    };
    let path = path.split(['?', '#']).next().unwrap_or("");

    !path.is_empty()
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
    fn missing_connections_name_the_variable() {
        let message = missing("missing", Some("REDIS_CACHE_CONNECTION"));

        assert!(message.contains("missing"), "{message}");
        assert!(message.contains("REDIS_CACHE_CONNECTION"), "{message}");
    }
}
