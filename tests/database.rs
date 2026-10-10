use std::sync::Arc;

use laravel::Application;
use laravel::config::database::ConnectionConfig;
use laravel::config::{Config, Env};
use laravel::container::Inject;
use laravel::db::{
    self, DatabaseManager,
    sqlx::{self, Row, Sqlite},
};
use laravel::testing::{MakesConsoleRequests, MakesHttpRequests};

fn memory() -> ConnectionConfig {
    let mut config = ConnectionConfig::new("sqlite::memory:");
    config.max_connections = 1;
    config
}

fn application() -> Application {
    Application::configure()
        .with_env(Env::default())
        .with_config(|config, _| {
            config.database.default = "primary".into();
            config.database.connections.insert("primary".into(), memory());
            config.database.connections.insert("reporting".into(), memory());
        })
        .create()
}

#[tokio::test]
async fn raw_queries_bind_values_and_return_rows_counts_and_insert_ids() -> laravel::Result<()> {
    let app = application();
    let manager = app.resolve::<DatabaseManager>().await;
    let connection = manager.connection::<Sqlite>()?;
    connection
        .query("CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT, active BOOLEAN)")
        .statement()
        .await?;
    let name = "O'Reilly'); DROP TABLE users; --";
    let inserted = connection
        .query("INSERT INTO users (name, active) VALUES (?, ?)")
        .bind(name)
        .bind(true)
        .insert()
        .await?;
    assert_eq!(inserted.rows_affected(), 1);
    assert_eq!(inserted.last_insert_rowid(), 1);
    connection
        .query("INSERT INTO users (name, active) VALUES (?, ?)")
        .bind("Taylor")
        .bind(false)
        .insert()
        .await?;
    let rows = connection
        .query("SELECT id, name FROM users WHERE active = ?")
        .bind(true)
        .select()
        .await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].try_get::<String, _>("name")?, name);
    assert_eq!(
        connection
            .query("UPDATE users SET active = ? WHERE name = ?")
            .bind(true)
            .bind("Taylor")
            .update()
            .await?,
        1
    );
    assert_eq!(
        connection
            .query("DELETE FROM users WHERE id = ?")
            .bind(99_i64)
            .delete()
            .await?,
        0
    );
    assert_eq!(
        connection
            .query("DELETE FROM users WHERE id = ?")
            .bind(1_i64)
            .delete()
            .await?,
        1
    );
    assert!(
        connection
            .query("SELECT * FROM users WHERE id = ?")
            .bind(1_i64)
            .select_one()
            .await?
            .is_none()
    );
    let error = connection
        .query("SELECT * FROM missing_table")
        .select()
        .await
        .unwrap_err();
    assert!(error.is::<sqlx::Error>());
    Ok(())
}

#[tokio::test]
async fn named_connections_are_isolated_and_concurrent_lookups_share_a_pool() -> laravel::Result<()> {
    let app = application();
    let manager = app.resolve::<DatabaseManager>().await;
    let primary = manager.connection::<Sqlite>()?;
    let another = manager.named::<Sqlite>("primary")?;
    let (first, second) = tokio::join!(primary.pool(), another.pool());
    assert!(std::ptr::eq(first?, second?));
    primary
        .query("CREATE TABLE records (value INTEGER)")
        .statement()
        .await?;
    primary.query("INSERT INTO records VALUES (17)").insert().await?;
    let reporting = manager.named::<Sqlite>("reporting")?;
    assert!(reporting.query("SELECT * FROM records").select().await.is_err());
    let row = another.query("SELECT value FROM records").select_one().await?.unwrap();
    assert_eq!(row.try_get::<i64, _>("value")?, 17);
    assert!(
        manager
            .named::<Sqlite>("missing")
            .unwrap_err()
            .to_string()
            .contains("missing")
    );
    manager.set_default_connection("reporting");
    assert_eq!(manager.connection::<Sqlite>()?.name(), "reporting");
    Ok(())
}

#[tokio::test]
async fn transactions_commit_rollback_and_release_the_connection_on_drop() -> laravel::Result<()> {
    let app = application();
    let connection = app.resolve::<DatabaseManager>().await.connection::<Sqlite>()?;
    connection
        .query("CREATE TABLE records (value INTEGER)")
        .statement()
        .await?;
    let mut transaction = connection.begin().await?;
    sqlx::query("INSERT INTO records VALUES (?)")
        .bind(11_i64)
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    let mut transaction = connection.begin().await?;
    sqlx::query("INSERT INTO records VALUES (?)")
        .bind(29_i64)
        .execute(&mut *transaction)
        .await?;
    transaction.rollback().await?;
    let mut transaction = connection.begin().await?;
    sqlx::query("INSERT INTO records VALUES (?)")
        .bind(43_i64)
        .execute(&mut *transaction)
        .await?;
    drop(transaction);
    let rows = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        connection.query("SELECT value FROM records").select(),
    )
    .await??;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].try_get::<i64, _>("value")?, 11);
    Ok(())
}

#[tokio::test]
async fn definitions_can_be_added_at_boot_and_runtime_without_reconfiguring_the_container() -> laravel::Result<()> {
    let app = Application::configure()
        .with_env(Env::default())
        .booted(|app| {
            app.resolve::<DatabaseManager>().add_connection("boot", memory());
        })
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get("/database", |manager: Inject<DatabaseManager>| async move {
                    manager.add_connection("runtime", memory());
                    let connection = db::named::<Sqlite>("runtime")?;
                    let row = connection
                        .query("SELECT ? AS value")
                        .bind(73_i64)
                        .select_one()
                        .await?
                        .unwrap();
                    Ok::<_, laravel::Error>(row.try_get::<i64, _>("value")?.to_string())
                });
            });
        })
        .create();
    app.get("/database").await.assert_ok().assert_see("73");
    let manager = app.resolve::<DatabaseManager>().await;
    let boot = manager.named::<Sqlite>("boot")?;
    boot.query("CREATE TABLE records (value INTEGER)").statement().await?;
    manager.add_connection("boot", memory());
    assert!(
        manager
            .named::<Sqlite>("boot")?
            .query("SELECT * FROM records")
            .select()
            .await
            .is_err()
    );
    assert!(boot.query("SELECT * FROM records").select().await.is_ok());
    let replacement = manager.named::<Sqlite>("boot")?;
    replacement
        .query("CREATE TABLE replacement (value INTEGER)")
        .statement()
        .await?;
    manager.purge("boot");
    assert!(
        manager
            .named::<Sqlite>("boot")?
            .query("SELECT * FROM replacement")
            .select()
            .await
            .is_err()
    );
    assert!(replacement.query("SELECT * FROM replacement").select().await.is_ok());
    assert!(boot.query("SELECT * FROM records").select().await.is_ok());
    boot.close().await;
    assert!(boot.query("SELECT * FROM records").select().await.is_err());
    Ok(())
}

#[tokio::test]
async fn cli_boot_and_pool_lookup_do_not_touch_the_database_and_sqlite_uses_the_base_path() -> laravel::Result<()> {
    let directory = Arc::new(tempfile::tempdir()?);
    let path = directory.path().join("lazy.sqlite");
    let base = Arc::clone(&directory);
    let app = Application::configure()
        .with_env(Env::default())
        .with_config(move |config, _| {
            config.app.base_path = base.path().to_owned();
            config
                .database
                .connections
                .insert("sqlite".into(), ConnectionConfig::new("sqlite://lazy.sqlite?mode=rwc"));
            config
                .database
                .connections
                .insert("unused".into(), ConnectionConfig::new("sqlite://missing/never.sqlite"));
        })
        .create();
    assert!(!path.exists());
    app.command("route:list --json").await.assert_successful();
    let manager = app.resolve::<DatabaseManager>().await;
    let connection = manager.connection::<Sqlite>()?;
    manager.named::<Sqlite>("unused")?.close().await;
    assert_eq!(connection.pool().await?.size(), 0);
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert!(!path.exists());
    connection
        .query("CREATE TABLE records (value INTEGER)")
        .statement()
        .await?;
    assert!(path.exists());
    assert!(manager.named::<Sqlite>("unused")?.acquire().await.is_err());
    connection.close().await;
    Ok(())
}

#[test]
fn environment_defines_only_the_named_default_and_debug_redacts_credentials() {
    let config = Config::from_env(&Env::from_iter([
        ("DB_CONNECTION", "primary"),
        ("DATABASE_URL", "postgres://user:secret@localhost/app"),
    ]));
    assert_eq!(config.database.default, "primary");
    assert_eq!(config.database.connections.len(), 1);
    assert!(!format!("{config:?}").contains("secret"));
    assert!(Config::default().database.connections.is_empty());
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
async fn unreachable_postgres_does_not_prevent_boot_or_cli_commands() -> laravel::Result<()> {
    use laravel::db::sqlx::Postgres;
    let app = Application::configure()
        .with_env(Env::from_iter([
            ("DB_CONNECTION", "primary"),
            ("DATABASE_URL", "postgres://user:password@127.0.0.1:1/app"),
        ]))
        .create();
    app.command("route:list --json").await.assert_successful();
    let connection = app.resolve::<DatabaseManager>().await.connection::<Postgres>()?;
    assert_eq!(connection.pool().await?.size(), 0);
    assert!(app.resolve::<DatabaseManager>().await.connection::<Sqlite>().is_err());
    connection.close().await;
    Ok(())
}
