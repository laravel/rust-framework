//! Named database connections and their pool settings.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use super::Env;

/// Database configuration. No database is opened while reading configuration.
///
/// ```
/// use laravel::config::database::{Database, ConnectionConfig};
/// let mut database = Database::default();
/// database.connections.insert("reporting".into(), ConnectionConfig::new("sqlite::memory:"));
/// ```
#[derive(Debug, Clone)]
pub struct Database {
    /// The default connection name, read from `DB_CONNECTION`.
    pub default: String,
    /// Connection definitions, keyed by arbitrary application-defined names.
    pub connections: BTreeMap<String, ConnectionConfig>,
}

impl Default for Database {
    fn default() -> Self {
        Self {
            default: "sqlite".into(),
            connections: BTreeMap::new(),
        }
    }
}

impl Database {
    /// Overlay `DB_CONNECTION` and `DATABASE_URL`; the URL defines the default connection.
    pub fn from_env(env: &Env) -> Self {
        let mut database = Self::default();
        database.default = env.get("DB_CONNECTION").unwrap_or(database.default);
        if let Some(url) = env.get::<String>("DATABASE_URL") {
            database
                .connections
                .insert(database.default.clone(), ConnectionConfig::new(url));
        }

        database
    }
}

/// A SQLx connection URL and pool settings. Debug output never includes the URL.
#[derive(Clone)]
pub struct ConnectionConfig {
    /// Driver URL, including credentials when needed. SQLite paths are relative to the app base path.
    pub url: String,
    /// Maximum simultaneous connections per host pool. Defaults to five; use one for in-memory SQLite.
    pub max_connections: u32,
    /// Maximum time spent acquiring from each host pool, including opening a connection.
    pub acquire_timeout: Duration,
    /// How long an unused physical connection may remain in the pool.
    pub idle_timeout: Option<Duration>,
    /// Maximum lifetime of a physical connection.
    pub max_lifetime: Option<Duration>,
    /// Writer overrides. Unspecified values inherit the main connection URL and pool settings.
    pub write: Option<Endpoint>,
    /// Reader overrides. Without a reader, all operations use the writer.
    pub read: Option<Endpoint>,
    /// Route subsequent reads to the writer after this scope has modified records.
    pub sticky: bool,
}

impl ConnectionConfig {
    /// Define a lazy connection. This does not parse the URL or create a pool.
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            max_connections: 5,
            acquire_timeout: Duration::from_secs(30),
            idle_timeout: Some(Duration::from_secs(600)),
            max_lifetime: Some(Duration::from_secs(1800)),
            write: None,
            read: None,
            sticky: false,
        }
    }
}

impl fmt::Debug for ConnectionConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectionConfig")
            .field("url", &"[redacted]")
            .field("max_connections", &self.max_connections)
            .field("acquire_timeout", &self.acquire_timeout)
            .field("idle_timeout", &self.idle_timeout)
            .field("max_lifetime", &self.max_lifetime)
            .field("write", &self.write)
            .field("read", &self.read)
            .field("sticky", &self.sticky)
            .finish()
    }
}

/// Overrides for one side of a logical connection. Pool settings are shared by both sides.
///
/// ```
/// use laravel::config::database::{ConnectionConfig, Endpoint};
/// let mut connection = ConnectionConfig::new("postgres://user:password@primary/app");
/// connection.read = Some(Endpoint::hosts(["replica-1", "replica-2"]));
/// connection.sticky = true;
/// ```
#[derive(Clone, Default)]
pub struct Endpoint {
    /// A complete replacement URL. `None` inherits the main URL, including its credentials and options.
    pub url: Option<String>,
    /// PostgreSQL/MySQL host overrides, attempted in randomized order during acquisition.
    /// An empty list uses the URL's host. Ports, credentials, database and options are inherited.
    pub hosts: Vec<String>,
}

impl Endpoint {
    /// Override the complete URL, keeping the logical connection's pool settings.
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: Some(url.into()),
            hosts: Vec::new(),
        }
    }

    /// Use multiple candidate hosts with the inherited URL's credentials and options.
    pub fn hosts(hosts: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            url: None,
            hosts: hosts.into_iter().map(Into::into).collect(),
        }
    }
}

impl fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Endpoint")
            .field("url", &self.url.as_ref().map(|_| "[redacted]"))
            .field("hosts", &self.hosts)
            .finish()
    }
}
