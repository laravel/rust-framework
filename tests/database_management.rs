#![cfg(feature = "database-sqlite")]

use std::panic::AssertUnwindSafe;
use std::time::Duration;

use futures_util::FutureExt;
use laravel::Application;
use laravel::config::Env;
use laravel::config::database::{ConnectionConfig, Database};
use laravel::context::Context;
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
    let mut copy = manager.configuration("invalid")?;
    copy.url = "changed".into();
    assert_eq!(manager.configuration("invalid")?.url, "not a URL");
    manager.purge("invalid");
    assert_eq!(manager.configuration("invalid")?.url, "not a URL");
    manager.add_connection("invalid", ConnectionConfig::new("replacement"));
    assert_eq!(manager.configuration("invalid")?.url, "replacement");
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
