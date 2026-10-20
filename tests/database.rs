use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use laravel::Application;
use laravel::config::database::{ConnectionConfig, Endpoint};
use laravel::config::{Config, Env};
use laravel::container::Inject;
use laravel::db::{
    self, DatabaseManager,
    sqlx::{self, Row, Sqlite},
};
use laravel::testing::{MakesConsoleRequests, MakesHttpRequests};

#[cfg(feature = "database-postgres")]
use super::postgres_proxy;

fn memory() -> ConnectionConfig {
    let mut config = ConnectionConfig::new("sqlite::memory:");
    config.max_connections = 1;
    config
}

fn application() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.database.default = "primary".into();
            config.database.connections.insert("primary".into(), memory());
            config.database.connections.insert("reporting".into(), memory());
        })
        .create()
}

#[tokio::test]
async fn connection_events_follow_logical_identity_not_handle_lookups() -> laravel::Result<()> {
    use laravel::db::events::ConnectionEstablished;

    application()
        .scope(async {
            let events = laravel::event::fake().only::<ConnectionEstablished>();
            let connection = db::connection_for::<Sqlite>()?;
            let cloned = connection.clone();
            assert_eq!(connection.name(), cloned.name());
            let _same = db::connection_for::<Sqlite>()?;
            let _other = db::manager().named_for::<Sqlite>("reporting")?;
            events.assert_dispatched_times::<ConnectionEstablished>(2);
            events.assert_dispatched_where::<ConnectionEstablished>(|event| {
                event.connection == "primary" && event.driver == "SQLite"
            });
            db::manager().purge("primary");
            let _replacement = db::connection_for::<Sqlite>()?;
            events.assert_dispatched_times::<ConnectionEstablished>(3);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn typed_database_events_observe_redaction_and_nested_outcomes() -> laravel::Result<()> {
    use laravel::db::events::*;
    use laravel::event::Event;

    let queries = Arc::new(Mutex::new(Vec::new()));
    let lifecycle = Arc::new(Mutex::new(Vec::new()));
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.database.default = "primary".into();
            config.database.connections.insert("primary".into(), memory());
        })
        .with_events({
            let queries = Arc::clone(&queries);
            let lifecycle = Arc::clone(&lifecycle);
            move |events, _| {
                events.listen(move |event: Event<QueryExecuted>| {
                    let queries = Arc::clone(&queries);
                    async move {
                        queries.lock().unwrap().push(event.query.clone());
                    }
                });
                let records = Arc::clone(&lifecycle);
                events.listen(move |event: Event<TransactionBeginning>| {
                    let records = Arc::clone(&records);
                    async move {
                        records.lock().unwrap().push(("begin", event.level));
                    }
                });
                let records = Arc::clone(&lifecycle);
                events.listen(move |event: Event<TransactionCommitting>| {
                    let records = Arc::clone(&records);
                    async move {
                        records.lock().unwrap().push(("committing", event.level));
                    }
                });
                let records = Arc::clone(&lifecycle);
                events.listen(move |event: Event<TransactionCommitted>| {
                    let records = Arc::clone(&records);
                    async move {
                        if event.level == 1 {
                            db::connection_for::<Sqlite>()?.query("SELECT 1").select().await?;
                        }
                        records.lock().unwrap().push(("committed", event.level));
                        Ok::<(), laravel::Error>(())
                    }
                });
                events.listen(move |event: Event<TransactionRolledBack>| {
                    let records = Arc::clone(&lifecycle);
                    async move {
                        records.lock().unwrap().push(("rollback", event.level));
                    }
                });
            }
        })
        .create();

    tokio::time::timeout(
        Duration::from_secs(5),
        app.scope(async {
            let connection = db::connection_for::<Sqlite>()?;
            connection
                .query("SELECT ?, ?")
                .bind("secret")
                .bind_visible(7_i64)
                .select()
                .await?;
            assert!(connection.query("SELECT missing_column").select().await.is_err());
            let mut root = connection.begin().await?;
            let records = Arc::clone(&lifecycle);
            root.after_commit(move || async move {
                records.lock().unwrap().push(("callback", 1));
                Ok(())
            })
            .await?;
            root.begin().await?.commit().await?;
            root.begin().await?.rollback().await?;
            root.commit().await?;
            connection.begin().await?.rollback().await?;
            drop(connection.begin().await?);
            Ok::<(), laravel::Error>(())
        }),
    )
    .await
    .expect("committed listeners must not retain the pool lease")?;

    let queries = queries.lock().unwrap();
    assert_eq!(queries.len(), 2);
    assert_eq!(queries[0].connection, "primary");
    assert_eq!(queries[0].driver, "SQLite");
    assert_eq!(queries[0].sql, "SELECT ?, ?");
    assert_eq!(queries[0].bindings.len(), 2);
    assert_eq!(queries[0].bindings[0].value, None);
    assert_eq!(queries[0].bindings[1].value.as_deref(), Some("7"));
    assert!(queries[0].read);
    assert_eq!(
        *lifecycle.lock().unwrap(),
        [
            ("begin", 1),
            ("begin", 2),
            ("committing", 2),
            ("committed", 2),
            ("begin", 2),
            ("rollback", 2),
            ("committing", 1),
            ("callback", 1),
            ("committed", 1),
            ("begin", 1),
            ("rollback", 1),
            ("begin", 1),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn deferred_database_observer_failures_do_not_abort_commit_or_later_callbacks() -> laravel::Result<()> {
    use laravel::db::events::QueryExecuted;
    use laravel::event::Event;

    let reports = Arc::new(Mutex::new(Vec::new()));
    let delivered = Arc::new(Mutex::new(Vec::new()));
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.database.default = "primary".into();
            config.database.connections.insert("primary".into(), memory());
        })
        .with_events({
            let delivered = Arc::clone(&delivered);
            move |events, _| {
                events.listen_after_commit(|event: Event<QueryExecuted>| async move {
                    if event.query.sql == "INSERT INTO records VALUES (17)" {
                        return Err(laravel::Error::msg(500, "observer error"));
                    }
                    Ok(())
                });
                events.listen_after_commit(|event: Event<QueryExecuted>| async move {
                    assert_ne!(event.query.sql, "INSERT INTO records VALUES (17)", "observer panic");
                });
                events.listen_after_commit(move |event: Event<QueryExecuted>| {
                    let delivered = Arc::clone(&delivered);
                    async move {
                        if event.query.sql == "INSERT INTO records VALUES (17)" {
                            delivered.lock().unwrap().push("listener");
                        }
                    }
                });
            }
        })
        .with_exceptions({
            let reports = Arc::clone(&reports);
            move |exceptions, _| {
                exceptions.report_all(move |error| reports.lock().unwrap().push(error.to_string()));
            }
        })
        .create();

    app.scope(async {
        let connection = db::connection_for::<Sqlite>()?;
        connection
            .query("CREATE TABLE records (value INTEGER)")
            .statement()
            .await?;
        connection
            .transaction(async |tx| {
                tx.query("INSERT INTO records VALUES (17)").insert().await?;
                let delivered = Arc::clone(&delivered);
                tx.after_commit(move || async move {
                    delivered.lock().unwrap().push("callback");
                    Ok(())
                })
                .await?;
                Ok(())
            })
            .await?;
        assert_eq!(
            connection
                .query("SELECT value FROM records")
                .select_one()
                .await?
                .unwrap()
                .try_get::<i64, _>("value")?,
            17,
        );
        Ok::<(), laravel::Error>(())
    })
    .await?;

    assert_eq!(*delivered.lock().unwrap(), ["listener", "callback"]);
    let reports = reports.lock().unwrap();
    assert_eq!(reports.len(), 2, "both observer failures are reported: {reports:?}");
    assert_eq!(reports[0], "observer error");
    assert!(reports[1].contains("observer panic"), "{}", reports[1]);
    Ok(())
}

#[tokio::test]
async fn deferred_transaction_observers_follow_their_own_commit_and_rollback() -> laravel::Result<()> {
    use laravel::db::events::{TransactionBeginning, TransactionCommitting};
    use laravel::event::Event;

    let delivered = Arc::new(Mutex::new(Vec::new()));
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.database.default = "primary".into();
            config.database.connections.insert("primary".into(), memory());
            config.database.connections.insert("reporting".into(), memory());
        })
        .with_events({
            let delivered = Arc::clone(&delivered);
            move |events, _| {
                let begun = Arc::clone(&delivered);
                events.listen_after_commit(move |event: Event<TransactionBeginning>| {
                    let begun = Arc::clone(&begun);
                    async move {
                        begun
                            .lock()
                            .unwrap()
                            .push((event.connection.clone(), "begin", event.level));
                    }
                });
                events.listen_after_commit(move |event: Event<TransactionCommitting>| {
                    let delivered = Arc::clone(&delivered);
                    async move {
                        delivered
                            .lock()
                            .unwrap()
                            .push((event.connection.clone(), "committing", event.level));
                    }
                });
            }
        })
        .create();

    app.scope(async {
        let primary = db::connection_for::<Sqlite>()?;
        let rollback: laravel::Result<()> = primary
            .transaction(async |_| {
                assert_eq!(delivered.lock().unwrap().len(), 0, "beginning waits for commit");
                Err(laravel::Error::msg(409, "rollback"))
            })
            .await;
        assert!(rollback.is_err(), "the transaction rolls back");
        assert_eq!(delivered.lock().unwrap().len(), 0);

        let mut root = primary.begin().await?;
        root.begin().await?.rollback().await?;
        root.begin().await?.commit().await?;
        assert_eq!(delivered.lock().unwrap().len(), 0, "savepoints wait for the root");
        let reporting = db::manager().named_for::<Sqlite>("reporting")?;
        root.scope(async |_| {
            reporting
                .transaction(async |_| {
                    assert_eq!(
                        delivered.lock().unwrap().len(),
                        0,
                        "the inner connection waits for its own commit"
                    );
                    Ok(())
                })
                .await?;
            assert_eq!(
                *delivered.lock().unwrap(),
                [
                    ("reporting".to_owned(), "begin", 1),
                    ("reporting".to_owned(), "committing", 1)
                ],
                "an independent connection does not wait for the enclosing transaction",
            );
            Ok(())
        })
        .await?;
        let callbacks = Arc::clone(&delivered);
        root.after_commit(move || async move {
            callbacks.lock().unwrap().push(("primary".to_owned(), "callback", 1));
            Ok(())
        })
        .await?;
        root.commit().await?;
        assert_eq!(
            *delivered.lock().unwrap(),
            [
                ("reporting".to_owned(), "begin", 1),
                ("reporting".to_owned(), "committing", 1),
                ("primary".to_owned(), "begin", 2),
                ("primary".to_owned(), "committing", 2),
                ("primary".to_owned(), "begin", 1),
                ("primary".to_owned(), "callback", 1),
                ("primary".to_owned(), "committing", 1),
            ],
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn raw_queries_bind_values_and_return_rows_counts_and_insert_ids() -> laravel::Result<()> {
    let app = application();
    let manager = app.resolve::<DatabaseManager>().await;
    let connection = manager.connection_for::<Sqlite>()?;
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
    let primary = manager.connection_for::<Sqlite>()?;
    let another = manager.named_for::<Sqlite>("primary")?;
    let (first, second) = tokio::join!(primary.pool(), another.pool());
    let physical = first?.acquire().await?;
    assert!(second?.try_acquire().is_none());
    drop(physical);
    primary
        .query("CREATE TABLE records (value INTEGER)")
        .statement()
        .await?;
    primary.query("INSERT INTO records VALUES (17)").insert().await?;
    let reporting = manager.named_for::<Sqlite>("reporting")?;
    assert!(reporting.query("SELECT * FROM records").select().await.is_err());
    let row = another.query("SELECT value FROM records").select_one().await?.unwrap();
    assert_eq!(row.try_get::<i64, _>("value")?, 17);
    assert!(
        manager
            .named_for::<Sqlite>("missing")
            .unwrap_err()
            .to_string()
            .contains("missing")
    );
    manager.set_default_connection("reporting");
    assert_eq!(manager.connection_for::<Sqlite>()?.name(), "reporting");
    Ok(())
}

#[tokio::test]
async fn transactions_commit_rollback_and_release_the_connection_on_drop() -> laravel::Result<()> {
    let app = application();
    let connection = app.resolve::<DatabaseManager>().await.connection_for::<Sqlite>()?;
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
        .replace_env(Env::default())
        .booted(|app| async move {
            app.resolve::<DatabaseManager>().await?.add_connection("boot", memory());
            Ok(())
        })
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get("/database", |manager: Inject<DatabaseManager>| async move {
                    manager.add_connection("runtime", memory());
                    let connection = db::named_for::<Sqlite>("runtime")?;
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
    let boot = manager.named_for::<Sqlite>("boot")?;
    boot.query("CREATE TABLE records (value INTEGER)").statement().await?;
    manager.add_connection("boot", memory());
    assert!(
        manager
            .named_for::<Sqlite>("boot")?
            .query("SELECT * FROM records")
            .select()
            .await
            .is_err()
    );
    assert!(boot.query("SELECT * FROM records").select().await.is_ok());
    let replacement = manager.named_for::<Sqlite>("boot")?;
    replacement
        .query("CREATE TABLE replacement (value INTEGER)")
        .statement()
        .await?;
    manager.purge("boot");
    assert!(
        manager
            .named_for::<Sqlite>("boot")?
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
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.app.base_path = base.path().to_owned();
            config
                .database
                .connections
                .insert("sqlite".into(), ConnectionConfig::new("sqlite://lazy.sqlite?mode=rwc"));
            config.database.default = "sqlite".into();
            config
                .database
                .connections
                .insert("unused".into(), ConnectionConfig::new("sqlite://missing/never.sqlite"));
        })
        .create();
    assert!(!path.exists());
    app.command("route:list --json").await.assert_successful();
    let manager = app.resolve::<DatabaseManager>().await;
    let connection = manager.connection_for::<Sqlite>()?;
    manager.named_for::<Sqlite>("unused")?.close().await;
    assert_eq!(connection.pool().await?.size(), 0);
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert!(!path.exists());
    connection
        .query("CREATE TABLE records (value INTEGER)")
        .statement()
        .await?;
    assert!(path.exists());
    assert!(manager.named_for::<Sqlite>("unused")?.acquire().await.is_err());
    connection.close().await;
    Ok(())
}

async fn read_write_application(sticky: bool) -> laravel::Result<(Application, tempfile::TempDir)> {
    let directory = tempfile::tempdir()?;
    let base = directory.path().to_owned();
    let app = Application::configure()
        .replace_env(Env::default())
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
                    Ok::<_, laravel::Error>(value(&db::connection_for::<Sqlite>()?).await?.to_string())
                });
                route.get("/transaction", || async {
                    // Handlers need `Send` futures, including closures that borrow locals...
                    let connection = db::connection_for::<Sqlite>()?;
                    let id = 1_i64;
                    connection
                        .transaction_with_attempts(2, async |tx| {
                            tx.query("UPDATE records SET value = 55 WHERE id = ?")
                                .bind(id)
                                .update()
                                .await?;
                            Ok(())
                        })
                        .await?;
                    let value = connection
                        .transaction(async |tx| {
                            Ok(tx
                                .query("SELECT value FROM records WHERE id = ?")
                                .bind(id)
                                .select_one()
                                .await?
                                .unwrap()
                                .try_get::<i64, _>("value")?)
                        })
                        .await?;
                    Ok::<_, laravel::Error>(value.to_string())
                });
            });
        })
        .create();
    let connection = app.resolve::<DatabaseManager>().await.connection_for::<Sqlite>()?;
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
    let connection = app.resolve::<DatabaseManager>().await.connection_for::<Sqlite>()?;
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
        assert_eq!(value(&db::connection_for::<Sqlite>()?).await?, 41);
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
        assert_eq!(value(&db::connection_for::<Sqlite>()?).await?, 60);
        assert_eq!(value(&db::named_for::<Sqlite>("reporting")?).await?, 7);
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
        let connection = db::connection_for::<Sqlite>()?;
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
        let connection = db::connection_for::<Sqlite>()?;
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
            .transaction(async |tx| {
                tx.query("UPDATE records SET value = 70 WHERE id = 1").update().await?;
                Err::<(), _>(laravel::Error::msg(409, "cancel transfer"))
            })
            .await;
        assert!(result.unwrap_err().to_string().contains("cancel transfer"));
        assert_eq!(value(&connection).await?, 41);
        connection.set_record_modification_state(false);
        let (started, written) = tokio::sync::oneshot::channel();
        let mut canceled = Box::pin(connection.transaction(async |tx| {
            tx.query("UPDATE records SET value = 90 WHERE id = 1").update().await?;
            started.send(()).unwrap();
            std::future::pending::<laravel::Result<()>>().await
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
async fn returning_inserts_use_the_writer_and_activate_sticky_reads() -> laravel::Result<()> {
    let (app, _directory) = read_write_application(true).await?;
    app.scope(async {
        let typed = db::connection_for::<Sqlite>()?;
        assert_eq!(value(&typed).await?, 7);
        assert!(!typed.has_modified_records());
        assert_eq!(
            typed
                .query("INSERT INTO records VALUES (2, 77) RETURNING id")
                .insert_returning_id()
                .await?,
            Some(2)
        );
        assert!(typed.has_modified_records());
        assert_eq!(
            typed
                .query("SELECT value FROM records WHERE id = 2")
                .scalar::<i64>()
                .await?,
            Some(77)
        );

        typed.set_record_modification_state(false);
        let connection = db::connection()?;
        let row = connection
            .query("INSERT INTO records VALUES (3, 88) RETURNING id, value")
            .insert_returning()
            .await?
            .unwrap();
        assert_eq!(row.try_get::<i64>("id")?, 3);
        assert_eq!(row.try_get::<i64>("value")?, 88);
        assert!(connection.has_modified_records());
        assert_eq!(
            connection
                .query("SELECT value FROM records WHERE id = 3")
                .scalar::<i64>()
                .await?,
            Some(88)
        );

        typed.set_record_modification_state(false);
        assert_eq!(
            typed
                .query("INSERT INTO records VALUES (2, 99) ON CONFLICT DO NOTHING RETURNING id")
                .insert_returning_id()
                .await?,
            None
        );
        assert!(typed.has_modified_records());
        typed.set_record_modification_state(false);
        assert!(
            connection
                .query("INSERT INTO records VALUES (2, 99) RETURNING id, value")
                .insert_returning()
                .await
                .is_err()
        );
        assert!(connection.has_modified_records());
        #[derive(Debug, db::FromRow)]
        struct Record {
            id: i64,
            value: i64,
        }
        connection.set_record_modification_state(false);
        let updated = connection
            .query("UPDATE records SET value = 91 WHERE id = 3 RETURNING id, value")
            .update_returning_as::<Record>()
            .await?
            .unwrap();
        assert_eq!((updated.id, updated.value), (3, 91));
        assert!(connection.has_modified_records());
        connection.set_record_modification_state(false);
        assert!(
            connection
                .query("UPDATE records SET value = 99 WHERE id = 999 RETURNING id, value")
                .update_returning_all_as::<Record>()
                .await?
                .is_empty()
        );
        assert!(!connection.has_modified_records());
        assert!(
            connection
                .query("DELETE FROM records WHERE id = 999 RETURNING id, value")
                .delete_returning_as::<Record>()
                .await?
                .is_none()
        );
        assert!(!connection.has_modified_records());
        assert!(
            connection
                .query("UPDATE records SET value = 92 WHERE id = 3")
                .update_returning_all()
                .await?
                .is_empty()
        );
        assert!(
            connection.has_modified_records(),
            "native affected rows count even without returned rows"
        );
        connection.set_record_modification_state(false);
        assert!(
            connection
                .query("UPDATE records SET value = 93 WHERE id = 3 RETURNING id")
                .update_returning_as::<Record>()
                .await
                .is_err()
        );
        assert!(
            connection.has_modified_records(),
            "decoding failure must not undo write bookkeeping"
        );
        assert_eq!(
            connection
                .query("SELECT value FROM records WHERE id = 3")
                .scalar::<i64>()
                .await?,
            Some(93)
        );
        connection.set_record_modification_state(false);
        let removed = connection
            .query("DELETE FROM records WHERE id = 3 RETURNING id, value")
            .delete_returning_as::<Record>()
            .await?
            .unwrap();
        assert_eq!((removed.id, removed.value), (3, 93));
        assert!(connection.has_modified_records());
        Ok::<_, laravel::Error>(())
    })
    .await
}

#[tokio::test]
async fn routing_is_isolated_between_concurrent_scopes_and_shared_with_inherited_tasks() -> laravel::Result<()> {
    let (app, _directory) = read_write_application(true).await?;
    let barrier = tokio::sync::Barrier::new(2);
    let (writer, reader) = tokio::join!(
        app.scope(async {
            let connection = db::connection_for::<Sqlite>()?;
            connection.use_write_connection_when_reading(true);
            barrier.wait().await;
            assert_eq!(value(&connection).await?, 41);
            let inherited = laravel::task::spawn(async { value(&db::connection_for::<Sqlite>()?).await });
            assert_eq!(inherited.await??, 41);
            Ok::<_, laravel::Error>(())
        }),
        app.scope(async {
            barrier.wait().await;
            assert_eq!(value(&db::connection_for::<Sqlite>()?).await?, 7);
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
        let connection = db::connection_for::<Sqlite>()?;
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
        let fresh = db::connection_for::<Sqlite>()?;
        assert!(!fresh.has_modified_records());
        assert_eq!(value(&fresh).await?, 7);
        assert_eq!(value(&connection).await?, 61);
        manager.remove_connection("primary");
        assert!(db::connection_for::<Sqlite>().is_err());
        assert_eq!(value(&fresh).await?, 7);
        let on_demand = manager.connect_for::<Sqlite>(memory())?;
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
        .replace_env(Env::default())
        .with_config(|config, _| {
            let mut database = memory();
            database.read = Some(Endpoint::new("sqlite://missing/reader.sqlite"));
            config.database.connections.insert("sqlite".into(), database);
            config.database.default = "sqlite".into();
        })
        .create();
    app.command("route:list --json").await.assert_successful();
    app.scope(async {
        let connection = db::connection_for::<Sqlite>()?;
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
        let wrong_reader = db::named_for::<Sqlite>("wrong-reader")?;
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
        .replace_env(Env::from_iter([
            ("DB_CONNECTION", "primary"),
            ("DATABASE_URL", "postgres://user:password@127.0.0.1:1/app"),
        ]))
        .create();
    app.command("route:list --json").await.assert_successful();
    let connection = app.resolve::<DatabaseManager>().await.connection_for::<Postgres>()?;
    assert_eq!(connection.pool().await?.size(), 0);
    assert!(
        app.resolve::<DatabaseManager>()
            .await
            .connection_for::<Sqlite>()
            .is_err()
    );
    connection.close().await;
    Ok(())
}

async fn record_after_commit(records: Arc<Mutex<Vec<i64>>>, value: i64) -> laravel::Result<()> {
    db::after_commit(move || async move {
        records.lock().unwrap().push(value);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn after_commit_preserves_nested_order_and_discards_rolled_back_descendants() -> laravel::Result<()> {
    let app = application();
    let connection = app.resolve::<DatabaseManager>().await.connection_for::<Sqlite>()?;
    let records = Arc::new(Mutex::new(Vec::new()));
    connection
        .transaction({
            let records = Arc::clone(&records);
            async move |tx| {
                record_after_commit(Arc::clone(&records), 10).await?;
                let mut child = tx.begin().await?;
                child
                    .scope({
                        let records = Arc::clone(&records);
                        async move |_| {
                            record_after_commit(Arc::clone(&records), 20).await?;
                            record_after_commit(records, 21).await
                        }
                    })
                    .await?;
                child.commit().await?;

                let mut failed = tx.begin().await?;
                failed
                    .after_commit({
                        let records = Arc::clone(&records);
                        move || async move {
                            records.lock().unwrap().push(30);
                            Ok(())
                        }
                    })
                    .await?;
                let grandchild = failed.begin().await?;
                grandchild
                    .after_commit({
                        let records = Arc::clone(&records);
                        move || async move {
                            records.lock().unwrap().push(40);
                            Ok(())
                        }
                    })
                    .await?;
                grandchild.commit().await?;
                failed.rollback().await?;

                let sibling = tx.begin().await?;
                sibling
                    .after_commit({
                        let records = Arc::clone(&records);
                        move || async move {
                            records.lock().unwrap().push(50);
                            Ok(())
                        }
                    })
                    .await?;
                sibling.commit().await?;
                record_after_commit(Arc::clone(&records), 11).await?;
                assert!(records.lock().unwrap().is_empty());
                Ok(())
            }
        })
        .await?;
    assert_eq!(*records.lock().unwrap(), [20, 21, 50, 10, 11]);

    let result: laravel::Result<()> = connection
        .transaction({
            let records = Arc::clone(&records);
            async move |tx| {
                let child = tx.begin().await?;
                child
                    .after_commit(move || async move {
                        records.lock().unwrap().push(60);
                        Ok(())
                    })
                    .await?;
                child.commit().await?;
                Err(laravel::Error::msg(400, "Rollback outer transaction"))
            }
        })
        .await;
    assert!(result.is_err());
    assert_eq!(*records.lock().unwrap(), [20, 21, 50, 10, 11]);
    record_after_commit(Arc::clone(&records), 99).await?;
    assert_eq!(*records.lock().unwrap(), [20, 21, 50, 10, 11, 99]);
    Ok(())
}

#[tokio::test]
async fn ambient_callbacks_are_isolated_between_joined_transactions_and_inherited_by_tasks() -> laravel::Result<()> {
    let app = application();
    app.scope(async {
        let primary = db::connection_for::<Sqlite>()?;
        let reporting = db::named_for::<Sqlite>("reporting")?;
        let mut first = primary.begin().await?;
        let mut second = reporting.begin().await?;
        let records = Arc::new(Mutex::new(Vec::new()));
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let (first_result, second_result) = tokio::join!(
            first.scope({
                let records = Arc::clone(&records);
                let barrier = Arc::clone(&barrier);
                async move |_| {
                    let inherited = laravel::task::spawn(record_after_commit(Arc::clone(&records), 0));
                    inherited.await??;
                    record_after_commit(Arc::clone(&records), 1).await?;
                    barrier.wait().await;
                    laravel::task::spawn(record_after_commit(Arc::clone(&records), 2)).await??;
                    let context =
                        laravel::task::spawn_blocking(|| laravel::context::Context::current().unwrap()).await?;
                    context.scope(record_after_commit(records, 3)).await?;
                    Ok(laravel::context::Context::current().unwrap())
                }
            }),
            second.scope({
                let records = Arc::clone(&records);
                async move |_| {
                    barrier.wait().await;
                    record_after_commit(records, 4).await?;
                    Ok(laravel::context::Context::current().unwrap())
                }
            })
        );
        let committed_context = first_result?;
        let aborted_context = second_result?;
        second.rollback().await?;
        assert!(records.lock().unwrap().is_empty());
        first.commit().await?;
        assert_eq!(*records.lock().unwrap(), [0, 1, 2, 3]);
        assert!(
            aborted_context
                .scope(record_after_commit(Arc::clone(&records), 5))
                .await
                .is_err()
        );
        committed_context
            .scope(record_after_commit(Arc::clone(&records), 6))
            .await?;
        assert_eq!(*records.lock().unwrap(), [0, 1, 2, 3, 6]);
        Ok::<_, laravel::Error>(())
    })
    .await
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires OMEGA_TEST_POSTGRES_URL pointing to a disposable database"]
async fn postgres_canceled_begin_discards_the_lease_and_canceled_savepoint_invalidates_its_parent()
-> laravel::Result<()> {
    use laravel::db::sqlx::Postgres;
    let url = std::env::var("OMEGA_TEST_POSTGRES_URL")?;
    let proxy = postgres_proxy::PostgresProxy::new(&url).await?;
    let manager = application().resolve::<DatabaseManager>().await;
    let observer = manager.connect_for::<Postgres>(ConnectionConfig::new(url))?;
    observer
        .query("CREATE TABLE omega_canceled_records (value INTEGER)")
        .statement()
        .await?;
    let mut config = ConnectionConfig::new(&proxy.url);
    config.max_connections = 1;
    let connection = manager.connect_for::<Postgres>(config)?;
    connection.query("SELECT 1").select().await?;
    proxy.pause_next.store(true, Ordering::Release);
    let mut begin = Box::pin(connection.begin());
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::select! {
            _ = proxy.started.notified() => {},
            _ = &mut begin => panic!("Begin completed before cancellation"),
        }
    })
    .await?;
    drop(begin);
    proxy.release.notify_one();
    connection
        .query("INSERT INTO omega_canceled_records VALUES (1)")
        .insert()
        .await?;
    let persisted = observer
        .query("SELECT * FROM omega_canceled_records WHERE value = 1")
        .select()
        .await?
        .len();
    connection.disconnect();

    let records = Arc::new(Mutex::new(Vec::new()));
    let mut tx = connection.begin().await?;
    tx.query("INSERT INTO omega_canceled_records VALUES (2)")
        .insert()
        .await?;
    let callbacks = Arc::clone(&records);
    tx.after_commit(move || async move {
        callbacks.lock().unwrap().push(2);
        Ok(())
    })
    .await?;
    proxy.pause_next.store(true, Ordering::Release);
    let mut begin = Box::pin(tx.begin());
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::select! {
            _ = proxy.started.notified() => {},
            _ = &mut begin => panic!("Savepoint completed before cancellation"),
        }
    })
    .await?;
    drop(begin);
    proxy.release.notify_one();
    assert!(tx.query("SELECT 1").select().await.is_err());
    assert!(tx.begin().await.is_err());
    let committed = tx.commit().await.is_ok();
    let rolled_back = observer
        .query("SELECT * FROM omega_canceled_records WHERE value = 2")
        .select()
        .await?
        .is_empty();
    assert_eq!(
        persisted, 1,
        "The next borrow must not inherit an abandoned transaction"
    );
    assert!(
        !committed,
        "A canceled savepoint cannot leave its parent eligible to commit"
    );
    assert!(records.lock().unwrap().is_empty());
    assert!(rolled_back);
    connection.close().await;
    observer.query("DROP TABLE omega_canceled_records").statement().await?;
    observer.close().await;
    Ok(())
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires OMEGA_TEST_POSTGRES_URL pointing to a disposable database"]
async fn postgres_caught_statement_error_cannot_commit_or_dispatch_callbacks() -> laravel::Result<()> {
    use std::sync::atomic::AtomicBool;

    use laravel::db::sqlx::Postgres;
    let manager = application().resolve::<DatabaseManager>().await;
    let connection =
        manager.connect_for::<Postgres>(ConnectionConfig::new(std::env::var("OMEGA_TEST_POSTGRES_URL")?))?;
    connection
        .query("CREATE TABLE omega_aborted_records (value INTEGER PRIMARY KEY)")
        .unprepared()
        .await?;
    let records = Arc::new(Mutex::new(Vec::new()));
    let mut tx = connection.begin().await?;
    tx.query("INSERT INTO omega_aborted_records VALUES (1)")
        .insert()
        .await?;
    let callbacks = Arc::clone(&records);
    tx.after_commit(move || async move {
        callbacks.lock().unwrap().push(1);
        Ok(())
    })
    .await?;
    let rolled_back = Arc::new(AtomicBool::new(false));
    tx.after_rollback({
        let rolled_back = Arc::clone(&rolled_back);
        move || async move {
            rolled_back.store(true, Ordering::SeqCst);
            Ok(())
        }
    })?;
    assert!(
        tx.query("INSERT INTO omega_aborted_records VALUES (1)")
            .insert()
            .await
            .is_err()
    );
    assert!(tx.commit().await.is_err());
    assert!(rolled_back.load(Ordering::SeqCst));
    assert!(records.lock().unwrap().is_empty());
    assert!(
        connection
            .query("SELECT * FROM omega_aborted_records")
            .select()
            .await?
            .is_empty()
    );

    let mut tx = connection.begin().await?;
    tx.query("INSERT INTO omega_aborted_records VALUES (2)")
        .insert()
        .await?;
    let mut child = tx.begin().await?;
    assert!(
        child
            .query("INSERT INTO omega_aborted_records VALUES (2)")
            .insert()
            .await
            .is_err()
    );
    child.rollback().await?;
    let callbacks = Arc::clone(&records);
    tx.after_commit(move || async move {
        callbacks.lock().unwrap().push(2);
        Ok(())
    })
    .await?;
    tx.commit().await?;
    assert_eq!(*records.lock().unwrap(), [2]);
    assert_eq!(
        connection
            .query("SELECT * FROM omega_aborted_records")
            .select()
            .await?
            .len(),
        1
    );
    connection
        .query("DROP TABLE omega_aborted_records")
        .unprepared()
        .await?;
    connection.close().await;
    Ok(())
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires OMEGA_TEST_POSTGRES_URL pointing to a disposable database"]
async fn postgres_commit_failure_retries_without_retaining_failed_attempt_callbacks() -> laravel::Result<()> {
    use laravel::db::sqlx::Postgres;
    let manager = application().resolve::<DatabaseManager>().await;
    let connection =
        manager.connect_for::<Postgres>(ConnectionConfig::new(std::env::var("OMEGA_TEST_POSTGRES_URL")?))?;
    connection
        .query(
            "DROP TABLE IF EXISTS omega_retry_records; DROP SEQUENCE IF EXISTS omega_retry_attempt;
        CREATE SEQUENCE omega_retry_attempt; CREATE TABLE omega_retry_records (value INTEGER);
        CREATE OR REPLACE FUNCTION omega_fail_first_commit() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN IF nextval('omega_retry_attempt') = 1 THEN
        RAISE EXCEPTION USING ERRCODE = '40001', MESSAGE = 'serialization failure at commit'; END IF;
        RETURN NEW; END $$;
        CREATE CONSTRAINT TRIGGER omega_retry_commit AFTER INSERT ON omega_retry_records
        DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION omega_fail_first_commit()",
        )
        .unprepared()
        .await?;
    let attempts = AtomicUsize::new(0);
    let records = Arc::new(Mutex::new(Vec::new()));
    connection
        .transaction_with_attempts(3, async |tx| {
            let attempt = attempts.fetch_add(1, Ordering::SeqCst) as i64 + 1;
            tx.query("INSERT INTO omega_retry_records VALUES (42)").insert().await?;
            record_after_commit(Arc::clone(&records), attempt).await?;
            Ok(())
        })
        .await?;
    assert_eq!(attempts.into_inner(), 2);
    assert_eq!(*records.lock().unwrap(), [2]);
    assert_eq!(
        connection
            .query("SELECT value FROM omega_retry_records")
            .select_one()
            .await?
            .unwrap()
            .try_get::<i32, _>("value")?,
        42
    );
    assert_eq!(
        connection
            .query("SELECT * FROM omega_retry_records")
            .select()
            .await?
            .len(),
        1
    );
    connection.query("DROP TABLE omega_retry_records; DROP SEQUENCE omega_retry_attempt; DROP FUNCTION omega_fail_first_commit()").unprepared().await?;
    connection.close().await;
    Ok(())
}

#[tokio::test]
async fn released_savepoint_contexts_forward_to_the_parent_and_other_connections_finish_on_their_own()
-> laravel::Result<()> {
    let app = application();
    app.scope(async {
        let records = Arc::new(Mutex::new(Vec::new()));
        let connection = db::connection_for::<Sqlite>()?;
        let child = connection
            .transaction({
                let records = Arc::clone(&records);
                async move |tx| {
                    record_after_commit(Arc::clone(&records), 1).await?;
                    let mut savepoint = tx.begin().await?;
                    let context = savepoint
                        .scope({
                            let records = Arc::clone(&records);
                            async move |_| {
                                record_after_commit(records, 2).await?;
                                Ok(laravel::context::Context::current().unwrap())
                            }
                        })
                        .await?;
                    savepoint.commit().await?;
                    context.scope(record_after_commit(Arc::clone(&records), 3)).await?;
                    let child = db::named_for::<Sqlite>("reporting")?.begin().await?;
                    child
                        .after_commit(move || async move {
                            records.lock().unwrap().push(4);
                            Ok(())
                        })
                        .await?;
                    Ok(child)
                }
            })
            .await?;
        assert_eq!(*records.lock().unwrap(), [2, 1, 3]);
        child.commit().await?;
        assert_eq!(*records.lock().unwrap(), [2, 1, 3, 4]);
        Ok::<_, laravel::Error>(())
    })
    .await
}

#[tokio::test]
async fn background_work_begins_its_own_transaction_after_the_one_it_started_in() -> laravel::Result<()> {
    let app = application();
    app.scope(async {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        db::connection_for::<Sqlite>()?
            .transaction(async move |_| {
                let started = Arc::new(tokio::sync::Notify::new());
                laravel::task::background({
                    let started = Arc::clone(&started);
                    async move {
                        started.notify_one();
                        let result = db::connection_for::<Sqlite>()?
                            .transaction(async |tx| {
                                tx.query("SELECT 1").statement().await?;
                                Ok(())
                            })
                            .await;
                        let _ = sender.send(result.map_err(|error| error.to_string()));
                        Ok(())
                    }
                })?;
                started.notified().await;
                Ok(())
            })
            .await?;

        let result = tokio::time::timeout(Duration::from_secs(5), receiver)
            .await
            .expect("the background transaction finishes")
            .expect("the background work reports its result");
        assert_eq!(result, Ok(()));
        Ok(())
    })
    .await
}

/// A second writer on the default connection would wait for the transaction around it, so begin fails fast.
async fn assert_rejects_nested_begin() -> laravel::Result<()> {
    let connection = db::connection_for::<Sqlite>()?;
    let error = tokio::time::timeout(Duration::from_secs(5), connection.begin())
        .await
        .expect("a nested begin on the same connection must not wait for its pool")
        .err()
        .expect("a nested begin on the same connection fails");
    assert!(error.to_string().contains("already has a transaction open"));
    Ok(())
}

#[tokio::test]
async fn transactions_begun_inside_another_transactions_closure_keep_their_own_callbacks() -> laravel::Result<()> {
    let app = application();
    app.scope(async {
        let records = Arc::new(Mutex::new(Vec::new()));
        let rollback = |records: Arc<Mutex<Vec<i64>>>, value| {
            db::after_rollback(move || async move {
                records.lock().unwrap().push(value);
                Ok(())
            })
        };
        let reporting = db::named_for::<Sqlite>("reporting")?;
        let result: laravel::Result<()> = db::connection_for::<Sqlite>()?
            .transaction({
                let records = Arc::clone(&records);
                let reporting = reporting.clone();
                async move |_| {
                    record_after_commit(Arc::clone(&records), 1).await?;
                    reporting
                        .transaction({
                            let records = Arc::clone(&records);
                            async move |tx| {
                                tx.query("CREATE TABLE notes (body TEXT)").statement().await?;
                                record_after_commit(Arc::clone(&records), 2).await?;
                                rollback(records, -2).await?;
                                assert_rejects_nested_begin().await
                            }
                        })
                        .await?;
                    assert_eq!(*records.lock().unwrap(), [2]);

                    reporting
                        .transaction_with_attempts(2, {
                            let records = Arc::clone(&records);
                            async move |_| record_after_commit(Arc::clone(&records), 3).await
                        })
                        .await?;
                    assert_eq!(*records.lock().unwrap(), [2, 3]);
                    assert_rejects_nested_begin().await?;

                    record_after_commit(Arc::clone(&records), 4).await?;
                    rollback(Arc::clone(&records), -1).await?;
                    Err(laravel::Error::msg(409, "Roll back the outer transaction"))
                }
            })
            .await;
        assert_eq!(result.unwrap_err().status().as_u16(), 409);
        assert_eq!(*records.lock().unwrap(), [2, 3, -1]);
        assert_eq!(
            reporting.query("SELECT COUNT(*) FROM notes").scalar::<i64>().await?,
            Some(0)
        );
        Ok::<_, laravel::Error>(())
    })
    .await
}

#[tokio::test]
async fn callback_factory_restores_its_captured_application_context_even_for_manual_commit() -> laravel::Result<()> {
    let app = application();
    let records = Arc::new(Mutex::new(Vec::new()));
    let tx = app
        .scope({
            let records = Arc::clone(&records);
            async move {
                let tx = db::connection_for::<Sqlite>()?.begin().await?;
                tx.after_commit(move || {
                    assert!(laravel::context::Context::current().is_some());
                    async move {
                        records.lock().unwrap().push(1);
                        Ok(())
                    }
                })
                .await?;
                Ok::<_, laravel::Error>(tx)
            }
        })
        .await?;
    assert!(laravel::context::Context::current().is_none());
    tx.commit().await?;
    assert_eq!(*records.lock().unwrap(), [1]);
    Ok(())
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires OMEGA_TEST_MYSQL_URL pointing to a disposable InnoDB database"]
async fn mysql_nested_deadlock_discards_the_lease_and_retries_the_root_transaction() -> laravel::Result<()> {
    use laravel::db::sqlx::MySql;
    let manager = application().resolve::<DatabaseManager>().await;
    let connection = manager.connect_for::<MySql>(ConnectionConfig::new(std::env::var("OMEGA_TEST_MYSQL_URL")?))?;
    connection
        .query(
            "DROP TABLE IF EXISTS omega_retry_records;
        CREATE TABLE omega_retry_records (id INTEGER PRIMARY KEY, value INTEGER) ENGINE=InnoDB;
        INSERT INTO omega_retry_records VALUES (1,0),(2,0),(3,0),(4,0),(5,0),(6,0),(7,0),(8,0),(9,0),(10,0)",
        )
        .unprepared()
        .await?;
    let mut peer = connection.begin().await?;
    peer.query("UPDATE omega_retry_records SET value = 1 WHERE id > 1")
        .update()
        .await?;
    let (done, completion) = tokio::sync::oneshot::channel();
    let peer = Mutex::new(Some((peer, done)));
    let records = Arc::new(Mutex::new(Vec::new()));
    let attempts = AtomicUsize::new(0);
    tokio::time::timeout(
        Duration::from_secs(10),
        connection.transaction_with_attempts(3, async |tx| {
            let attempt = attempts.fetch_add(1, Ordering::SeqCst) as i64 + 1;
            let peer = if attempt == 1 {
                peer.lock().unwrap().take()
            } else {
                None
            };
            let records = Arc::clone(&records);
            record_after_commit(Arc::clone(&records), attempt).await?;
            let rollback_records = Arc::clone(&records);
            db::after_rollback(move || async move {
                rollback_records.lock().unwrap().push(-attempt);
                Ok(())
            })
            .await?;
            tx.query("UPDATE omega_retry_records SET value = value + 1 WHERE id = 1")
                .update()
                .await?;
            if let Some((mut peer, done)) = peer {
                let (started, waiting) = tokio::sync::oneshot::channel();
                tokio::spawn(async move {
                    let result = async {
                        let mut query = Box::pin(
                            peer.query("UPDATE omega_retry_records SET value = value + 1 WHERE id = 1")
                                .update(),
                        );
                        assert!(
                            tokio::time::timeout(Duration::from_millis(100), &mut query)
                                .await
                                .is_err()
                        );
                        started.send(()).unwrap();
                        query.await?;
                        peer.commit().await
                    }
                    .await;
                    done.send(result).unwrap();
                });
                waiting.await?;
            }
            let mut child = tx.begin().await?;
            child
                .after_commit(move || async move {
                    records.lock().unwrap().push(100 + attempt);
                    Ok(())
                })
                .await?;
            child
                .query("UPDATE omega_retry_records SET value = value + 1 WHERE id = 2")
                .update()
                .await?;
            child.commit().await?;
            Ok(())
        }),
    )
    .await
    .unwrap()?;
    completion.await??;
    assert_eq!(attempts.into_inner(), 2);
    assert_eq!(*records.lock().unwrap(), [-1, 102, 2]);
    for id in [1_i32, 2] {
        assert_eq!(
            connection
                .query("SELECT value FROM omega_retry_records WHERE id = ?")
                .bind(id)
                .select_one()
                .await?
                .unwrap()
                .try_get::<i32, _>("value")?,
            2
        );
    }
    connection.query("DROP TABLE omega_retry_records").statement().await?;
    connection.close().await;
    Ok(())
}

#[tokio::test]
async fn after_commit_failure_keeps_committed_data_and_never_retries_the_body() -> laravel::Result<()> {
    let app = application();
    let connection = app.resolve::<DatabaseManager>().await.connection_for::<Sqlite>()?;
    connection
        .query("CREATE TABLE records (value INTEGER)")
        .statement()
        .await?;
    let records = Arc::new(Mutex::new(Vec::new()));
    let attempts = Arc::new(AtomicUsize::new(0));
    let error = connection
        .transaction_with_attempts(3, {
            let records = Arc::clone(&records);
            let attempts = Arc::clone(&attempts);
            let connection = connection.clone();
            async move |tx| {
                attempts.fetch_add(1, Ordering::SeqCst);
                let records = Arc::clone(&records);
                let connection = connection.clone();
                tx.query("INSERT INTO records VALUES (42)").insert().await?;
                db::after_commit(move || async move {
                    assert_eq!(
                        connection
                            .query("SELECT value FROM records")
                            .select_one()
                            .await?
                            .unwrap()
                            .try_get::<i64, _>("value")?,
                        42
                    );
                    record_after_commit(Arc::clone(&records), 1).await?;
                    Err(laravel::Error::msg(500, "Deferred work failed"))
                })
                .await?;
                db::after_commit(|| async { panic!("Must stop at first callback failure") }).await?;
                Ok(())
            }
        })
        .await
        .unwrap_err();
    assert!(error.is::<db::AfterCommitError>());
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert_eq!(*records.lock().unwrap(), [1]);
    assert_eq!(connection.query("SELECT value FROM records").select().await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn failed_commit_cancellation_and_panic_discard_callbacks_and_roll_back() -> laravel::Result<()> {
    use futures_util::FutureExt;
    let app = application();
    let connection = app.resolve::<DatabaseManager>().await.connection_for::<Sqlite>()?;
    connection
        .query("CREATE TABLE parents (id INTEGER PRIMARY KEY)")
        .statement()
        .await?;
    connection
        .query("CREATE TABLE children (parent_id INTEGER REFERENCES parents(id) DEFERRABLE INITIALLY DEFERRED)")
        .statement()
        .await?;
    let records = Arc::new(Mutex::new(Vec::new()));
    let result = connection
        .transaction({
            let records = Arc::clone(&records);
            async move |tx| {
                tx.query("INSERT INTO children VALUES (42)").insert().await?;
                record_after_commit(records, 1).await?;
                Ok(())
            }
        })
        .await;
    assert!(result.unwrap_err().is::<sqlx::Error>());
    assert!(connection.query("SELECT * FROM children").select().await?.is_empty());

    let mut canceled = Box::pin(connection.transaction({
        let records = Arc::clone(&records);
        async move |tx| {
            tx.query("INSERT INTO parents VALUES (7)").insert().await?;
            record_after_commit(records, 2).await?;
            std::future::pending::<laravel::Result<()>>().await
        }
    }));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut canceled)
            .await
            .is_err()
    );
    drop(canceled);
    let panicked = std::panic::AssertUnwindSafe(connection.transaction::<(), _>({
        let records = Arc::clone(&records);
        async move |tx| {
            tx.query("INSERT INTO parents VALUES (8)").insert().await?;
            record_after_commit(records, 3).await?;
            panic!("Abort transaction")
        }
    }))
    .catch_unwind()
    .await;
    assert!(panicked.is_err());
    assert!(records.lock().unwrap().is_empty());
    assert!(connection.query("SELECT * FROM parents").select().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn retries_roll_back_busy_attempts_and_only_dispatch_successful_attempt_callbacks() -> laravel::Result<()> {
    let directory = tempfile::tempdir()?;
    let manager = application().resolve::<DatabaseManager>().await;
    let mut config = ConnectionConfig::new(format!(
        "sqlite://{}?mode=rwc",
        directory.path().join("retry.sqlite").display()
    ));
    config.max_connections = 1;
    let connection = manager.connect_for::<Sqlite>(config.clone())?;
    let blocker = manager.connect_for::<Sqlite>(config)?;
    connection
        .query("CREATE TABLE records (id INTEGER PRIMARY KEY, value INTEGER)")
        .statement()
        .await?;
    connection.query("INSERT INTO records VALUES (1, 0)").insert().await?;
    let mut locked = blocker.begin().await?;
    locked
        .query("UPDATE records SET value = 99 WHERE id = 1")
        .update()
        .await?;
    let lock = Arc::new(tokio::sync::Mutex::new(Some(locked)));
    let records = Arc::new(Mutex::new(Vec::new()));
    let attempts = Arc::new(AtomicUsize::new(0));
    connection
        .transaction_with_attempts(3, {
            let attempts = Arc::clone(&attempts);
            let lock = Arc::clone(&lock);
            let records = Arc::clone(&records);
            async move |tx| {
                let attempt = attempts.fetch_add(1, Ordering::SeqCst) as i64 + 1;
                let lock = Arc::clone(&lock);
                let records = Arc::clone(&records);
                tx.query("PRAGMA busy_timeout = 0").statement().await?;
                record_after_commit(Arc::clone(&records), attempt).await?;
                let child = tx.begin().await?;
                child
                    .after_commit(move || async move {
                        records.lock().unwrap().push(100 + attempt);
                        Ok(())
                    })
                    .await?;
                child.commit().await?;
                let result = tx
                    .query("UPDATE records SET value = value + 1 WHERE id = 1")
                    .update()
                    .await;
                if attempt == 1 {
                    let error = result.unwrap_err();
                    assert!(error.is::<sqlx::Error>());
                    lock.lock().await.take().unwrap().rollback().await?;
                    return Err(error);
                }
                result?;
                Ok(())
            }
        })
        .await?;
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(*records.lock().unwrap(), [102, 2]);
    assert_eq!(
        connection
            .query("SELECT value FROM records WHERE id = 1")
            .select_one()
            .await?
            .unwrap()
            .try_get::<i64, _>("value")?,
        1
    );

    let mut locked = blocker.begin().await?;
    locked
        .query("UPDATE records SET value = 99 WHERE id = 1")
        .update()
        .await?;
    attempts.store(0, Ordering::SeqCst);
    let result = connection
        .transaction_with_attempts(3, {
            let attempts = Arc::clone(&attempts);
            let records = Arc::clone(&records);
            async move |tx| {
                attempts.fetch_add(1, Ordering::SeqCst);
                let records = Arc::clone(&records);
                record_after_commit(records, 9).await?;
                tx.query("UPDATE records SET value = 100 WHERE id = 1").update().await?;
                Ok(())
            }
        })
        .await;
    assert!(result.unwrap_err().is::<sqlx::Error>());
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    assert_eq!(*records.lock().unwrap(), [102, 2]);
    locked.rollback().await?;
    attempts.store(0, Ordering::SeqCst);
    let result = connection
        .transaction_with_attempts(3, async |tx| {
            attempts.fetch_add(1, Ordering::SeqCst);
            tx.query("INSERT INTO missing_table VALUES (1)").insert().await?;
            Ok(())
        })
        .await;
    assert!(result.is_err());
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert!(
        connection
            .transaction_with_attempts::<(), _>(0, async |_| { panic!("Zero attempts must not execute the body") })
            .await
            .is_err()
    );
    connection
        .transaction({
            let connection = connection.clone();
            async move |_| {
                let nested = connection.transaction_with_attempts::<(), _>(2, async |_| {
                    panic!("Nested retries must not execute the body")
                });
                let nested = tokio::time::timeout(Duration::from_secs(5), nested)
                    .await
                    .expect("a nested retry must not wait for the pool's only connection");
                assert!(nested.is_err());
                Ok(())
            }
        })
        .await?;
    Ok(())
}
