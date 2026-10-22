//! The `database` configuration section: named connections and their pool settings.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use super::Env;

/// The database: any number of named connections, each to SQLite, PostgreSQL or MySQL.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `default` | `DB_CONNECTION` | `postgres` |
/// | `connections` | `DATABASE_URL`, for the default connection | none |
///
/// Reading configuration opens no database.
///
/// ```
/// use laravel::config::Env;
/// use laravel::config::database::{ConnectionConfig, Database};
///
/// pub fn config(env: &Env) -> Database {
///     let mut database = Database::from_env(env);
///
///     database.add_connection("reporting", ConnectionConfig::new("sqlite://storage/app/reporting.sqlite?mode=rwc"));
///
///     database
/// }
/// ```
#[derive(Debug, Clone)]
pub struct Database {
    /// The name of the connection the `laravel::db` helpers use.
    pub default: String,
    /// Connection definitions, keyed by arbitrary application-defined names.
    pub connections: BTreeMap<String, ConnectionConfig>,
}

impl Default for Database {
    fn default() -> Self {
        Self {
            default: "postgres".into(),
            connections: BTreeMap::new(),
        }
    }
}

impl Database {
    /// Read the section from the environment, over its defaults.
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

/// A connection: what it connects to, the SQL that starts each session, and its pool settings.
///
/// Debug output redacts the source, which may contain credentials, and the initialization SQL.
///
/// ```
/// use laravel::config::database::ConnectionConfig;
///
/// let mut connection = ConnectionConfig::new("postgres://app:secret@localhost/app");
/// connection.max_connections = 20;
/// ```
#[derive(Clone)]
pub struct ConnectionConfig {
    /// What the connection connects to: a URL, or `SQLx`'s typed options.
    pub source: Source,
    /// Trusted SQL run on every new physical connection, added with [`initialize`](Self::initialize).
    pub init_sql: Vec<sqlx::SqlStr>,
    /// The most physical connections each host's pool opens. Defaults to 5. Use 1 for in-memory SQLite.
    pub max_connections: u32,
    /// How long acquiring a connection from each host's pool may take, including opening it. Defaults to 30
    /// seconds. A host that refuses connections fails at once rather than waiting this long.
    pub acquire_timeout: Duration,
    /// How long an unused physical connection stays open. Defaults to 10 minutes.
    pub idle_timeout: Option<Duration>,
    /// How long the pool uses a physical connection before replacing it. Defaults to 30 minutes.
    pub max_lifetime: Option<Duration>,
    /// Where writes go, instead of the connection's source.
    pub write: Option<Endpoint>,
    /// Where reads go. Without a reader, reads use the writer.
    pub read: Option<Endpoint>,
    /// Whether reads use the writer once the current request, command or scope has written.
    pub sticky: bool,
}

impl ConnectionConfig {
    /// A connection to a URL. Laravel Omega parses the URL and creates a pool when the connection is used.
    pub fn new(url: impl Into<String>) -> Self {
        Self::from_source(Source::Url(url.into()))
    }

    /// A SQLite connection using `SQLx`'s typed options.
    ///
    /// ```
    /// # #[cfg(feature = "database-sqlite")] {
    /// use laravel::config::database::ConnectionConfig;
    /// use laravel::db::sqlx::sqlite::SqliteConnectOptions;
    ///
    /// let config = ConnectionConfig::sqlite(SqliteConnectOptions::new().filename("app.sqlite").create_if_missing(true));
    /// # }
    /// ```
    #[cfg(feature = "database-sqlite")]
    #[must_use]
    pub const fn sqlite(options: sqlx::sqlite::SqliteConnectOptions) -> Self {
        Self::from_source(Source::Sqlite(options))
    }

    /// A PostgreSQL connection using `SQLx`'s typed options.
    ///
    /// ```
    /// # #[cfg(feature = "database-postgres")] {
    /// use laravel::config::database::ConnectionConfig;
    /// use laravel::db::sqlx::postgres::PgConnectOptions;
    ///
    /// let config = ConnectionConfig::postgres(PgConnectOptions::new().host("localhost").database("app"));
    /// # }
    /// ```
    #[cfg(feature = "database-postgres")]
    #[must_use]
    pub const fn postgres(options: sqlx::postgres::PgConnectOptions) -> Self {
        Self::from_source(Source::Postgres(options))
    }

    /// A MySQL or MariaDB connection using `SQLx`'s typed options.
    ///
    /// ```
    /// # #[cfg(feature = "database-mysql")] {
    /// use laravel::config::database::ConnectionConfig;
    /// use laravel::db::sqlx::mysql::MySqlConnectOptions;
    ///
    /// let config = ConnectionConfig::mysql(MySqlConnectOptions::new().host("localhost").database("app"));
    /// # }
    /// ```
    #[cfg(feature = "database-mysql")]
    #[must_use]
    pub const fn mysql(options: sqlx::mysql::MySqlConnectOptions) -> Self {
        Self::from_source(Source::MySql(options))
    }

    const fn from_source(source: Source) -> Self {
        Self {
            source,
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

    /// Run trusted SQL on every new physical connection, after the SQL added before it.
    ///
    /// The SQL runs when a connection opens, including one replacing a lost connection, not on each
    /// checkout. The pool discards a connection whose initialization fails and opens another within
    /// the acquire timeout. SQL that isn't a literal needs `sqlx::AssertSqlSafe`. Never build that
    /// SQL from user input.
    ///
    /// ```
    /// use laravel::config::database::ConnectionConfig;
    ///
    /// let config = ConnectionConfig::new("sqlite::memory:").initialize("PRAGMA foreign_keys = ON");
    /// ```
    #[must_use]
    pub fn initialize(mut self, sql: impl sqlx::SqlSafeStr) -> Self {
        self.init_sql.push(sql.into_sql_str());

        self
    }
}

impl fmt::Debug for ConnectionConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectionConfig")
            .field("source", &self.source)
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

/// What a connection connects to: a URL, or `SQLx`'s typed options for one driver.
///
/// A URL's scheme selects its driver: `sqlite:`, `postgres://` or `postgresql://`, and `mysql://`
/// or `mariadb://`. SQLite paths, including typed options' filenames, are relative to the application's
/// base path. Variants for typed options need their driver's feature.
///
/// ```
/// use laravel::config::database::{ConnectionConfig, Source};
///
/// let mut connection = ConnectionConfig::new("sqlite::memory:");
/// connection.source = Source::Url("postgres://app:secret@localhost/app".into());
/// ```
#[allow(
    clippy::large_enum_variant,
    reason = "fires only for some driver features; settings are built once at boot, so boxing would only cost callers"
)]
#[derive(Clone)]
#[non_exhaustive]
pub enum Source {
    /// A URL, such as `postgres://app:secret@localhost/app`, including any credentials.
    Url(String),
    /// `SQLx`'s typed SQLite options: the file, pragmas and connection settings.
    #[cfg(feature = "database-sqlite")]
    Sqlite(sqlx::sqlite::SqliteConnectOptions),
    /// `SQLx`'s typed PostgreSQL options: credentials, TLS and startup settings.
    #[cfg(feature = "database-postgres")]
    Postgres(sqlx::postgres::PgConnectOptions),
    /// `SQLx`'s typed MySQL options: credentials, TLS, charset and connection settings.
    #[cfg(feature = "database-mysql")]
    MySql(sqlx::mysql::MySqlConnectOptions),
}

impl fmt::Debug for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let variant = match self {
            Self::Url(_) => "Url",
            #[cfg(feature = "database-sqlite")]
            Self::Sqlite(_) => "Sqlite",
            #[cfg(feature = "database-postgres")]
            Self::Postgres(_) => "Postgres",
            #[cfg(feature = "database-mysql")]
            Self::MySql(_) => "MySql",
        };

        write!(f, "{variant}([redacted])")
    }
}

/// Where one side of a connection, its reads or its writes, connects instead of the connection's source.
///
/// `url` replaces the source, and `hosts` replaces its host, keeping its credentials, database and
/// options. Either can be used alone. With both, the hosts replace the URL's host. Both sides share
/// the connection's pool settings and initialization SQL.
///
/// ```
/// use laravel::config::database::{ConnectionConfig, Endpoint};
///
/// let mut connection = ConnectionConfig::new("postgres://app:secret@primary/app");
/// connection.read = Some(Endpoint::hosts(["replica-1", "replica-2"]));
/// connection.sticky = true;
/// ```
#[derive(Clone, Default)]
pub struct Endpoint {
    /// A URL to connect to instead of the connection's source.
    pub url: Option<String>,
    /// PostgreSQL or MySQL hosts to connect to instead of the source's, tried in random order.
    pub hosts: Vec<String>,
}

impl Endpoint {
    /// Connect to another URL, such as one with different credentials.
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: Some(url.into()),
            hosts: Vec::new(),
        }
    }

    /// Connect to other hosts, keeping the source's credentials, database and options.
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
