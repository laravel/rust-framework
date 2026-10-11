use std::sync::Arc;

use laravel::Application;
use laravel::config::database::{ConnectionConfig, Endpoint};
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
    let physical = first?.acquire().await?;
    assert!(second?.try_acquire().is_none());
    drop(physical);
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

async fn read_write_application(sticky: bool) -> laravel::Result<(Application, tempfile::TempDir)> {
    let directory = tempfile::tempdir()?;
    let base = directory.path().to_owned();
    let app = Application::configure()
        .with_env(Env::default())
        .with_config(move |config, _| {
            config.app.base_path = base.clone();
            config.database.default = "primary".into();
            let mut database = ConnectionConfig::new("sqlite://unused/never.sqlite");
            database.write = Some(Endpoint::new("sqlite://writer.sqlite?mode=rwc"));
            database.read = Some(Endpoint::new("sqlite://reader.sqlite?mode=rwc"));
            database.sticky = sticky;
            database.max_connections = 3;
            config.database.connections.insert("primary".into(), database.clone());
            config.database.connections.insert("reporting".into(), database);
        })
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get("/read", || async {
                    Ok::<_, laravel::Error>(value(&db::connection::<Sqlite>()?).await?.to_string())
                });
                route.get("/transaction", || async {
                    let connection = db::connection::<Sqlite>()?;
                    let value = connection
                        .transaction(|tx| {
                            Box::pin(async move {
                                tx.query("UPDATE records SET value = 55 WHERE id = 1").update().await?;
                                Ok(tx
                                    .query("SELECT value FROM records WHERE id = 1")
                                    .select_one()
                                    .await?
                                    .unwrap()
                                    .try_get::<i64, _>("value")?)
                            })
                        })
                        .await?;
                    Ok::<_, laravel::Error>(value.to_string())
                });
            });
        })
        .create();
    let connection = app.resolve::<DatabaseManager>().await.connection::<Sqlite>()?;
    sqlx::raw_sql("CREATE TABLE records (id INTEGER PRIMARY KEY, value INTEGER); INSERT INTO records VALUES (1, 41)")
        .execute(&connection.pool().await?)
        .await?;
    app.scope(async {
        sqlx::raw_sql(
            "CREATE TABLE records (id INTEGER PRIMARY KEY, value INTEGER); INSERT INTO records VALUES (1, 7)",
        )
        .execute(&connection.read_pool().await?)
        .await?;
        Ok::<_, laravel::Error>(())
    })
    .await?;
    Ok((app, directory))
}

async fn value(connection: &db::Connection<Sqlite>) -> laravel::Result<i64> {
    Ok(connection
        .query("SELECT value FROM records WHERE id = 1")
        .select_one()
        .await?
        .unwrap()
        .try_get("value")?)
}

#[tokio::test]
async fn read_write_routing_sticky_and_writer_overrides_match_operation_semantics() -> laravel::Result<()> {
    let (app, _directory) = read_write_application(true).await?;
    let connection = app.resolve::<DatabaseManager>().await.connection::<Sqlite>()?;
    let prepared_before_scope = connection.query("SELECT value FROM records WHERE id = 1");
    assert_eq!(value(&connection).await?, 41);
    app.scope(async {
        assert_eq!(
            prepared_before_scope
                .select_one()
                .await?
                .unwrap()
                .try_get::<i64, _>("value")?,
            7
        );
        assert_eq!(
            connection
                .query("SELECT value FROM records WHERE id = 1")
                .use_write_connection()
                .select_one()
                .await?
                .unwrap()
                .try_get::<i64, _>("value")?,
            41
        );
        assert!(!connection.has_modified_records());
        connection.use_write_connection_when_reading(true);
        assert_eq!(value(&db::connection::<Sqlite>()?).await?, 41);
        connection.use_write_connection_when_reading(false);
        assert_eq!(value(&connection).await?, 7);

        assert_eq!(
            connection
                .query("UPDATE records SET value = 60 WHERE id = 99")
                .update()
                .await?,
            0
        );
        assert!(!connection.has_modified_records());
        assert_eq!(value(&connection).await?, 7);
        assert!(
            connection
                .query("UPDATE missing SET value = 60")
                .update()
                .await
                .is_err()
        );
        assert!(!connection.has_modified_records());
        connection
            .query("UPDATE records SET value = 60 WHERE id = 1")
            .update()
            .await?;
        assert!(connection.has_modified_records());
        assert_eq!(value(&db::connection::<Sqlite>()?).await?, 60);
        assert_eq!(value(&db::named::<Sqlite>("reporting")?).await?, 7);
        connection
            .query("UPDATE records SET value = 60 WHERE id = 99")
            .update()
            .await?;
        assert!(connection.has_modified_records());

        connection.set_record_modification_state(false);
        connection
            .query("UPDATE records SET value = 60 WHERE id = 99")
            .statement()
            .await?;
        assert!(connection.has_modified_records());
        connection.set_record_modification_state(false);
        assert!(
            connection
                .query("INSERT INTO records VALUES (1, 0)")
                .insert()
                .await
                .is_err()
        );
        assert!(connection.has_modified_records());
        connection.set_record_modification_state(false);
        connection
            .query("UPDATE records SET value = 60 WHERE id = 99")
            .unprepared()
            .await?;
        assert!(connection.has_modified_records());
        connection.set_record_modification_state(false);
        assert!(
            connection
                .query("UPDATE missing SET value = 60")
                .unprepared()
                .await
                .is_err()
        );
        assert!(!connection.has_modified_records());
        assert!(connection.query("SELECT ?").bind(1_i64).unprepared().await.is_err());
        assert_eq!(value(&connection).await?, 7);
        Ok::<_, laravel::Error>(())
    })
    .await?;
    app.scope(async {
        assert!(!connection.has_modified_records());
        assert_eq!(value(&connection).await?, 7);
        Ok::<_, laravel::Error>(())
    })
    .await?;

    let (app, _directory) = read_write_application(false).await?;
    app.scope(async {
        let connection = db::connection::<Sqlite>()?;
        connection
            .query("UPDATE records SET value = 80 WHERE id = 1")
            .update()
            .await?;
        assert!(connection.has_modified_records());
        assert_eq!(value(&connection).await?, 7);
        Ok::<_, laravel::Error>(())
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn transactions_pin_the_writer_and_savepoints_do_not_commit_the_outer_transaction() -> laravel::Result<()> {
    let (app, _directory) = read_write_application(true).await?;
    app.scope(async {
        let connection = db::connection::<Sqlite>()?;
        let mut transaction = connection.begin().await?;
        assert_eq!(
            transaction
                .query("SELECT value FROM records WHERE id = 1")
                .select_one()
                .await?
                .unwrap()
                .try_get::<i64, _>("value")?,
            41
        );
        assert_eq!(value(&connection).await?, 41);
        let mut nested = transaction.begin().await?;
        nested
            .query("UPDATE records SET value = 99 WHERE id = 1")
            .update()
            .await?;
        nested.rollback().await?;
        assert_eq!(
            transaction
                .query("SELECT value FROM records WHERE id = 1")
                .select_one()
                .await?
                .unwrap()
                .try_get::<i64, _>("value")?,
            41
        );
        let mut nested = transaction.begin().await?;
        nested
            .query("UPDATE records SET value = 88 WHERE id = 1")
            .update()
            .await?;
        nested.commit().await?;
        transaction.rollback().await?;
        assert!(connection.has_modified_records());
        assert_eq!(value(&connection).await?, 41);
        connection.set_record_modification_state(false);
        assert_eq!(value(&connection).await?, 7);

        let result = connection
            .transaction(|tx| {
                Box::pin(async move {
                    tx.query("UPDATE records SET value = 70 WHERE id = 1").update().await?;
                    Err::<(), _>(laravel::Error::msg(409, "cancel transfer"))
                })
            })
            .await;
        assert!(result.unwrap_err().to_string().contains("cancel transfer"));
        assert_eq!(value(&connection).await?, 41);
        connection.set_record_modification_state(false);
        let (started, written) = tokio::sync::oneshot::channel();
        let mut canceled = Box::pin(connection.transaction(|tx| {
            Box::pin(async move {
                tx.query("UPDATE records SET value = 90 WHERE id = 1").update().await?;
                started.send(()).unwrap();
                std::future::pending::<laravel::Result<()>>().await
            })
        }));
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            tokio::select! {
                result = &mut canceled => panic!("transaction completed before cancellation: {result:?}"),
                result = written => result.unwrap(),
            }
        })
        .await?;
        drop(canceled);
        assert_eq!(value(&connection).await?, 41);
        connection.set_record_modification_state(false);
        assert_eq!(value(&connection).await?, 7);
        Ok::<_, laravel::Error>(())
    })
    .await?;
    app.get("/transaction").await.assert_ok().assert_see("55");
    app.get("/read").await.assert_ok().assert_see("7");
    Ok(())
}

#[tokio::test]
async fn routing_is_isolated_between_concurrent_scopes_and_shared_with_inherited_tasks() -> laravel::Result<()> {
    let (app, _directory) = read_write_application(true).await?;
    let barrier = tokio::sync::Barrier::new(2);
    let (writer, reader) = tokio::join!(
        app.scope(async {
            let connection = db::connection::<Sqlite>()?;
            connection.use_write_connection_when_reading(true);
            barrier.wait().await;
            assert_eq!(value(&connection).await?, 41);
            let inherited = laravel::task::spawn(async { value(&db::connection::<Sqlite>()?).await });
            assert_eq!(inherited.await??, 41);
            Ok::<_, laravel::Error>(())
        }),
        app.scope(async {
            barrier.wait().await;
            assert_eq!(value(&db::connection::<Sqlite>()?).await?, 7);
            Ok::<_, laravel::Error>(())
        }),
    );
    writer?;
    reader?;
    Ok(())
}

#[tokio::test]
async fn disconnect_refreshes_both_pools_without_invalidating_active_transactions_or_losing_routing_state()
-> laravel::Result<()> {
    let (app, _directory) = read_write_application(true).await?;
    app.scope(async {
        let manager = db::manager();
        let connection = db::connection::<Sqlite>()?;
        let reader = connection.read_pool().await?;
        let writer = connection.pool().await?;
        let mut transaction = connection.begin().await?;
        manager.disconnect("primary");
        assert!(reader.is_closed());
        assert!(writer.is_closed());
        transaction
            .query("UPDATE records SET value = 61 WHERE id = 1")
            .update()
            .await?;
        transaction.commit().await?;
        assert_eq!(connection.pool().await?.size(), 0);
        assert_eq!(value(&connection).await?, 61);
        manager.reconnect("primary")?;
        assert!(connection.has_modified_records());
        assert_eq!(connection.pool().await?.size(), 0);
        assert_eq!(value(&connection).await?, 61);
        connection.use_write_connection_when_reading(true);
        manager.purge("primary");
        let fresh = db::connection::<Sqlite>()?;
        assert!(!fresh.has_modified_records());
        assert_eq!(value(&fresh).await?, 7);
        assert_eq!(value(&connection).await?, 61);
        manager.remove_connection("primary");
        assert!(db::connection::<Sqlite>().is_err());
        assert_eq!(value(&fresh).await?, 7);
        let on_demand = manager.connect::<Sqlite>(memory())?;
        assert_eq!(on_demand.pool().await?.size(), 0);
        assert_eq!(
            on_demand
                .query("SELECT 73 AS value")
                .select_one()
                .await?
                .unwrap()
                .try_get::<i64, _>("value")?,
            73
        );
        connection.close().await;
        assert!(value(&connection).await.is_err());
        connection.disconnect();
        assert_eq!(value(&connection).await?, 61);
        Ok::<_, laravel::Error>(())
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn configured_reader_failures_do_not_fall_back_to_the_writer_and_unused_sides_remain_lazy() -> laravel::Result<()>
{
    let app = Application::configure()
        .with_env(Env::default())
        .with_config(|config, _| {
            let mut database = memory();
            database.read = Some(Endpoint::new("sqlite://missing/reader.sqlite"));
            config.database.connections.insert("sqlite".into(), database);
        })
        .create();
    app.command("route:list --json").await.assert_successful();
    app.scope(async {
        let connection = db::connection::<Sqlite>()?;
        assert_eq!(connection.pool().await?.size(), 0);
        assert_eq!(connection.read_pool().await?.size(), 0);
        assert!(connection.query("SELECT 1").select().await.is_err());
        assert_eq!(connection.pool().await?.size(), 0);
        assert_eq!(
            connection
                .query("SELECT 23 AS value")
                .use_write_connection()
                .select_one()
                .await?
                .unwrap()
                .try_get::<i64, _>("value")?,
            23
        );
        let mut config = memory();
        config.read = Some(Endpoint::new("postgres://unused:secret@localhost/app"));
        db::manager().add_connection("wrong-reader", config);
        let wrong_reader = db::named::<Sqlite>("wrong-reader")?;
        assert!(wrong_reader.read_pool().await.is_err());
        assert!(
            wrong_reader
                .query("SELECT 1")
                .use_write_connection()
                .select()
                .await
                .is_ok()
        );
        Ok::<_, laravel::Error>(())
    })
    .await?;
    Ok(())
}

#[test]
fn environment_defines_only_the_named_default_and_debug_redacts_credentials() {
    let mut config = Config::from_env(&Env::from_iter([
        ("DB_CONNECTION", "primary"),
        ("DATABASE_URL", "postgres://user:secret@localhost/app"),
    ]));
    assert_eq!(config.database.default, "primary");
    assert_eq!(config.database.connections.len(), 1);
    let primary = config.database.connections.get_mut("primary").unwrap();
    primary.read = Some(Endpoint::new("postgres://reader:reader-secret@localhost/app"));
    primary.write = Some(Endpoint::new("postgres://writer:writer-secret@localhost/app"));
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
