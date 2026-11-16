#![cfg(feature = "database-sqlite")]

use std::path::Path;
use std::time::Duration;

use laravel::config::Env;
use laravel::config::database::{ConnectionConfig, Database, Endpoint, Source};
use laravel::db::sqlx::{self, Row, Sqlite, sqlite::SqliteConnectOptions};
use laravel::db::{Backend, DatabaseManager, Driver};

fn manager() -> DatabaseManager {
    DatabaseManager::new(&Database::default(), "/tmp")
}

#[tokio::test]
async fn initialization_runs_on_each_physical_connection_and_replacement() -> laravel::Result<()> {
    let connection = manager()
        .connect(
            ConnectionConfig::sqlite(SqliteConnectOptions::new().in_memory(true))
                .initialize("CREATE TEMP TABLE session_policy (value INTEGER)")
                .initialize("INSERT INTO session_policy VALUES (42)"),
        )?
        .typed::<Sqlite>()?;
    let mut first = connection.acquire().await?;
    let mut second = connection.acquire().await?;
    for lease in [&mut first, &mut second] {
        let row = sqlx::query("SELECT value FROM session_policy")
            .fetch_one(&mut **lease)
            .await?;
        assert_eq!(row.try_get::<i64, _>(0)?, 42);
    }
    first.close().await?;
    let mut replacement = connection.acquire().await?;
    assert_eq!(
        sqlx::query("SELECT value FROM session_policy")
            .fetch_one(&mut *replacement)
            .await?
            .try_get::<i64, _>(0)?,
        42
    );
    Ok(())
}

#[tokio::test]
async fn endpoint_url_replaces_native_options_but_keeps_initialization() -> laravel::Result<()> {
    let mut config = ConnectionConfig::sqlite(SqliteConnectOptions::new().filename("missing/native.sqlite"))
        .initialize("PRAGMA cache_size = 1234");
    config.write = Some(Endpoint::new("sqlite::memory:"));
    let connection = manager().connect(config)?.typed::<Sqlite>()?;
    let row = sqlx::query("PRAGMA cache_size")
        .fetch_one(&mut *connection.acquire().await?)
        .await?;
    assert_eq!(row.try_get::<i64, _>(0)?, 1234);
    Ok(())
}

#[test]
fn native_paths_are_relative_to_base_and_hosts_are_rejected() -> laravel::Result<()> {
    let config = ConnectionConfig::sqlite(SqliteConnectOptions::new().filename("app.sqlite"));
    let options = Sqlite::options(&config.source, Path::new("/application"), None)?;
    assert_eq!(options.get_filename(), Path::new("/application/app.sqlite"));
    assert!(Sqlite::options(&config.source, Path::new("/application"), Some("host")).is_err());
    Ok(())
}

#[tokio::test]
async fn typed_options_select_their_driver() -> laravel::Result<()> {
    let manager = manager();
    let connection = manager.connect(ConnectionConfig::sqlite(SqliteConnectOptions::new().in_memory(true)))?;
    assert_eq!(connection.driver(), Driver::Sqlite);
    assert_eq!(connection.query("SELECT 1").scalar::<i64>().await?, Some(1));
    #[cfg(feature = "database-postgres")]
    assert!(
        manager
            .connect(ConnectionConfig::postgres(Default::default()))?
            .typed::<Sqlite>()
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn failed_initialization_never_leases_a_connection() -> laravel::Result<()> {
    let mut config = ConnectionConfig::new("sqlite::memory:").initialize("SELECT * FROM missing_session_table");
    config.acquire_timeout = Duration::from_millis(100).into();
    let connection = manager().connect(config)?.typed::<Sqlite>()?;
    assert!(connection.acquire().await.is_err());
    Ok(())
}

#[test]
fn debug_redacts_native_options_and_initialization() {
    let config = ConnectionConfig::sqlite(SqliteConnectOptions::new().filename("secret-file"))
        .initialize("SELECT 'secret-session-value'");
    let debug = format!("{config:?}");
    assert!(!debug.contains("secret"));
}

#[cfg(feature = "database-postgres")]
#[test]
fn postgres_native_options_inherit_everything_except_host() -> laravel::Result<()> {
    use sqlx::postgres::PgConnectOptions;
    let config = ConnectionConfig::postgres(
        PgConnectOptions::new()
            .host("primary")
            .port(5433)
            .username("user")
            .password("secret")
            .database("app"),
    );
    let options = sqlx::Postgres::options(&config.source, Path::new("/"), Some("replica"))?;
    assert_eq!(options.get_host(), "replica");
    assert_eq!(options.get_port(), 5433);
    assert_eq!(options.get_username(), "user");
    assert_eq!(options.get_database(), Some("app"));
    assert!(Sqlite::options(&config.source, Path::new("/"), None).is_err());
    assert!(!format!("{config:?}").contains("secret"));
    Ok(())
}

#[cfg(feature = "database-mysql")]
#[test]
fn mysql_native_options_inherit_everything_except_host() -> laravel::Result<()> {
    use sqlx::mysql::MySqlConnectOptions;
    let config = ConnectionConfig::mysql(
        MySqlConnectOptions::new()
            .host("primary")
            .port(3307)
            .username("user")
            .password("secret")
            .database("app"),
    );
    let options = sqlx::MySql::options(&config.source, Path::new("/"), Some("replica"))?;
    assert_eq!(options.get_host(), "replica");
    assert_eq!(options.get_port(), 3307);
    assert_eq!(options.get_username(), "user");
    assert_eq!(options.get_database(), Some("app"));
    assert!(Sqlite::options(&config.source, Path::new("/"), None).is_err());
    assert!(!format!("{config:?}").contains("secret"));
    Ok(())
}

#[cfg(feature = "database-mysql")]
#[test]
fn the_source_tells_mysql_and_mariadb_apart() -> laravel::Result<()> {
    use sqlx::mysql::MySqlConnectOptions;

    let driver = |config: ConnectionConfig| manager().connect(config).map(|connection| connection.driver());
    assert_eq!(
        driver(ConnectionConfig::new("mysql://app@localhost/app"))?,
        Driver::MySql
    );
    assert_eq!(
        driver(ConnectionConfig::new("mariadb://app@localhost/app"))?,
        Driver::MariaDb
    );
    assert_eq!(
        driver(ConnectionConfig::mysql(MySqlConnectOptions::new()))?,
        Driver::MySql
    );
    assert_eq!(
        driver(ConnectionConfig::mariadb(MySqlConnectOptions::new()))?,
        Driver::MariaDb
    );
    Ok(())
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
async fn every_sqlx_url_scheme_selects_its_driver() -> laravel::Result<()> {
    use laravel::Application;
    use laravel::db::{self, sqlx::MySql};

    let app = Application::configure()
        .replace_env(Env::from_iter([
            ("DB_CONNECTION", "primary"),
            ("DATABASE_URL", "mariadb://app:secret@127.0.0.1:1/app"),
        ]))
        .create();

    app.scope(async || {
        assert_eq!(db::default_connection()?.driver(), Driver::MariaDb);
        db::default_connection_for::<MySql>()?;
        Ok(())
    })
    .await
}

#[test]
fn database_url_replaces_the_default_connection_s_url_and_keeps_its_settings() {
    let env = Env::from_iter([("DB_CONNECTION", "primary"), ("DATABASE_URL", "sqlite::memory:")]);
    let mut database = Database::from_env(&env);
    let mut primary = ConnectionConfig::new("postgres://primary/app");
    primary.max_connections = 20;
    database
        .add_connection("primary", primary)
        .add_connection("reporting", ConnectionConfig::new("postgres://reporting/app"))
        .apply_env(&env);

    let url = |name: &str| match &database.connections[name].source {
        Source::Url(url) => url.clone(),
        _ => unreachable!("connections here are URLs"),
    };
    assert_eq!(url("primary"), "sqlite::memory:");
    assert_eq!(database.connections["primary"].max_connections, 20);
    assert_eq!(url("reporting"), "postgres://reporting/app");
}

#[test]
fn db_max_connections_sizes_only_the_default_connection_s_pool() {
    let env = Env::from_iter([("DB_CONNECTION", "primary"), ("DB_MAX_CONNECTIONS", "25")]);
    let mut database = Database::from_env(&env);
    database
        .add_connection("primary", ConnectionConfig::new("postgres://primary/app"))
        .add_connection("reporting", ConnectionConfig::new("postgres://reporting/app"))
        .apply_env(&env);

    assert_eq!(database.connections["primary"].max_connections, 25);
    assert_eq!(database.connections["reporting"].max_connections, 10);

    let env = Env::from_iter([("DATABASE_URL", "sqlite::memory:"), ("DB_MAX_CONNECTIONS", "3")]);
    assert_eq!(Database::from_env(&env).connections["postgres"].max_connections, 3);
}
