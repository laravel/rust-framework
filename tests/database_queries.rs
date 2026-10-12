use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::TryStreamExt;
use laravel::Application;
use laravel::config::Env;
use laravel::config::database::{ConnectionConfig, Database};
use laravel::db::{
    self, Connection, DatabaseManager, QueryInfo,
    sqlx::{self, Row, Sqlite},
};

fn connection() -> laravel::Result<Connection<Sqlite>> {
    let mut config = ConnectionConfig::new("sqlite::memory:").initialize("PRAGMA foreign_keys = ON");
    config.max_connections = 1;
    DatabaseManager::new(&Database::default(), "/tmp").connect_for(config)
}

#[tokio::test]
async fn captured_queries_borrow_values_and_connections_and_expand_lists_safely() -> laravel::Result<()> {
    let connection = connection()?;
    db::query!(connection, "CREATE TABLE users (id INTEGER, email TEXT)")
        .statement()
        .await?;
    let email = String::from("é' OR 1=1 -- {untrusted}");
    let id = 17_i64;
    db::query!(connection, "INSERT INTO users VALUES ({id}, {email})")
        .insert()
        .await?;
    let other = 29_i64;
    db::query!(connection, "INSERT INTO users VALUES ({other}, 'other')")
        .insert()
        .await?;
    let ids = vec![other, id];
    let rows = db::query!(
        connection,
        "SELECT id FROM users WHERE id IN ({...ids}) AND email = {email} AND email = {email}"
    )
    .select()
    .await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].try_get::<i64, _>(0)?, id);
    assert_eq!(email, "é' OR 1=1 -- {untrusted}");
    assert_eq!(ids, [29, 17]);
    let literals = db::query!(connection, "SELECT '{{literal}}', 'it''s quoted' /* {{comment}} */")
        .select_one()
        .await?
        .unwrap();
    assert_eq!(literals.try_get::<String, _>(0)?, "{literal}");
    assert_eq!(literals.try_get::<String, _>(1)?, "it's quoted");
    let ids: Vec<i64> = Vec::new();
    let error = db::query!(connection, "DELETE FROM users WHERE id NOT IN ({...ids})")
        .delete()
        .await
        .unwrap_err();
    let Some(sqlx::Error::Encode(source)) = error.downcast_ref::<sqlx::Error>() else {
        panic!("expected a binding error, got {error:?}");
    };
    assert!(source.to_string().contains("at least one value"));
    assert_eq!(
        connection.query("SELECT COUNT(*) FROM users").scalar::<i64>().await?,
        Some(2)
    );

    Ok(())
}

#[tokio::test]
async fn captured_transaction_queries_preserve_the_transaction_and_evaluate_the_source_once() -> laravel::Result<()> {
    let connection = connection()?;
    connection
        .query("CREATE TABLE records (id INTEGER)")
        .statement()
        .await?;
    let mut calls = 0;
    let id = 41_i64;
    let query = db::query!(
        {
            calls += 1;
            &connection
        },
        "SELECT {id}"
    );
    assert_eq!(calls, 1);
    assert_eq!(query.scalar::<i64>().await?, Some(41));
    let mut transaction = connection.begin().await?;
    db::query!(transaction, "INSERT INTO records VALUES ({id})")
        .insert()
        .await?;
    let records = [(23_i64,), (7,)];
    assert_eq!(
        db::query!(transaction, "INSERT INTO records VALUES {...records(0)}")
            .insert()
            .await?
            .rows_affected(),
        2
    );
    assert_eq!(records, [(23,), (7,)]);
    let ids = [id, 13];
    assert_eq!(
        db::query!(transaction, "SELECT id FROM records WHERE id IN ({...ids})")
            .scalar::<i64>()
            .await?,
        Some(41)
    );
    transaction.rollback().await?;
    let ids = ids.as_slice();
    assert_eq!(
        db::query!(connection, "SELECT {id} IN ({...ids})")
            .scalar::<i64>()
            .await?,
        Some(1)
    );
    assert_eq!(
        db::query!(connection, "SELECT COUNT(*) FROM records")
            .scalar::<i64>()
            .await?,
        Some(0)
    );

    Ok(())
}

#[tokio::test]
async fn captured_queries_expose_driver_placeholders_and_redacted_bindings_to_guards() -> laravel::Result<()> {
    macro_rules! check_driver {
        ($driver:ty, $url:literal, $sql:literal) => {{
            let connection = DatabaseManager::new(&Database::default(), "/tmp")
                .connect_for::<$driver>(ConnectionConfig::new($url))?;
            let observed = Arc::new(AtomicUsize::new(0));
            connection.before_executing({
                let observed = Arc::clone(&observed);
                move |info| {
                    assert_eq!(info.sql, $sql);
                    assert_eq!(info.bindings.len(), 4);
                    assert!(info.bindings.iter().all(|binding| binding.value.is_none()));
                    observed.fetch_add(1, Ordering::SeqCst);
                    Err(laravel::Error::msg(403, "guard prevented execution"))
                }
            });
            let value = 11_i64;
            let values = [17_i64, 23];
            let error = db::query!(connection, "SELECT {value} IN ({...values}), {value}")
                .select()
                .await
                .unwrap_err();
            assert_eq!(error.status().as_u16(), 403);
            assert_eq!(observed.load(Ordering::SeqCst), 1);
        }};
    }

    check_driver!(Sqlite, "sqlite::memory:", "SELECT ? IN (?, ?), ?");
    #[cfg(feature = "database-postgres")]
    check_driver!(
        sqlx::Postgres,
        "postgres://localhost/unused",
        "SELECT $1 IN ($2, $3), $4"
    );
    #[cfg(feature = "database-mysql")]
    check_driver!(sqlx::MySql, "mysql://localhost/unused", "SELECT ? IN (?, ?), ?");

    Ok(())
}

#[tokio::test]
async fn scalars_and_result_groups_preserve_empty_null_and_multiple_completion_semantics() -> laravel::Result<()> {
    let connection = connection()?;
    assert_eq!(
        connection.query("SELECT ?").bind(37_i64).scalar::<i64>().await?,
        Some(37)
    );
    assert_eq!(
        connection.query("SELECT NULL").scalar::<Option<i64>>().await?,
        Some(None)
    );
    assert_eq!(connection.query("SELECT 1 WHERE 0").scalar::<i64>().await?, None);
    assert!(connection.query("SELECT 1, 2").scalar::<i64>().await.is_err());
    let sets = connection
        .query("SELECT 7; SELECT 11 WHERE 0; SELECT 19")
        .select_result_sets()
        .await?;
    assert_eq!(sets.len(), 3);
    assert_eq!(sets[0].rows[0].try_get::<i64, _>(0)?, 7);
    assert!(sets[1].rows.is_empty());
    assert_eq!(sets[2].rows[0].try_get::<i64, _>(0)?, 19);
    let sets = connection
        .query("SELECT 23; SELECT 29")
        .unprepared_result_sets()
        .await?;
    assert_eq!(sets.len(), 2);
    assert_eq!(sets[1].rows[0].try_get::<i64, _>(0)?, 29);
    assert!(
        connection
            .query("SELECT ?")
            .bind(1)
            .unprepared_result_sets()
            .await
            .is_err()
    );
    assert_eq!(connection.driver_name(), "SQLite");
    assert!(!connection.server_version().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn query_errors_preserve_native_classification_and_binding_privacy() -> laravel::Result<()> {
    let connection = connection()?;
    connection
        .query("CREATE TABLE users (id INTEGER UNIQUE, password TEXT)")
        .statement()
        .await?;
    connection
        .query("INSERT INTO users VALUES (?, ?)")
        .bind(4)
        .bind("secret-password")
        .insert()
        .await?;
    let error = connection
        .query("INSERT INTO users VALUES (?, ?)")
        .bind(4)
        .bind("secret-password")
        .insert()
        .await
        .expect_err("duplicate key fails");
    assert!(error.is::<sqlx::Error>());
    assert!(db::is_unique_violation(&error));
    assert!(!db::is_lost_connection(&error));
    let info = error
        .downcast_ref::<QueryInfo>()
        .expect("query context remains inspectable");
    assert_eq!(info.connection, "on-demand");
    assert_eq!(info.bindings.len(), 2);
    assert!(info.bindings.iter().all(|binding| binding.value.is_none()));
    assert!(!format!("{info:?}").contains("secret-password"));
    connection.listen(|info| {
        assert_eq!(info.bindings[0].value.as_deref(), Some("13"));
    });
    connection.query("SELECT ?").bind_visible(13_i64).select().await?;
    Ok(())
}

#[tokio::test]
async fn query_listeners_and_guards_preserve_context_and_reject_queries() -> laravel::Result<()> {
    let connection = connection()?;
    let app = Application::configure().with_env(Env::default()).create();
    let calls = Arc::new(AtomicUsize::new(0));
    connection.listen({
        let calls = Arc::clone(&calls);
        move |_| {
            assert!(laravel::context::Context::current().is_some());
            calls.fetch_add(1, Ordering::SeqCst);
        }
    });
    app.scope(async {
        connection.query("SELECT 1").select().await?;
        connection.query("SELECT 2").select().await?;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        Ok::<_, laravel::Error>(())
    })
    .await?;
    app.scope(async {
        connection.query("SELECT 4").select().await?;
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        Ok::<_, laravel::Error>(())
    })
    .await?;
    connection.before_executing(|info| {
        if info.sql == "SELECT 999" {
            Err(laravel::Error::msg(403, "query forbidden"))
        } else {
            Ok(())
        }
    });
    app.scope(async {
        assert!(connection.query("SELECT 999").select().await.is_err());
    })
    .await;
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    Ok(())
}

#[tokio::test]
async fn each_streams_sequentially_stops_on_errors_and_releases_its_connection() -> laravel::Result<()> {
    let connection = connection()?;
    let values = Arc::new(Mutex::new(Vec::new()));
    connection
        .query("SELECT ? AS value UNION ALL SELECT 31 UNION ALL SELECT 43 ORDER BY value")
        .bind(17_i64)
        .each(|row| {
            let values = Arc::clone(&values);
            async move {
                tokio::task::yield_now().await;
                values.lock().unwrap().push(row.try_get::<i64, _>(0)?);
                Ok(())
            }
        })
        .await?;
    assert_eq!(*values.lock().unwrap(), [17, 31, 43]);

    values.lock().unwrap().clear();
    let error = connection
        .query("SELECT 17 AS value UNION ALL SELECT 31 UNION ALL SELECT 43 ORDER BY value")
        .each(|row| {
            let values = Arc::clone(&values);
            async move {
                let value = row.try_get::<i64, _>(0)?;
                values.lock().unwrap().push(value);
                if value == 31 {
                    return Err(laravel::Error::msg(403, "callback rejected row"));
                }
                Ok(())
            }
        })
        .await
        .expect_err("callback failure stops iteration");
    assert_eq!(error.to_string(), "callback rejected row");
    assert_eq!(*values.lock().unwrap(), [17, 31]);

    values.lock().unwrap().clear();
    let error = connection
        .query("SELECT 23 UNION ALL SELECT abs(-9223372036854775808)")
        .each(|row| {
            let values = Arc::clone(&values);
            async move {
                values.lock().unwrap().push(row.try_get::<i64, _>(0)?);
                Ok(())
            }
        })
        .await
        .expect_err("query failure is propagated after the preceding row");
    assert!(error.is::<sqlx::Error>());
    assert_eq!(*values.lock().unwrap(), [23]);

    connection
        .query("SELECT 1 WHERE 0")
        .each(|_| async { Err(laravel::Error::msg(500, "an empty query must not invoke the callback")) })
        .await?;

    let mut transaction = connection.begin().await?;
    let mut rows = 0;
    tokio::time::timeout(
        Duration::from_secs(1),
        transaction.query("SELECT 71").each(|row| {
            rows += 1;
            async move {
                assert_eq!(row.try_get::<i64, _>(0)?, 71);
                Ok(())
            }
        }),
    )
    .await
    .expect("transaction iteration must borrow its connection rather than acquire another")?;
    assert_eq!(rows, 1);
    assert_eq!(transaction.query("SELECT 73").scalar::<i64>().await?, Some(73));
    transaction.rollback().await?;

    let started = tokio::sync::Notify::new();
    let mut running = Box::pin(connection.query("SELECT 1").each(|_| {
        started.notify_one();
        std::future::pending::<laravel::Result<()>>()
    }));
    tokio::select! {
        _ = started.notified() => {}
        result = &mut running => panic!("iteration ended before cancellation: {result:?}"),
    }
    drop(running);
    let value = tokio::time::timeout(Duration::from_secs(1), connection.query("SELECT 59").scalar::<i64>())
        .await
        .expect("completion, error and cancellation must release the sole pool connection")?;
    assert_eq!(value, Some(59));
    Ok(())
}

#[tokio::test]
async fn cursors_restore_context_and_release_leases_on_drop_and_error() -> laravel::Result<()> {
    let connection = connection()?;
    let app = Application::configure().with_env(Env::default()).create();
    connection.before_executing(|_| {
        assert!(laravel::context::Context::current().is_some());
        Ok(())
    });
    let mut cursor = app
        .scope(async { connection.query("SELECT ? UNION ALL SELECT 31").bind(17_i64).cursor() })
        .await;
    assert!(laravel::context::Context::current().is_none());
    assert_eq!(cursor.try_next().await?.unwrap().try_get::<i64, _>(0)?, 17);
    drop(cursor);
    app.scope(async {
        let mut broken = connection.query("SELECT missing_column").cursor();
        let error = broken.try_next().await.expect_err("bad query fails");
        assert!(error.is::<sqlx::Error>());
        assert!(broken.try_next().await?.is_none());
        assert_eq!(connection.query("SELECT 41").scalar::<i64>().await?, Some(41));
        Ok::<_, laravel::Error>(())
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn escaped_literals_round_trip_and_reject_values_sql_cannot_represent() -> laravel::Result<()> {
    let connection = connection()?;
    let text = "O'Reilly\\雪'); SELECT 999; --";
    let literal = connection.escape(text)?;
    assert_eq!(
        connection
            .query(sqlx::AssertSqlSafe(format!("SELECT {}", literal.as_str())))
            .scalar::<String>()
            .await?,
        Some(text.into())
    );
    let bytes = vec![0, 39, 92, 255];
    let literal = connection.escape(bytes.clone())?;
    assert_eq!(
        connection
            .query(sqlx::AssertSqlSafe(format!("SELECT {}", literal.as_str())))
            .scalar::<Vec<u8>>()
            .await?,
        Some(bytes)
    );
    assert_eq!(connection.escape(None::<i64>)?.as_str(), "NULL");
    assert_eq!(connection.escape(-7_i64)?.as_str(), "-7");
    assert!(connection.escape(f64::NAN).is_err());
    assert!(connection.escape("contains\0nul").is_err());
    Ok(())
}

fn notice(
    log: &Arc<Mutex<Vec<&'static str>>>,
    label: &'static str,
) -> impl FnOnce() -> futures_util::future::BoxFuture<'static, laravel::Result<()>> + Send + 'static {
    let log = Arc::clone(log);
    move || {
        Box::pin(async move {
            log.lock().unwrap().push(label);
            Ok(())
        })
    }
}

#[tokio::test]
async fn rollback_callbacks_survive_savepoint_release_and_preserve_depth_and_fifo_order() -> laravel::Result<()> {
    let connection = connection()?;
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut root = connection.begin().await?;
    root.after_rollback(notice(&log, "root"))?;
    let mut first = root.begin().await?;
    first.after_rollback(notice(&log, "first"))?;
    let grandchild = first.begin().await?;
    grandchild.after_rollback(notice(&log, "grandchild"))?;
    grandchild.commit().await?;
    first.commit().await?;
    let second = root.begin().await?;
    second.after_rollback(notice(&log, "second-1"))?;
    second.after_rollback(notice(&log, "second-2"))?;
    second.commit().await?;
    root.rollback().await?;
    assert_eq!(
        *log.lock().unwrap(),
        ["grandchild", "first", "second-1", "second-2", "root"]
    );

    let mut root = connection.begin().await?;
    root.after_rollback(notice(&log, "discard-on-commit"))?;
    let child = root.begin().await?;
    child.after_rollback(notice(&log, "partial"))?;
    child.rollback().await?;
    root.commit().await?;
    assert_eq!(log.lock().unwrap().last(), Some(&"partial"));
    let abandoned = connection.begin().await?;
    abandoned.after_rollback(notice(&log, "discard-on-drop"))?;
    drop(abandoned);
    db::after_rollback(notice(&log, "no-transaction")).await?;
    assert_eq!(log.lock().unwrap().len(), 6);
    Ok(())
}

#[tokio::test]
async fn global_rollback_callbacks_release_the_writer_and_keep_failed_commit_errors_distinct() -> laravel::Result<()> {
    let connection = connection()?;
    connection.query("CREATE TABLE parents (id INTEGER PRIMARY KEY); CREATE TABLE children (parent INTEGER REFERENCES parents(id) DEFERRABLE INITIALLY DEFERRED)").unprepared().await?;
    let callbacks = Arc::new(AtomicUsize::new(0));
    let result = connection
        .transaction(|tx| {
            let callbacks = Arc::clone(&callbacks);
            let connection = connection.clone();
            Box::pin(async move {
                db::after_rollback(move || async move {
                    assert_eq!(
                        connection
                            .query("SELECT COUNT(*) FROM children")
                            .scalar::<i64>()
                            .await?,
                        Some(0)
                    );
                    callbacks.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
                .await?;
                tx.query("INSERT INTO children VALUES (999)").insert().await?;
                Ok(())
            })
        })
        .await;
    assert!(result.unwrap_err().is::<sqlx::Error>());
    assert_eq!(callbacks.load(Ordering::SeqCst), 1);
    let attempts = Arc::new(AtomicUsize::new(0));
    let error = connection
        .transaction_with_attempts(3, |tx| {
            attempts.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                tx.after_rollback(|| async { Err(sqlx::Error::Io(std::io::ErrorKind::BrokenPipe.into()).into()) })?;
                Err::<(), _>(laravel::Error::msg(500, "body fails"))
            })
        })
        .await
        .unwrap_err();
    assert!(error.is::<db::AfterRollbackError>());
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn before_transaction_guards_observe_physical_depth_and_can_prevent_begin() -> laravel::Result<()> {
    let connection = connection()?;
    let levels = Arc::new(Mutex::new(Vec::new()));
    connection.before_starting_transaction({
        let levels = Arc::clone(&levels);
        move |name, level| {
            assert_eq!(name, "on-demand");
            levels.lock().unwrap().push(level);
            Ok(())
        }
    });
    let mut root = connection.begin().await?;
    assert_eq!(root.level(), 1);
    let child = root.begin().await?;
    assert_eq!(child.level(), 2);
    child.rollback().await?;
    root.commit().await?;
    assert_eq!(*levels.lock().unwrap(), [0, 1]);
    connection.before_starting_transaction(|_, _| Err(laravel::Error::msg(403, "begin forbidden")));
    assert!(connection.begin().await.is_err());
    assert_eq!(connection.query("SELECT 5").scalar::<i64>().await?, Some(5));
    Ok(())
}

#[tokio::test]
async fn locked_table_errors_retry_the_root_and_drain_only_failed_attempt_rollback_callbacks() -> laravel::Result<()> {
    let directory = tempfile::tempdir()?;
    let config = ConnectionConfig::sqlite(
        sqlx::sqlite::SqliteConnectOptions::new()
            .filename(directory.path().join("locked.sqlite"))
            .create_if_missing(true)
            .shared_cache(true)
            .busy_timeout(Duration::ZERO),
    );
    let connection = DatabaseManager::new(&Database::default(), "/tmp").connect(config)?;
    connection
        .query("CREATE TABLE records (value INTEGER); INSERT INTO records VALUES (0)")
        .unprepared()
        .await?;
    let mut reader = Some(connection.begin().await?);
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut attempts = 0;
    connection
        .transaction_with_attempts(3, |tx| {
            attempts += 1;
            let mut reader = reader.take();
            let callback = notice(&log, "rolled-back-attempt");
            Box::pin(async move {
                tx.after_rollback(callback)?;
                if let Some(reader) = &mut reader {
                    reader
                        .query("CREATE INDEX locked_index ON records (value)")
                        .statement()
                        .await?;
                }
                let result = tx.query("UPDATE records SET value = value + 11").update().await;
                if let Some(reader) = reader {
                    let error = result
                        .as_ref()
                        .expect_err("shared-cache schema lock prevents preparation");
                    let code = error
                        .downcast_ref::<sqlx::Error>()
                        .unwrap()
                        .as_database_error()
                        .unwrap()
                        .code()
                        .unwrap();
                    assert_eq!(code.parse::<u32>().unwrap() & 0xff, 6);
                    reader.rollback().await?;
                }
                result.map(|_| ())
            })
        })
        .await?;
    assert_eq!(attempts, 2);
    assert_eq!(*log.lock().unwrap(), ["rolled-back-attempt"]);
    assert_eq!(
        connection.query("SELECT value FROM records").scalar::<i64>().await?,
        Some(11)
    );
    connection.close().await;
    Ok(())
}

#[cfg(feature = "database-postgres")]
use super::postgres_proxy;

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires OMEGA_TEST_POSTGRES_URL pointing to a disposable database"]
async fn canceled_savepoint_finish_invalidates_the_parent_and_never_drains_callbacks() -> laravel::Result<()> {
    let url = std::env::var("OMEGA_TEST_POSTGRES_URL")?;
    let proxy = postgres_proxy::PostgresProxy::new(&url).await?;
    let mut config = ConnectionConfig::new(proxy.url.clone());
    config.max_connections = 1;
    let connection = DatabaseManager::new(&Database::default(), "/tmp").connect_for::<sqlx::Postgres>(config)?;
    connection
        .query(
            "DROP TABLE IF EXISTS omega_canceled_finish;
        CREATE TABLE omega_canceled_finish (value INTEGER)",
        )
        .unprepared()
        .await?;
    let log = Arc::new(Mutex::new(Vec::new()));
    for (commit, rollback_parent) in [(true, false), (false, false), (true, true), (false, true)] {
        let mut parent = connection.begin().await?;
        parent.after_commit(notice(&log, "commit")).await?;
        parent.after_rollback(notice(&log, "rollback"))?;
        parent
            .query("INSERT INTO omega_canceled_finish VALUES (7)")
            .insert()
            .await?;
        let child = parent.begin().await?;
        proxy.pause_next.store(true, Ordering::Release);
        let mut finish = Box::pin(async move {
            if commit {
                child.commit().await
            } else {
                child.rollback().await
            }
        });
        tokio::select! {
            result = &mut finish => panic!("lifecycle acknowledgment should be paused: {result:?}"),
            result = tokio::time::timeout(Duration::from_secs(5), proxy.started.notified()) => result.unwrap(),
        }
        drop(finish);
        proxy.release.notify_one();
        if rollback_parent {
            parent.rollback().await?;
        } else {
            let error = parent.commit().await.unwrap_err();
            assert!(
                !error.is::<sqlx::Error>(),
                "unusable parents reject work before issuing SQL"
            );
        }
    }
    assert!(log.lock().unwrap().is_empty());
    assert_eq!(
        connection
            .query("SELECT COUNT(*) FROM omega_canceled_finish")
            .scalar::<i64>()
            .await?,
        Some(0)
    );
    connection
        .query("DROP TABLE omega_canceled_finish")
        .unprepared()
        .await?;
    connection.close().await;
    Ok(())
}

#[test]
fn observers_can_reenter_hook_registration_without_holding_framework_locks() -> laravel::Result<()> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let result = runtime.block_on(async {
            let connection = Arc::new(connection()?);
            let weak = Arc::downgrade(&connection);
            connection.listen(move |_| {
                let connection = weak.upgrade().unwrap();
                connection.before_executing(|_| Ok(()));
            });
            connection.query("SELECT 1").select().await?;
            Ok(())
        });
        sender.send(result).unwrap();
    });
    receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("query observers must not deadlock")
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires OMEGA_TEST_POSTGRES_URL pointing to a disposable database"]
async fn postgres_replays_only_opted_in_queries_and_literals_ignore_string_escape_mode() -> laravel::Result<()> {
    use sqlx::Postgres;
    let mut config = ConnectionConfig::new(std::env::var("OMEGA_TEST_POSTGRES_URL")?)
        .initialize("SET standard_conforming_strings = off")
        .initialize("SET TIME ZONE 'Asia/Tokyo'");
    config.max_connections = 1;
    let connection = DatabaseManager::new(&Database::default(), "/tmp").connect_for::<Postgres>(config)?;
    connection
        .query(
            "DROP SEQUENCE IF EXISTS omega_disconnect_sequence CASCADE;
        CREATE SEQUENCE omega_disconnect_sequence;
        CREATE OR REPLACE FUNCTION omega_disconnect_once() RETURNS bigint LANGUAGE plpgsql AS $$
        DECLARE attempt bigint; BEGIN attempt := nextval('omega_disconnect_sequence');
        IF attempt = 1 THEN PERFORM pg_terminate_backend(pg_backend_pid()); END IF;
        RETURN attempt; END $$",
        )
        .unprepared()
        .await?;
    let error = connection
        .query("SELECT omega_disconnect_once()")
        .scalar::<i64>()
        .await
        .unwrap_err();
    assert!(db::is_lost_connection(&error));
    assert_eq!(
        connection
            .query("SELECT last_value FROM omega_disconnect_sequence")
            .scalar::<i64>()
            .await?,
        Some(1)
    );
    connection
        .query("ALTER SEQUENCE omega_disconnect_sequence RESTART WITH 1")
        .statement()
        .await?;
    assert_eq!(
        connection
            .query("SELECT omega_disconnect_once() + $1")
            .bind(7_i64)
            .retry_on_lost_connection()
            .scalar::<i64>()
            .await?,
        Some(9)
    );
    assert_eq!(
        connection.query("SHOW TimeZone").scalar::<String>().await?.as_deref(),
        Some("Asia/Tokyo")
    );
    let text = "O'Reilly\\雪'); SELECT 999; --";
    let literal = connection.escape(text)?;
    assert_eq!(
        connection
            .query(sqlx::AssertSqlSafe(format!("SELECT {}", literal.as_str())))
            .scalar::<String>()
            .await?,
        Some(text.into())
    );
    let bytes = vec![0, 39, 92, 255];
    let literal = connection.escape(bytes.clone())?;
    assert_eq!(
        connection
            .query(sqlx::AssertSqlSafe(format!("SELECT {}", literal.as_str())))
            .scalar::<Vec<u8>>()
            .await?,
        Some(bytes)
    );
    let sets = connection
        .query("SELECT 3; SELECT 7 WHERE false; SELECT 13")
        .unprepared_result_sets()
        .await?;
    assert_eq!(sets.len(), 3);
    assert!(sets[1].rows.is_empty());
    assert_eq!(sets[2].rows[0].try_get::<i32, _>(0)?, 13);

    connection
        .query("ALTER SEQUENCE omega_disconnect_sequence RESTART WITH 1")
        .statement()
        .await?;
    let mut cursor = connection
        .query("SELECT omega_disconnect_once()")
        .retry_on_lost_connection()
        .cursor();
    assert!(cursor.try_next().await.is_err());
    assert!(cursor.try_next().await?.is_none());
    drop(cursor);
    assert_eq!(
        connection
            .query("SELECT last_value FROM omega_disconnect_sequence")
            .scalar::<i64>()
            .await?,
        Some(1)
    );
    connection
        .query("ALTER SEQUENCE omega_disconnect_sequence RESTART WITH 1")
        .statement()
        .await?;
    let mut tx = connection.begin().await?;
    let rollback_log = Arc::new(Mutex::new(Vec::new()));
    tx.after_rollback(notice(&rollback_log, "rollback"))?;
    assert!(
        tx.query("SELECT omega_disconnect_once()")
            .retry_on_lost_connection()
            .select()
            .await
            .is_err()
    );
    tx.rollback().await?;
    assert!(rollback_log.lock().unwrap().is_empty());
    assert_eq!(
        connection
            .query("SELECT last_value FROM omega_disconnect_sequence")
            .scalar::<i64>()
            .await?,
        Some(1)
    );
    connection
        .query("DROP FUNCTION omega_disconnect_once(); DROP SEQUENCE omega_disconnect_sequence")
        .unprepared()
        .await?;
    connection.close().await;
    Ok(())
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires OMEGA_TEST_MYSQL_URL pointing to a disposable database"]
async fn mysql_stored_procedures_preserve_all_groups_and_literals_ignore_sql_mode() -> laravel::Result<()> {
    use sqlx::MySql;
    let config = ConnectionConfig::new(std::env::var("OMEGA_TEST_MYSQL_URL")?)
        .initialize("SET SESSION sql_mode = 'NO_BACKSLASH_ESCAPES'")
        .initialize("SET time_zone = '+09:00'");
    let connection = DatabaseManager::new(&Database::default(), "/tmp").connect_for::<MySql>(config)?;
    connection
        .query(
            "DROP PROCEDURE IF EXISTS omega_result_groups;
        CREATE PROCEDURE omega_result_groups(IN value INTEGER) BEGIN
        SELECT value AS result; SELECT value + 3 AS result; END",
        )
        .unprepared()
        .await?;
    let sets = connection
        .query("CALL omega_result_groups(?)")
        .bind(8_i32)
        .use_write_connection()
        .select_result_sets()
        .await?;
    assert_eq!(sets.len(), 3);
    assert_eq!(sets[0].rows[0].try_get::<i32, _>(0)?, 8);
    assert_eq!(sets[1].rows[0].try_get::<i32, _>(0)?, 11);
    assert!(sets[2].rows.is_empty());
    assert_eq!(
        connection
            .query("SELECT @@session.time_zone")
            .scalar::<String>()
            .await?
            .as_deref(),
        Some("+09:00")
    );
    let text = "O'Reilly\\雪'); SELECT 999; --";
    let literal = connection.escape(text)?;
    assert_eq!(
        connection
            .query(sqlx::AssertSqlSafe(format!("SELECT {}", literal.as_str())))
            .scalar::<String>()
            .await?,
        Some(text.into())
    );
    let bytes = vec![0, 39, 92, 255];
    let literal = connection.escape(bytes.clone())?;
    assert_eq!(
        connection
            .query(sqlx::AssertSqlSafe(format!("SELECT {}", literal.as_str())))
            .scalar::<Vec<u8>>()
            .await?,
        Some(bytes)
    );
    connection
        .query("DROP PROCEDURE omega_result_groups")
        .unprepared()
        .await?;
    connection.close().await;
    Ok(())
}
