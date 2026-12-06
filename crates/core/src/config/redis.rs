//! The `redis` configuration section, which holds the named Redis connections.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use jiff::ZonedDateTimeArithmetic;

use super::Env;
use crate::time::ExactDuration;

/// The named Redis connections, each to one server or to a cluster.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `default` | None | `default` |
/// | `connections["default"]` | `REDIS_URL`, `REDIS_DB` | `redis://127.0.0.1:6379`, database 0 |
/// | `connections["cache"]` | `REDIS_URL`, `REDIS_CACHE_DB` | `redis://127.0.0.1:6379`, database 1 |
/// | Both connections' `max_retries` | `REDIS_MAX_RETRIES` | 3 |
/// | Both connections' `backoff_base`, `backoff_cap` | `REDIS_BACKOFF_BASE`, `REDIS_BACKOFF_CAP`, in milliseconds | 100, 1000 |
///
/// The connections need the `redis` feature. Reading the configuration doesn't open any
/// connection.
///
/// ```
/// use laravel::config::redis::{ConnectionConfig, Redis};
/// use laravel::config::{self, Env};
///
/// #[config::section]
/// fn redis(env: &Env) -> Redis {
///     let mut redis = Redis::from_env(env);
///
///     redis.add_connection(
///         "reports",
///         ConnectionConfig::new("redis://reports.internal:6379").database(2),
///     );
///
///     redis
/// }
/// ```
#[derive(Debug, Clone)]
pub struct Redis {
    /// The name of the connection that `laravel::redis::default_connection()` uses.
    pub default: String,
    /// The connections, keyed by name.
    pub connections: BTreeMap<String, ConnectionConfig>,
}

const LOCAL_URL: &str = "redis://127.0.0.1:6379";

impl Default for Redis {
    fn default() -> Self {
        Self::on_server(LOCAL_URL, Some(0), Some(1))
    }
}

impl Redis {
    /// Reads the section from the environment, starting from its defaults.
    ///
    /// When `REDIS_URL` names a database, such as the `2` in `redis://redis.internal:6379/2`, both
    /// connections use that database, and `REDIS_DB` and `REDIS_CACHE_DB` are ignored.
    pub fn from_env(env: &Env) -> Self {
        let url: String = env.get("REDIS_URL").unwrap_or_else(|| LOCAL_URL.into());
        let mut redis = if selects_database(&url) {
            Self::on_server(&url, None, None)
        } else {
            let database = env.get("REDIS_DB").unwrap_or(0);
            let cache_database = env.get("REDIS_CACHE_DB").unwrap_or(1);

            Self::on_server(&url, Some(database), Some(cache_database))
        };

        let max_retries = env.get("REDIS_MAX_RETRIES");
        let milliseconds = |key: &str| env.get(key).map(Duration::from_millis);
        let (backoff_base, backoff_cap) = (milliseconds("REDIS_BACKOFF_BASE"), milliseconds("REDIS_BACKOFF_CAP"));
        for connection in redis.connections.values_mut() {
            connection.max_retries = max_retries.unwrap_or(connection.max_retries);
            connection.backoff_base = backoff_base.map_or(connection.backoff_base, Into::into);
            connection.backoff_cap = backoff_cap.map_or(connection.backoff_cap, Into::into);
        }

        redis
    }

    fn on_server(url: &str, database: Option<u32>, cache_database: Option<u32>) -> Self {
        let connection = |database: Option<u32>| ConnectionConfig {
            database,
            ..ConnectionConfig::new(url)
        };
        let mut redis = Self {
            default: "default".into(),
            connections: BTreeMap::new(),
        };
        redis.add_connection("default", connection(database));
        redis.add_connection("cache", connection(cache_database));

        redis
    }

    /// Adds a named connection, replacing any connection with the same name.
    ///
    /// ```
    /// use laravel::config::redis::{ConnectionConfig, Redis};
    ///
    /// let mut redis = Redis::default();
    /// redis.add_connection("reports", ConnectionConfig::new("redis://reports.internal:6379"));
    /// ```
    pub fn add_connection(&mut self, name: impl Into<String>, connection: ConnectionConfig) -> &mut Self {
        self.connections.insert(name.into(), connection);

        self
    }
}

fn selects_database(url: &str) -> bool {
    let Ok(url) = url::Url::parse(url) else {
        return false;
    };

    if url.scheme().ends_with("unix") {
        url.query_pairs().any(|(name, _)| name == "db")
    } else {
        !url.path().trim_matches('/').is_empty()
    }
}

/// A Redis connection: what it connects to, its database, its timeouts, and its retries.
///
/// The `Debug` output redacts the source, which may contain credentials.
///
/// ```
/// use laravel::config::redis::ConnectionConfig;
/// use laravel::time::ToSpan;
///
/// let mut connection =
///     ConnectionConfig::new("rediss://app:secret@redis.internal:6380").database(2);
///
/// connection.response_timeout = Some(10.seconds().into());
/// ```
#[derive(Debug, Clone)]
pub struct ConnectionConfig {
    /// What the connection connects to, as one server's URL or as a cluster's nodes.
    pub source: Source,
    /// The database to select instead of the URL's database. A cluster has only database 0.
    pub database: Option<u32>,
    /// How long opening a connection may take. The default is 1 second.
    pub connect_timeout: ExactDuration,
    /// How long a command may wait for its response, or `None` to wait without a limit. The
    /// default is 5 seconds.
    ///
    /// The timeout doesn't apply to [dedicated connections](crate::redis::Connection::dedicated),
    /// which blocking commands use.
    pub response_timeout: Option<ExactDuration>,
    /// How many more times opening a connection is tried before a command fails. The default is
    /// 3.
    ///
    /// On a cluster, it's how many times a command is sent again after a lost connection or a
    /// change in the cluster, such as a moved slot, and the default is 16.
    pub max_retries: usize,
    /// How long to wait before the first retry. Each later retry waits twice as long, up to
    /// [`backoff_cap`](Self::backoff_cap), and each wait adds a random jitter of up to its own
    /// length. The default is 100 milliseconds.
    ///
    /// On a cluster, each wait is a random time of at least `backoff_base`, and the default is
    /// 1.28 seconds.
    pub backoff_base: ExactDuration,
    /// The longest wait between retries, before jitter. The default is 1 second, or 655.36 seconds
    /// on a cluster.
    pub backoff_cap: ExactDuration,
}

impl ConnectionConfig {
    /// Returns a connection to one server, such as `redis://127.0.0.1:6379/0`. The application
    /// parses the URL when the connection is looked up.
    ///
    /// A `redis://` URL connects over TCP, a `rediss://` URL connects over TLS, and a URL such as
    /// `redis+unix:///path/to/redis.sock` connects over a Unix socket. The URL's path selects the
    /// database, unless [`database`](Self::database) sets it.
    pub fn new(url: impl Into<String>) -> Self {
        Self::from_source(Source::Url(url.into()))
    }

    /// Returns a connection to a Redis Cluster through any of its nodes, such as
    /// `redis://10.0.0.1:6379`.
    ///
    /// ```
    /// use laravel::config::redis::ConnectionConfig;
    ///
    /// let config = ConnectionConfig::cluster([
    ///     "redis://10.0.0.1:6379",
    ///     "redis://10.0.0.2:6379",
    /// ]);
    /// ```
    pub fn cluster(nodes: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            max_retries: 16,
            backoff_base: ExactDuration::new(Duration::from_millis(1280)),
            backoff_cap: ExactDuration::new(Duration::from_millis(655_360)),
            ..Self::from_source(Source::Cluster(nodes.into_iter().map(Into::into).collect()))
        }
    }

    const fn from_source(source: Source) -> Self {
        Self {
            source,
            database: None,
            connect_timeout: ExactDuration::new(Duration::from_secs(1)),
            response_timeout: Some(ExactDuration::new(Duration::from_secs(5))),
            max_retries: 3,
            backoff_base: ExactDuration::new(Duration::from_millis(100)),
            backoff_cap: ExactDuration::new(Duration::from_secs(1)),
        }
    }

    /// Selects a database instead of the URL's database.
    #[must_use]
    pub const fn database(mut self, database: u32) -> Self {
        self.database = Some(database);

        self
    }

    /// Sets how long opening a connection may take, such as `3.seconds()`. The default is 1
    /// second.
    #[must_use]
    pub fn connect_timeout(mut self, timeout: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.connect_timeout = crate::clock::exact_duration(timeout).into();

        self
    }

    /// Sets how long a command may wait for its response, such as `10.seconds()`. The default is
    /// 5 seconds.
    ///
    /// ```
    /// use laravel::config::redis::ConnectionConfig;
    /// use laravel::time::ToSpan;
    ///
    /// let connection = ConnectionConfig::new("redis://127.0.0.1:6379")
    ///     .connect_timeout(3.seconds())
    ///     .response_timeout(10.seconds());
    /// ```
    #[must_use]
    pub fn response_timeout(mut self, timeout: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.response_timeout = Some(crate::clock::exact_duration(timeout).into());

        self
    }

    /// Sets how many more times opening a connection is tried before a command fails. The
    /// default is 3.
    #[must_use]
    pub const fn max_retries(mut self, retries: usize) -> Self {
        self.max_retries = retries;

        self
    }

    /// Sets how long to wait before the first retry, such as `100.milliseconds()`, and the
    /// longest wait, such as `1.seconds()`. The defaults are 100 milliseconds and 1 second.
    ///
    /// ```
    /// use laravel::config::redis::ConnectionConfig;
    /// use laravel::time::ToSpan;
    ///
    /// let connection = ConnectionConfig::new("redis://127.0.0.1:6379")
    ///     .max_retries(5)
    ///     .backoff(200.milliseconds(), 2.seconds());
    /// ```
    #[must_use]
    pub fn backoff(
        mut self,
        base: impl Into<ZonedDateTimeArithmetic>,
        cap: impl Into<ZonedDateTimeArithmetic>,
    ) -> Self {
        self.backoff_base = crate::clock::exact_duration(base).into();
        self.backoff_cap = crate::clock::exact_duration(cap).into();

        self
    }
}

/// What a Redis connection connects to: one server, or a cluster.
///
/// ```
/// use laravel::config::redis::{ConnectionConfig, Source};
///
/// let mut connection = ConnectionConfig::new("redis://127.0.0.1:6379");
/// connection.source = Source::Url("rediss://app:secret@redis.internal:6380".into());
/// ```
#[derive(Clone)]
#[non_exhaustive]
pub enum Source {
    /// One server's URL, including any credentials.
    Url(String),
    /// The URLs of some of a cluster's nodes. The client discovers the rest of the cluster from
    /// these nodes.
    Cluster(Vec<String>),
}

impl fmt::Debug for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let variant = match self {
            Self::Url(_) => "Url",
            Self::Cluster(_) => "Cluster",
        };

        write!(f, "{variant}([redacted])")
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn url(config: &ConnectionConfig) -> &str {
        match &config.source {
            Source::Url(url) => url,
            Source::Cluster(_) => panic!("expected a URL source"),
        }
    }

    #[test]
    fn defaults_to_local_default_and_cache_databases() {
        let redis = Redis::from_env(&Env::default());

        assert_eq!(redis.default, "default");
        assert_eq!(url(&redis.connections["default"]), "redis://127.0.0.1:6379");
        assert_eq!(redis.connections["default"].database, Some(0));
        assert_eq!(url(&redis.connections["cache"]), "redis://127.0.0.1:6379");
        assert_eq!(redis.connections["cache"].database, Some(1));
    }

    #[test]
    fn reads_the_url_and_databases_from_the_environment() {
        let env = Env::from_iter([
            ("REDIS_URL", "redis://redis.internal:6380"),
            ("REDIS_DB", "3"),
            ("REDIS_CACHE_DB", "4"),
        ]);
        let redis = Redis::from_env(&env);

        assert_eq!(url(&redis.connections["default"]), "redis://redis.internal:6380");
        assert_eq!(redis.connections["default"].database, Some(3));
        assert_eq!(url(&redis.connections["cache"]), "redis://redis.internal:6380");
        assert_eq!(redis.connections["cache"].database, Some(4));
        assert!(env.validate().is_ok());
    }

    #[test]
    fn a_database_in_the_url_applies_to_both_connections() {
        let env = Env::from_iter([
            ("REDIS_URL", "rediss://app:secret@redis.internal:6379/3"),
            ("REDIS_DB", "4"),
            ("REDIS_CACHE_DB", "5"),
        ]);
        let redis = Redis::from_env(&env);

        assert_eq!(redis.connections["default"].database, None);
        assert_eq!(redis.connections["cache"].database, None);

        let socket = Redis::from_env(&Env::from_iter([("REDIS_URL", "redis+unix:///run/redis.sock?db=2")]));
        assert_eq!(socket.connections["cache"].database, None);

        let without = Redis::from_env(&Env::from_iter([("REDIS_URL", "redis://redis.internal:6379/")]));
        assert_eq!(without.connections["cache"].database, Some(1));
    }

    #[test]
    fn retries_keep_the_clients_defaults() {
        let redis = Redis::from_env(&Env::default());
        let cluster = ConnectionConfig::cluster(["redis://10.0.0.1:6379"]);

        for connection in [&redis.connections["default"], &redis.connections["cache"]] {
            assert_eq!(connection.max_retries, 3);
            assert_eq!(*connection.backoff_base, Duration::from_millis(100));
            assert_eq!(*connection.backoff_cap, Duration::from_secs(1));
        }
        assert_eq!(cluster.max_retries, 16);
        assert_eq!(*cluster.backoff_base, Duration::from_millis(1280));
        assert_eq!(*cluster.backoff_cap, Duration::from_millis(655_360));
    }

    #[rstest]
    #[case::without_a_database("redis://redis.internal:6379")]
    #[case::with_a_database("redis://redis.internal:6379/2")]
    fn reads_retries_and_backoff_from_the_environment(#[case] url: &str) {
        let env = Env::from_iter([
            ("REDIS_URL", url),
            ("REDIS_MAX_RETRIES", "0"),
            ("REDIS_BACKOFF_BASE", "50"),
            ("REDIS_BACKOFF_CAP", "2000"),
        ]);
        let redis = Redis::from_env(&env);

        for connection in [&redis.connections["default"], &redis.connections["cache"]] {
            assert_eq!(connection.max_retries, 0);
            assert_eq!(*connection.backoff_base, Duration::from_millis(50));
            assert_eq!(*connection.backoff_cap, Duration::from_secs(2));
        }
        assert!(env.validate().is_ok());
    }

    #[rstest]
    #[case::negative_retries("REDIS_MAX_RETRIES", "-1")]
    #[case::fractional_retries("REDIS_MAX_RETRIES", "2.5")]
    #[case::worded_base("REDIS_BACKOFF_BASE", "fast")]
    #[case::unit_in_cap("REDIS_BACKOFF_CAP", "1s")]
    fn invalid_retry_settings_are_reported_and_keep_the_defaults(#[case] key: &str, #[case] value: &str) {
        let env = Env::from_iter([(key, value)]);
        let redis = Redis::from_env(&env);
        let connection = &redis.connections["default"];

        assert_eq!(connection.max_retries, 3);
        assert_eq!(*connection.backoff_base, Duration::from_millis(100));
        assert_eq!(*connection.backoff_cap, Duration::from_secs(1));
        assert!(env.validate().unwrap_err().to_string().contains(key));
    }

    #[test]
    fn builders_set_retries_and_backoff() {
        let config = ConnectionConfig::new("redis://127.0.0.1:6379")
            .max_retries(5)
            .backoff(Duration::from_millis(200), Duration::from_secs(2));

        assert_eq!(config.max_retries, 5);
        assert_eq!(*config.backoff_base, Duration::from_millis(200));
        assert_eq!(*config.backoff_cap, Duration::from_secs(2));
    }

    #[test]
    fn debug_output_redacts_credentials() {
        let config = ConnectionConfig::new("redis://app:secret@redis.internal:6379");
        let cluster = ConnectionConfig::cluster(["redis://app:secret@10.0.0.1:6379"]);

        assert!(!format!("{config:?}").contains("secret"));
        assert!(!format!("{cluster:?}").contains("secret"));
    }
}
