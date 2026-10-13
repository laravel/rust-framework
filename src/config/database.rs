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
/// database.add_connection("reporting", ConnectionConfig::new("sqlite::memory:"));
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
            let name = database.default.clone();
            database.add_connection(name, ConnectionConfig::new(url));
        }

        database
    }

    /// Add a named connection, replacing any connection with the same name.
    ///
    /// ```
    /// use laravel::config::database::{ConnectionConfig, Database};
    ///
    /// let mut database = Database::default();
    /// database.add_connection("reporting", ConnectionConfig::new("sqlite://storage/app/reporting.sqlite?mode=rwc"));
    /// ```
    pub fn add_connection(&mut self, name: impl Into<String>, connection: ConnectionConfig) -> &mut Self {
        self.connections.insert(name.into(), connection);

        self
    }
}

/// A `SQLx` connection definition and pool settings. Debug output redacts credentials and initialization SQL.
///
/// Native options replace the main URL completely, rather than merging with it. An endpoint URL
/// replaces both the main URL and native options; endpoint hosts then override only the host.
/// SQLite filenames, including native filenames, resolve against the application base path.
#[derive(Clone)]
pub struct ConnectionConfig {
    /// Driver URL, including credentials when needed. SQLite paths are relative to the app base path.
    pub url: String,
    /// Native driver options, used instead of parsing `url`. Keep `url`'s scheme consistent with the driver.
    pub native_options: Option<NativeOptions>,
    /// Trusted session initialization, executed in order on every newly opened physical connection.
    /// This is not run on each checkout and does not undo session changes made by application queries.
    /// Failures discard the connection; `SQLx` retries within the acquisition timeout.
    /// Never construct these statements from request input. Dynamic trusted configuration requires
    /// an explicit `sqlx::AssertSqlSafe`; ordinary runtime strings are not accepted.
    #[cfg(feature = "database")]
    pub init_sql: Vec<sqlx::SqlStr>,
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
            native_options: None,
            #[cfg(feature = "database")]
            init_sql: Vec::new(),
            max_connections: 5,
            acquire_timeout: Duration::from_secs(30),
            idle_timeout: Some(Duration::from_secs(600)),
            max_lifetime: Some(Duration::from_mins(30)),
            write: None,
            read: None,
            sticky: false,
        }
    }

    /// Define a lazy SQLite connection using `SQLx`'s typed options.
    ///
    /// ```
    /// # #[cfg(feature = "database-sqlite")] {
    /// use laravel::config::database::ConnectionConfig;
    /// use laravel::db::sqlx::sqlite::SqliteConnectOptions;
    /// let config = ConnectionConfig::sqlite(SqliteConnectOptions::new().filename("app.sqlite").create_if_missing(true));
    /// # }
    /// ```
    #[cfg(feature = "database-sqlite")]
    #[must_use]
    pub fn sqlite(options: sqlx::sqlite::SqliteConnectOptions) -> Self {
        let mut config = Self::new("sqlite:");
        config.native_options = Some(NativeOptions::Sqlite(options));
        config
    }

    /// Define a lazy PostgreSQL connection using `SQLx`'s typed options (including TLS and startup options).
    ///
    /// ```
    /// # #[cfg(feature = "database-postgres")] {
    /// use laravel::config::database::ConnectionConfig;
    /// use laravel::db::sqlx::postgres::PgConnectOptions;
    /// let config = ConnectionConfig::postgres(PgConnectOptions::new().host("localhost").database("app"));
    /// # }
    /// ```
    #[cfg(feature = "database-postgres")]
    #[must_use]
    pub fn postgres(options: sqlx::postgres::PgConnectOptions) -> Self {
        let mut config = Self::new("postgres://");
        config.native_options = Some(NativeOptions::Postgres(options));
        config
    }

    /// Define a lazy MySQL connection using `SQLx`'s typed options (including TLS, charset and collation).
    ///
    /// ```
    /// # #[cfg(feature = "database-mysql")] {
    /// use laravel::config::database::ConnectionConfig;
    /// use laravel::db::sqlx::mysql::MySqlConnectOptions;
    /// let config = ConnectionConfig::mysql(MySqlConnectOptions::new().host("localhost").database("app"));
    /// # }
    /// ```
    #[cfg(feature = "database-mysql")]
    #[must_use]
    pub fn mysql(options: sqlx::mysql::MySqlConnectOptions) -> Self {
        let mut config = Self::new("mysql://");
        config.native_options = Some(NativeOptions::MySql(options));
        config
    }

    /// Append trusted session SQL for every new physical connection, including replacements.
    ///
    /// ```
    /// # #[cfg(feature = "database-sqlite")] {
    /// use laravel::config::database::ConnectionConfig;
    /// let config = ConnectionConfig::new("sqlite::memory:").initialize("PRAGMA foreign_keys = ON");
    /// # }
    /// ```
    #[cfg(feature = "database")]
    #[must_use]
    pub fn initialize(mut self, sql: impl sqlx::SqlSafeStr) -> Self {
        self.init_sql.push(sql.into_sql_str());
        self
    }
}

/// Built-in `SQLx` connect options. Variants are available only with their driver feature.
/// Use `ConnectionConfig::sqlite`, `postgres`, or `mysql` to keep the driver scheme consistent.
/// Debug never exposes driver credentials or session settings.
#[derive(Clone)]
#[non_exhaustive]
pub enum NativeOptions {
    /// SQLite pragmas, file and connection settings.
    #[cfg(feature = "database-sqlite")]
    Sqlite(sqlx::sqlite::SqliteConnectOptions),
    /// PostgreSQL credentials, TLS and startup settings.
    #[cfg(feature = "database-postgres")]
    Postgres(sqlx::postgres::PgConnectOptions),
    /// MySQL credentials, TLS, charset and connection settings.
    #[cfg(feature = "database-mysql")]
    MySql(sqlx::mysql::MySqlConnectOptions),
}

impl fmt::Debug for NativeOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("NativeOptions([redacted])")
    }
}

impl fmt::Debug for ConnectionConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectionConfig")
            .field("url", &"[redacted]")
            .field("native_options", &self.native_options)
            .field("init_sql", &"[redacted]")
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
    /// A complete replacement URL, discarding native options. `None` inherits the main URL or native options.
    pub url: Option<String>,
    /// PostgreSQL/MySQL host overrides, attempted in randomized order during acquisition.
    /// An empty list uses the configured host. Ports, credentials, database and options are inherited.
    pub hosts: Vec<String>,
}

impl Endpoint {
    /// Override the complete URL and native options, keeping pool settings and initialization SQL.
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
