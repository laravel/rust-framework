#![cfg(feature = "database-sqlite")]

use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::FutureExt;
use laravel::Application;
use laravel::config::Env;
use laravel::config::database::{ConnectionConfig, Database, Source};
use laravel::context::Context;
use laravel::db::sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode};
use laravel::db::{self, DatabaseManager, sqlx::Sqlite};

fn application() -> Application {
    Application::configure()
        .with_env(Env::default())
        .with_config(|config, _| {
            config.database.default = "primary".into();
            for name in ["primary", "reporting"] {
                config
                    .database
                    .connections
                    .insert(name.into(), ConnectionConfig::new("sqlite::memory:"));
            }
        })
        .create()
}

#[test]
fn introspection_is_lazy_and_tracks_runtime_definitions() -> laravel::Result<()> {
    let manager = DatabaseManager::new(&Database::default(), ".");
    assert_eq!(manager.default_connection(), "sqlite");
    assert!(manager.connection_names().is_empty());
    manager.add_connection("invalid", ConnectionConfig::new("not a URL"));
    assert_eq!(manager.connection_names(), ["invalid"]);
    let url = |config: ConnectionConfig| match config.source {
        Source::Url(url) => url,
        _ => unreachable!("only URL sources are defined"),
    };
    let mut copy = manager.configuration("invalid")?;
    copy.source = Source::Url("changed".into());
    assert_eq!(url(manager.configuration("invalid")?), "not a URL");
    manager.purge("invalid");
    assert_eq!(url(manager.configuration("invalid")?), "not a URL");
    manager.add_connection("invalid", ConnectionConfig::new("replacement"));
    assert_eq!(url(manager.configuration("invalid")?), "replacement");
    manager.remove_connection("invalid");
    assert!(manager.configuration("invalid").is_err());
    assert_eq!(manager.supported_drivers(), ["sqlite", "mysql", "postgres"]);
    let available = manager.available_drivers();
    assert!(available.contains(&"sqlite"));
    assert_eq!(available.contains(&"mysql"), cfg!(feature = "database-mysql"));
    assert_eq!(available.contains(&"postgres"), cfg!(feature = "database-postgres"));
    Ok(())
}

#[tokio::test]
async fn defaults_restore_and_concurrent_branches_are_isolated() -> laravel::Result<()> {
    let app = application();
    let manager = app.resolve::<DatabaseManager>().await;
    let other = DatabaseManager::new(&Database::default(), ".");
    let branch = |name: &'static str| {
        let manager = &manager;
        let other = &other;
        async move {
            manager
                .using_connection(name, async {
                    tokio::task::yield_now().await;
                    assert_eq!(manager.default_connection(), name);
                    assert_eq!(manager.connection_for::<Sqlite>()?.name(), name);
                    assert_eq!(other.default_connection(), "sqlite");
                    Ok::<_, laravel::Error>(())
                })
                .await
        }
    };
    let (first, second) = tokio::join!(branch("primary"), branch("reporting"));
    first?;
    second?;
    manager
        .using_connection("reporting", async {
            manager
                .using_connection("missing", async {
                    assert!(manager.connection_for::<Sqlite>().is_err());
                })
                .await;
            assert_eq!(manager.default_connection(), "reporting");
            let panic = AssertUnwindSafe(manager.using_connection("panic", async { panic!("scope panic") }))
                .catch_unwind()
                .await;
            assert!(panic.is_err());
            assert_eq!(manager.default_connection(), "reporting");
            let timeout = tokio::time::timeout(
                Duration::from_millis(10),
                manager.using_connection("cancelled", async {
                    assert_eq!(manager.default_connection(), "cancelled");
                    std::future::pending::<()>().await;
                }),
            )
            .await;
            assert!(timeout.is_err());
            assert_eq!(manager.default_connection(), "reporting");
            manager.set_default_connection("updated");
            assert_eq!(manager.default_connection(), "reporting");
        })
        .await;
    assert_eq!(manager.default_connection(), "updated");
    Ok(())
}

#[tokio::test]
async fn shutdown_closes_all_generations_and_native_handles_without_opening_unused_definitions() -> laravel::Result<()>
{
    let app = application();
    let manager = app.resolve::<DatabaseManager>().await;
    let original = manager.connection_for::<Sqlite>()?;
    let retired = original.pool().await?;
    let lease = retired.acquire().await?;
    original.disconnect();
    let replacement = original.pool().await?;
    manager.purge("primary");
    let purged = manager.connection_for::<Sqlite>()?.pool().await?;
    manager.remove_connection("primary");
    let native = manager
        .connect_for::<Sqlite>(ConnectionConfig::new("sqlite::memory:"))?
        .pool()
        .await?;
    let mut transaction = manager.named("reporting")?.begin().await?;
    let reporting = manager.named_for::<Sqlite>("reporting")?.pool().await?;
    let mut split = ConnectionConfig::new("sqlite::memory:");
    split.read = Some(laravel::config::database::Endpoint {
        url: Some("sqlite::memory:".into()),
        ..Default::default()
    });
    manager.add_connection("split", split);
    let reader = app
        .scope(async { manager.named_for::<Sqlite>("split")?.read_pool().await })
        .await?;
    manager.add_connection("unused", ConnectionConfig::new("not a database URL"));

    let mut closing = Box::pin(manager.shutdown());
    for pool in [&retired, &replacement, &reporting, &reader] {
        assert!(pool.is_closed());
        assert!(matches!(pool.acquire().await, Err(db::sqlx::Error::PoolClosed)));
    }
    // Native pools outliving every handle of their connection belong to the application...
    for pool in [purged, native] {
        assert!(!pool.is_closed());
        pool.close().await;
    }
    assert!(
        closing.as_mut().now_or_never().is_none(),
        "outstanding leases delay completion"
    );
    drop(closing);
    original.disconnect();
    manager.reconnect("reporting")?;
    manager.add_connection("late", ConnectionConfig::new("sqlite::memory:"));
    for connection in [
        original,
        manager.named_for::<Sqlite>("reporting")?,
        manager.named_for::<Sqlite>("late")?,
    ] {
        assert!(connection.pool().await.unwrap_err().is::<db::sqlx::Error>());
    }

    // Closing admission must not interrupt a transaction that already owns its connection...
    assert_eq!(transaction.query("SELECT 42").scalar::<i64>().await?, Some(42));
    transaction.commit().await?;
    let mut waiting = Box::pin(manager.shutdown());
    assert!(
        waiting.as_mut().now_or_never().is_none(),
        "a disconnected generation remains tracked"
    );
    drop(lease);
    tokio::time::timeout(Duration::from_secs(5), waiting).await.unwrap();
    assert!(retired.size() == 0 && reporting.size() == 0);
    manager.shutdown().await;
    Ok(())
}

/// A SQLite file in WAL mode, whose `-wal` file exists only while a physical connection is open.
fn wal_database(directory: &tempfile::TempDir, name: &str) -> (ConnectionConfig, PathBuf) {
    let path = directory.path().join(format!("{name}.sqlite"));
    let options = SqliteConnectOptions::new()
        .filename(&path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal);
    (ConnectionConfig::sqlite(options), path.with_extension("sqlite-wal"))
}

async fn create_marker(connection: &db::Connection<Sqlite>) -> laravel::Result<()> {
    connection.query("CREATE TABLE marker (id INTEGER)").statement().await?;
    Ok(())
}

async fn assert_closed(wal: &Path) {
    for _ in 0..100 {
        if !wal.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{} still has an open connection", wal.display());
}

#[tokio::test]
async fn replaced_purged_and_removed_definitions_close_their_pools_once_released() -> laravel::Result<()> {
    let directory = tempfile::tempdir()?;
    let app = application();
    let manager = app.resolve::<DatabaseManager>().await;

    let (replaced, wal) = wal_database(&directory, "replaced");
    manager.add_connection("tenant", replaced);
    create_marker(&manager.named_for::<Sqlite>("tenant")?).await?;
    assert!(wal.exists());
    manager.add_connection("tenant", wal_database(&directory, "replacement").0);
    assert_closed(&wal).await;

    let (purged, wal) = wal_database(&directory, "purged");
    manager.add_connection("tenant", purged);
    let held = manager.named_for::<Sqlite>("tenant")?;
    create_marker(&held).await?;
    manager.purge("tenant");
    assert_eq!(
        held.query("SELECT COUNT(*) FROM marker").scalar::<i64>().await?,
        Some(0)
    );
    assert!(wal.exists());
    drop(held);
    assert_closed(&wal).await;

    let (removed, wal) = wal_database(&directory, "removed");
    manager.add_connection("tenant", removed);
    let connection = manager.named_for::<Sqlite>("tenant")?;
    create_marker(&connection).await?;
    let mut transaction = connection.begin().await?;
    drop(connection);
    manager.remove_connection("tenant");
    transaction.query("INSERT INTO marker (id) VALUES (1)").insert().await?;
    assert!(wal.exists());
    transaction.commit().await?;
    assert_closed(&wal).await;
    Ok(())
}

#[tokio::test]
async fn dropped_one_off_connections_close_their_pools_unless_a_native_clone_remains() -> laravel::Result<()> {
    let directory = tempfile::tempdir()?;
    let app = application();
    let manager = app.resolve::<DatabaseManager>().await;

    let (dropped, wal) = wal_database(&directory, "dropped");
    create_marker(&manager.connect_for::<Sqlite>(dropped)?).await?;
    assert_closed(&wal).await;

    let (native, wal) = wal_database(&directory, "native");
    let pool = manager.connect_for::<Sqlite>(native)?.pool().await?;
    db::sqlx::query("CREATE TABLE marker (id INTEGER)")
        .execute(&pool)
        .await?;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!pool.is_closed() && wal.exists());
    db::sqlx::query("INSERT INTO marker (id) VALUES (1)")
        .execute(&pool)
        .await?;
    drop(pool);
    assert_closed(&wal).await;
    Ok(())
}

#[tokio::test]
async fn context_snapshots_inherit_defaults_but_fresh_scopes_and_raw_tasks_do_not() -> laravel::Result<()> {
    let app = application();
    let manager = app.resolve::<DatabaseManager>().await;
    let captured = app
        .scope(async {
            manager
                .using_connection("reporting", async {
                    assert_eq!(db::connection_for::<Sqlite>()?.name(), "reporting");
                    assert_eq!(
                        laravel::task::spawn(async { db::manager().default_connection() }).await?,
                        "reporting"
                    );
                    assert_eq!(
                        laravel::task::spawn_blocking(|| db::manager().default_connection()).await?,
                        "reporting"
                    );
                    let raw_manager = app.resolve::<DatabaseManager>().await;
                    assert_eq!(
                        tokio::spawn(async move { raw_manager.default_connection() }).await?,
                        "primary"
                    );
                    app.scope(async {
                        assert_eq!(db::manager().default_connection(), "primary");
                    })
                    .await;
                    assert_eq!(db::manager().default_connection(), "reporting");
                    Ok::<_, laravel::Error>(Context::current().unwrap())
                })
                .await
        })
        .await?;
    assert_eq!(manager.default_connection(), "primary");
    captured
        .scope(async {
            assert_eq!(db::manager().default_connection(), "reporting");
        })
        .await;
    Ok(())
}
