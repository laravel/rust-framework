use std::sync::Arc;
use std::time::Duration;

use laravel::Application;
use laravel::cache::{self, CacheManager, Repository};
use laravel::config::Env;
use laravel::config::cache::DatabaseStore;
use laravel::config::database::ConnectionConfig;
use laravel::db::{self, AnyConnection, DatabaseManager, Driver};
use laravel::testing::MakesConsoleRequests;

use crate::cache::eventually;
use crate::support::TempDir;

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(60 * 60);

fn create_table(connection: &AnyConnection, table: &str) -> String {
    let (key, value) = match connection.driver() {
        Driver::MySql | Driver::MariaDb => ("`key` VARCHAR(255) NOT NULL PRIMARY KEY", "`value` MEDIUMTEXT NOT NULL"),
        _ => ("\"key\" VARCHAR(255) NOT NULL PRIMARY KEY", "\"value\" TEXT NOT NULL"),
    };

    format!("CREATE TABLE {table} ({key}, {value}, expiration BIGINT NOT NULL)")
}

fn create_lock_table(connection: &AnyConnection, table: &str) -> String {
    let key = match connection.driver() {
        Driver::MySql | Driver::MariaDb => "`key` VARCHAR(255) NOT NULL PRIMARY KEY",
        _ => "\"key\" VARCHAR(255) NOT NULL PRIMARY KEY",
    };

    format!("CREATE TABLE {table} ({key}, owner VARCHAR(255) NOT NULL, expiration BIGINT NOT NULL)")
}

async fn recreate_tables(connection: &AnyConnection, tables: &[&str]) -> laravel::Result<()> {
    for table in tables {
        let create = if table.ends_with("_locks") {
            create_lock_table(connection, table)
        } else {
            create_table(connection, table)
        };

        connection
            .query(db::sqlx::AssertSqlSafe(format!("DROP TABLE IF EXISTS {table}")))
            .statement()
            .await?;
        connection.query(db::sqlx::AssertSqlSafe(create)).statement().await?;
    }

    Ok(())
}

/// An application whose default `database` store is `store` on `omega_cache`, beside a `reports` store on
/// `omega_report_cache`. Both share `omega_cache_locks`, and every table starts empty.
async fn application(connection: ConnectionConfig, store: DatabaseStore) -> laravel::Result<Application> {
    let app = Application::configure()
        .replace_env(Env::from_iter([("CACHE_STORE", "database")]))
        .with_config(move |config, _| {
            config.database.default = "cache".into();
            config.database.add_connection("cache", connection);
            config
                .cache
                .add_store("database", store.table("omega_cache").lock_table("omega_cache_locks"))
                .add_store(
                    "reports",
                    DatabaseStore::new()
                        .table("omega_report_cache")
                        .lock_table("omega_cache_locks")
                        .without_pruning(),
                );
        })
        .create();

    recreate_tables(
        &db_connection(&app).await?,
        &["omega_cache", "omega_report_cache", "omega_cache_locks"],
    )
    .await?;

    Ok(app)
}

fn sqlite(directory: &TempDir) -> ConnectionConfig {
    ConnectionConfig::new(format!(
        "sqlite://{}?mode=rwc",
        directory.join("cache.sqlite").display()
    ))
}

async fn db_connection(app: &Application) -> laravel::Result<AnyConnection> {
    app.resolve::<DatabaseManager>().await.default_connection()
}

async fn store(app: &Application, name: &str) -> laravel::Result<Repository> {
    app.resolve::<CacheManager>().await.store(name)
}

async fn store_contract(app: &Application) -> laravel::Result<()> {
    // Rows expire on whole seconds, so start on one to keep each lifetime exact...
    app.travel_to("2026-10-12T12:00:00Z".parse::<laravel::time::Timestamp>()?);
    let cache = store(app, "database").await?;
    let reports = store(app, "reports").await?;

    cache.put("user", vec!["Taylor", "Abigail"], MINUTE).await?;
    cache.put("user", vec!["Taylor"], MINUTE).await?;
    assert_eq!(cache.get::<Vec<String>>("user").await?, Some(vec!["Taylor".to_owned()]));
    assert!(cache.get::<i64>("user").await.is_err());
    assert_eq!(
        reports.get::<Vec<String>>("user").await?,
        None,
        "stores sharing a connection keep their own tables"
    );

    assert!(cache.add("claim", "first", MINUTE).await?);
    assert!(!cache.add("claim", "second", MINUTE).await?);

    cache.add("visits", 0, MINUTE).await?;
    assert_eq!(cache.increment("visits", 3).await?, Some(3));
    assert_eq!(cache.decrement("visits", 1).await?, Some(2));
    assert_eq!(cache.increment("visits", 0).await?, Some(2));
    assert_eq!(cache.increment("missing", 1).await?, None);
    assert!(cache.increment("user", 1).await.is_err());

    cache.put("long", true, HOUR).await?;
    app.travel(MINUTE);
    assert_eq!(cache.get::<Vec<String>>("user").await?, None);
    assert_eq!(cache.increment("visits", 1).await?, None, "counters keep their expiry");
    assert!(
        cache.add("claim", "third", MINUTE).await?,
        "an expired value can be replaced"
    );
    assert_eq!(cache.get::<String>("claim").await?.as_deref(), Some("third"));
    assert_eq!(cache.get::<bool>("long").await?, Some(true));

    cache.put("expired", 1, Duration::from_secs(1)).await?;
    app.travel(Duration::from_secs(1));
    assert!(!cache.forget("expired").await?);
    assert!(cache.forget("long").await?);
    assert!(!cache.has("long").await?);

    reports.put("kept", 1, MINUTE).await?;
    cache.flush().await?;
    assert!(!cache.has("claim").await?);
    assert!(reports.has("kept").await?, "flushing empties only the store's table");

    prune_contract(app, &cache).await?;
    increment_or_add_contract(app, &cache).await?;
    touch_contract(app, &cache).await?;
    many_contract(&cache).await?;
    lock_contract(app, &cache, &reports).await?;
    flexible_contract(app, &cache).await?;

    app.travel_back();
    Ok(())
}

async fn count_rows(app: &Application, table: &str) -> laravel::Result<i64> {
    let count = db_connection(app)
        .await?
        .query(db::sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
        .scalar::<i64>()
        .await?;

    Ok(count.unwrap_or_default())
}

async fn count_expired(app: &Application, table: &str) -> laravel::Result<i64> {
    let now = app.scope(async || laravel::now().timestamp().as_second()).await;
    let connection = db_connection(app).await?;
    let placeholder = if connection.driver() == Driver::Postgres {
        "$1"
    } else {
        "?"
    };
    let count = connection
        .query(db::sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {table} WHERE expiration <= {placeholder}"
        )))
        .bind(now)
        .scalar::<i64>()
        .await?;

    Ok(count.unwrap_or_default())
}

async fn prune_contract(app: &Application, cache: &Repository) -> laravel::Result<()> {
    let expiring: Vec<(String, i64)> = (0..1500).map(|n| (format!("expiring:{n}"), n)).collect();
    cache.put_many(expiring, Duration::from_secs(1)).await?;
    cache.put("kept", true, HOUR).await?;
    assert!(cache.lock("expiring", Duration::from_secs(1)).acquire().await?);
    app.travel(Duration::from_secs(2));
    assert!(count_expired(app, "omega_cache").await? >= 1500);

    cache.prune().await?;

    assert_eq!(count_expired(app, "omega_cache").await?, 0, "every batch was pruned");
    assert_eq!(count_expired(app, "omega_cache_locks").await?, 0);
    assert_eq!(cache.get::<bool>("kept").await?, Some(true));
    Ok(())
}

async fn increment_or_add_contract(app: &Application, cache: &Repository) -> laravel::Result<()> {
    assert_eq!(cache.increment_or_add("hits", 1, MINUTE).await?, 1);
    assert_eq!(cache.increment_or_add("hits", 2, HOUR).await?, 3);
    assert_eq!(cache.increment_or_add("stock", -1, MINUTE).await?, -1);

    app.travel(MINUTE);
    assert_eq!(
        cache.increment_or_add("hits", 1, MINUTE).await?,
        1,
        "an expired counter starts again"
    );
    Ok(())
}

async fn touch_contract(app: &Application, cache: &Repository) -> laravel::Result<()> {
    cache.put("touched", "ready", MINUTE).await?;

    app.travel(Duration::from_secs(50));
    assert!(cache.touch("touched", MINUTE).await?);
    app.travel(Duration::from_secs(50));
    assert!(cache.has("touched").await?, "the value outlives its first lifetime");

    app.travel(Duration::from_secs(10));
    assert!(!cache.has("touched").await?);
    assert!(!cache.touch("touched", MINUTE).await?, "an expired value isn't revived");
    assert!(!cache.touch("missing", MINUTE).await?);
    Ok(())
}

async fn many_contract(cache: &Repository) -> laravel::Result<()> {
    cache.put_many([("a", 1), ("b", 2), ("a", 3)], MINUTE).await?;
    cache.put_many([("b", 4)], MINUTE).await?;

    assert_eq!(
        cache.many::<i64>(["a", "missing", "b"]).await?,
        [Some(3), None, Some(4)],
        "a repeated key keeps its last value, and existing keys are replaced"
    );
    assert!(cache.many::<i64>(Vec::<String>::new()).await?.is_empty());

    cache.put_many([("a", 1)], Duration::ZERO).await?;
    assert_eq!(cache.many::<i64>(["a", "b"]).await?, [None, Some(4)]);
    Ok(())
}

async fn lock_contract(app: &Application, cache: &Repository, reports: &Repository) -> laravel::Result<()> {
    let first = cache.lock("lock", Duration::from_secs(10));
    let second = cache.lock("lock", Duration::from_secs(10));

    assert!(first.acquire().await?);
    assert!(!second.acquire().await?);
    assert!(
        !first.acquire().await?,
        "a held lock isn't taken again, even by its owner"
    );
    assert!(first.is_owned().await? && !second.is_owned().await?);
    assert!(!second.release().await?, "only the owner releases a lock");
    assert!(
        !reports.lock("lock", Duration::from_secs(10)).acquire().await?,
        "stores sharing a lock table share their locks"
    );

    assert!(first.release().await?);
    assert!(!first.is_locked().await?);
    assert!(second.acquire().await?);

    app.travel(Duration::from_secs(9));
    assert!(second.refresh().await?);
    app.travel(Duration::from_secs(9));
    assert!(!first.acquire().await?, "a refreshed lock is still held");

    app.travel(Duration::from_secs(1));
    assert!(first.acquire().await?, "an expired lock can be taken");
    assert!(!second.refresh().await?, "an expired lock can't be refreshed");

    cache.flush().await?;
    assert!(first.is_owned().await?, "flushing keeps locks");

    let restored = cache.restore_lock("lock", first.owner());
    assert!(restored.refresh_for(MINUTE).await?);
    assert!(restored.release().await?);
    assert!(!first.is_locked().await?);

    assert!(second.acquire().await?);
    first.force_release().await?;
    assert!(!second.is_locked().await?);

    let ran = cache.lock("lock", MINUTE).get(|| async { Ok(1) }).await?;
    assert_eq!(ran, Some(1));
    assert!(!first.is_locked().await?, "get releases the lock");
    Ok(())
}

async fn flexible_contract(app: &Application, cache: &Repository) -> laravel::Result<()> {
    let flexible = |value: i64| {
        cache.flexible(
            "flexible",
            Duration::from_secs(5),
            Duration::from_secs(10),
            move || async move { Ok(value) },
        )
    };

    assert_eq!(flexible(1).await?, 1);
    app.travel(Duration::from_secs(4));
    assert_eq!(flexible(2).await?, 1, "a fresh value is served");

    app.travel(Duration::from_secs(2));
    assert_eq!(flexible(3).await?, 1, "the stale value is served while it refreshes");
    for _ in 0..200 {
        if cache.get::<i64>("flexible").await? == Some(3) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(cache.get::<i64>("flexible").await?, Some(3));

    app.travel(Duration::from_secs(11));
    assert_eq!(flexible(4).await?, 4, "an expired value is computed");
    Ok(())
}

async fn concurrency_contract(app: &Application) -> laravel::Result<()> {
    let cache = Arc::new(store(app, "database").await?);
    cache.put("counter", 0, MINUTE).await?;

    let tasks = (0..20).map(|_| {
        let cache = Arc::clone(&cache);
        laravel::task::spawn(async move {
            cache.increment("counter", 1).await?;
            cache.add("claim", "mine", MINUTE).await
        })
    });
    let mut claimed = 0;
    for task in tasks {
        claimed += usize::from(task.await.expect("the task doesn't panic")?);
    }

    assert_eq!(cache.get::<i64>("counter").await?, Some(20));

    let tasks = (0..20).map(|_| {
        let cache = Arc::clone(&cache);
        laravel::task::spawn(async move { cache.increment_or_add("first-hits", 1, MINUTE).await })
    });
    for task in tasks {
        task.await.expect("the task doesn't panic")?;
    }
    assert_eq!(
        cache.get::<i64>("first-hits").await?,
        Some(20),
        "concurrent first hits are all counted"
    );
    assert_eq!(claimed, 1);

    let tasks = (0..20).map(|_| {
        let lock = cache.lock("concurrent", MINUTE);
        laravel::task::spawn(async move { lock.acquire().await })
    });
    let mut acquired = 0;
    for task in tasks {
        acquired += usize::from(task.await.expect("the task doesn't panic")?);
    }
    assert_eq!(acquired, 1);

    // Concurrent attempts swap the same bucket, and exactly the limit succeed...
    let limit = laravel::rate_limit::Limit::per_minute(3);
    let tasks =
        (0..10).map(|_| laravel::task::spawn(async move { laravel::rate_limit::attempt("imports", limit).await }));
    let mut allowed = 0;
    for task in tasks {
        allowed += usize::from(task.await.expect("the task doesn't panic")?.is_ok());
    }
    assert_eq!(allowed, 3);
    let too_many = laravel::rate_limit::check("imports", limit).await?.unwrap_err();
    let wait = *too_many.retry_after();
    assert!(
        wait > Duration::from_secs(59) && wait <= Duration::from_secs(60),
        "each attempt back a minute after it was made: {wait:?}"
    );

    Ok(())
}

#[tokio::test]
async fn sqlite_stores_values_in_their_tables() -> laravel::Result<()> {
    let directory = TempDir::new("cache-sqlite");
    let app = application(sqlite(&directory), DatabaseStore::new().without_pruning()).await?;

    app.scope(async || store_contract(&app).await).await
}

#[tokio::test]
async fn cache_writes_join_a_transaction_on_their_connection_and_roll_back_with_it() -> laravel::Result<()> {
    let directory = TempDir::new("cache-sqlite-transaction");
    let app = application(sqlite(&directory), DatabaseStore::new().without_pruning()).await?;

    app.scope(async || {
        db::transaction(async |tx| {
            tx.query("SELECT 1").statement().await?;
            cache::put("committed", 1, MINUTE).await?;
            let rows = tx.query("SELECT COUNT(*) FROM omega_cache").scalar::<i64>().await?;
            assert_eq!(rows, Some(1), "the cache wrote in the transaction");
            Ok(())
        })
        .await?;

        let rolled_back: laravel::Result<()> = db::transaction(async |_| {
            cache::put("rolled-back", 2, MINUTE).await?;
            assert_eq!(cache::get::<i64>("rolled-back").await?, Some(2));
            Err(laravel::abort_with(409, "Roll back"))
        })
        .await;
        assert_eq!(rolled_back.unwrap_err().status().as_u16(), 409);

        let cache = cache::store("database")?;
        assert_eq!(cache.get::<i64>("committed").await?, Some(1));
        assert_eq!(cache.get::<i64>("rolled-back").await?, None);
        Ok(())
    })
    .await
}

/// A lock taken inside a transaction is visible outside it straight away, and a rollback keeps it.
#[cfg(any(feature = "database-postgres", feature = "database-mysql"))]
async fn transaction_lock_contract(app: &Application) -> laravel::Result<()> {
    let cache = store(app, "database").await?;
    let outside = db::default_connection()?.outside_transaction();
    let locks = async || -> laravel::Result<Option<i64>> {
        outside
            .query("SELECT COUNT(*) FROM omega_cache_locks")
            .scalar::<i64>()
            .await
    };
    let rolled_back: laravel::Result<()> = db::transaction(async |tx| {
        tx.query("SELECT COUNT(*) FROM omega_cache").select().await?;
        assert!(cache.lock("invoice", MINUTE).acquire().await?);
        assert_eq!(
            locks().await?,
            Some(1),
            "other connections see the lock before the commit"
        );
        Err(laravel::abort_with(409, "Roll back"))
    })
    .await;
    let error = rolled_back.unwrap_err();
    assert_eq!(error.status().as_u16(), 409, "{error:?}");
    assert_eq!(locks().await?, Some(1), "the rollback doesn't release the lock");
    assert!(!cache.lock("invoice", MINUTE).acquire().await?);
    Ok(())
}

/// A counter incremented inside a transaction sees the latest value, even when another connection
/// changed it after the transaction's snapshot. A snapshot read would retry the increment forever.
#[cfg(any(feature = "database-postgres", feature = "database-mysql"))]
/// MariaDB 11.6+ refuses a locking read of a row changed since the transaction's snapshot, so there
/// the transaction retries, and its second attempt reads the changed row.
async fn transaction_increment_contract() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    let mariadb = matches!(connection.driver(), Driver::MySql | Driver::MariaDb)
        && connection
            .query("SELECT VERSION() LIKE '%MariaDB%'")
            .scalar::<i64>()
            .await?
            == Some(1);
    cache::put("hits", 1, MINUTE).await?;
    let attempts = std::sync::atomic::AtomicU32::new(0);
    connection
        .transaction_with_attempts(2, async |_| {
            let first = attempts.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0;
            assert_eq!(cache::get::<i64>("hits").await?, Some(if first { 1 } else { 5 }));
            if first {
                db::default_connection()?
                    .outside_transaction()
                    .query("UPDATE omega_cache SET value = '5'")
                    .update()
                    .await?;
            }
            let incremented = tokio::time::timeout(std::time::Duration::from_secs(5), cache::increment("hits", 1))
                .await
                .expect("the increment must not retry a stale read forever")?;
            assert_eq!(incremented, Some(6));
            Ok(())
        })
        .await?;
    assert_eq!(attempts.into_inner(), if mariadb { 2 } else { 1 });
    assert_eq!(cache::get::<i64>("hits").await?, Some(6));
    Ok(())
}

/// SQLite allows one writer, so a lock outside a transaction that has written would wait for that
/// transaction. A lock there joins the transaction instead, and a rollback releases it.
#[tokio::test]
async fn sqlite_locks_join_transactions_instead_of_waiting_for_them() -> laravel::Result<()> {
    let directory = TempDir::new("cache-sqlite-locks");
    let app = application(sqlite(&directory), DatabaseStore::new().without_pruning()).await?;

    app.scope(async || {
        let cache = store(&app, "database").await?;
        let rolled_back: laravel::Result<()> = db::transaction(async |tx| {
            tx.query("INSERT INTO omega_cache (key, value, expiration) VALUES ('written', '1', 0)")
                .insert()
                .await?;
            let acquired = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                cache.lock("invoice", MINUTE).acquire(),
            )
            .await
            .expect("the lock doesn't wait for the transaction it runs in")?;
            assert!(acquired);
            assert!(
                !cache.lock("invoice", MINUTE).acquire().await?,
                "the lock is held inside the transaction"
            );
            Err(laravel::abort_with(409, "Roll back"))
        })
        .await;
        assert_eq!(rolled_back.unwrap_err().status().as_u16(), 409);
        assert!(
            cache.lock("invoice", MINUTE).acquire().await?,
            "the rollback released the lock"
        );
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_counters_and_claims_are_atomic() -> laravel::Result<()> {
    let directory = TempDir::new("cache-sqlite-concurrency");
    let app = application(sqlite(&directory), DatabaseStore::new().without_pruning()).await?;

    app.scope(async || concurrency_contract(&app).await).await
}

#[tokio::test]
async fn rows_hold_prefixed_keys_json_values_and_unix_expirations() -> laravel::Result<()> {
    let directory = TempDir::new("cache-sqlite-rows");
    let app = application(sqlite(&directory), DatabaseStore::new().without_pruning()).await?;
    app.travel_to("2026-10-12T12:00:00Z".parse::<laravel::time::Timestamp>()?);

    let cache = store(&app, "database").await?;
    app.scope(async || {
        cache
            .put("user", serde_json::json!({ "name": "Taylor" }), MINUTE)
            .await?;
        cache.put("hour", 1, HOUR).await
    })
    .await?;

    let rows = db_connection(&app)
        .await?
        .query("SELECT \"key\", \"value\", expiration FROM omega_cache ORDER BY \"key\"")
        .select()
        .await?;
    let rows: Vec<(String, String, i64)> = rows
        .iter()
        .map(|row| Ok((row.try_get(0_usize)?, row.try_get(1_usize)?, row.try_get(2_usize)?)))
        .collect::<laravel::Result<_>>()?;

    assert_eq!(
        rows,
        [
            ("laravel_cache_hour".to_owned(), "1".to_owned(), 1_791_806_400 + 3600),
            (
                "laravel_cache_user".to_owned(),
                r#"{"name":"Taylor"}"#.to_owned(),
                1_791_806_400 + 60
            ),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn the_connection_is_chosen_for_each_operation() -> laravel::Result<()> {
    let directory = TempDir::new("cache-sqlite-scoped");
    let app = application(sqlite(&directory), DatabaseStore::new().without_pruning()).await?;
    let manager = app.resolve::<DatabaseManager>().await;
    let tenant = TempDir::new("cache-sqlite-tenant");
    manager.add_connection("tenant", sqlite(&tenant));
    recreate_tables(&manager.connection("tenant")?, &["omega_report_cache"]).await?;

    app.scope(async || {
        let reports = store(&app, "reports").await?;
        reports.put("key", "default", MINUTE).await?;
        manager
            .using_connection("tenant", reports.put("key", "tenant", MINUTE))
            .await?;

        assert_eq!(reports.get::<String>("key").await?.as_deref(), Some("default"));
        assert_eq!(
            manager
                .using_connection("tenant", reports.get::<String>("key"))
                .await?
                .as_deref(),
            Some("tenant")
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn database_stores_open_nothing_until_used() -> laravel::Result<()> {
    let app = Application::configure()
        .replace_env(Env::from_iter([("CACHE_STORE", "database")]))
        .with_config(|config, _| {
            config.database.default = "unreachable".into();
            let mut unreachable = ConnectionConfig::new("postgres://omega@127.0.0.1:1/omega");
            unreachable.acquire_timeout = Duration::from_millis(100).into();
            config.database.add_connection("unreachable", unreachable);
        })
        .create();

    app.command("route:list --json").await.assert_successful();

    assert!(app.scope(async || cache::get::<i64>("key").await).await.is_err());
    Ok(())
}

#[tokio::test]
async fn missing_tables_and_invalid_table_names_are_errors() -> laravel::Result<()> {
    let directory = TempDir::new("cache-sqlite-invalid");
    let connection = sqlite(&directory);
    let app = Application::configure()
        .replace_env(Env::from_iter([("CACHE_STORE", "database")]))
        .with_config(move |config, _| {
            config.database.add_connection("sqlite", connection);
            config.database.default = "sqlite".into();
            config
                .cache
                .add_store("invalid", DatabaseStore::new().table("cache; DROP TABLE users"));
        })
        .create();
    assert!(app.scope(async || cache::get::<i64>("key").await).await.is_err());
    let invalid = app.resolve::<CacheManager>().await.store("invalid").unwrap_err();
    assert!(invalid.to_string().contains("must be letters, digits and underscores"));
    Ok(())
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires OMEGA_TEST_POSTGRES_URL pointing to a disposable database"]
async fn postgres_stores_values_in_their_tables() -> laravel::Result<()> {
    let url = std::env::var("OMEGA_TEST_POSTGRES_URL")?;
    let app = application(ConnectionConfig::new(url), DatabaseStore::new().without_pruning()).await?;

    app.scope(async || store_contract(&app).await).await?;
    app.scope(async || concurrency_contract(&app).await).await?;
    recreate_tables(&db_connection(&app).await?, &["omega_cache_locks"]).await?;
    app.scope(async || transaction_lock_contract(&app).await).await?;
    app.scope(transaction_increment_contract).await
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires OMEGA_TEST_MYSQL_URL pointing to a disposable database"]
async fn mysql_stores_values_in_their_tables() -> laravel::Result<()> {
    let url = std::env::var("OMEGA_TEST_MYSQL_URL")?;
    let app = application(ConnectionConfig::new(url), DatabaseStore::new().without_pruning()).await?;

    app.scope(async || store_contract(&app).await).await?;
    app.scope(async || concurrency_contract(&app).await).await?;
    recreate_tables(&db_connection(&app).await?, &["omega_cache_locks"]).await?;
    app.scope(async || transaction_lock_contract(&app).await).await?;
    app.scope(transaction_increment_contract).await
}

#[tokio::test]
async fn cache_prune_deletes_expired_values_and_locks() -> laravel::Result<()> {
    let directory = TempDir::new("cache-sqlite-prune");
    let app = application(sqlite(&directory), DatabaseStore::new().without_pruning()).await?;
    app.freeze_time();

    app.scope(async || {
        let cache = laravel::cache::store("database")?;
        let expiring: Vec<(String, i64)> = (0..2500).map(|n| (format!("expiring:{n}"), n)).collect();
        cache.put_many(expiring, Duration::from_secs(1)).await?;
        cache.put("kept", 1, HOUR).await?;
        cache.lock("expiring", Duration::from_secs(1)).acquire().await?;
        cache.lock("held", HOUR).acquire().await
    })
    .await?;
    app.travel(Duration::from_secs(2));

    app.command("cache:prune database")
        .await
        .assert_successful()
        .assert_error_output_contains("Expired entries pruned from cache store `database`.");

    assert_eq!(count_rows(&app, "omega_cache").await?, 1);
    assert_eq!(count_rows(&app, "omega_cache_locks").await?, 1);
    Ok(())
}

#[tokio::test]
async fn servers_sharing_the_tables_prune_once_per_interval() -> laravel::Result<()> {
    let directory = TempDir::new("cache-sqlite-background-prune");
    let first = application(sqlite(&directory), DatabaseStore::new()).await?;
    let second = application(sqlite(&directory), DatabaseStore::new()).await?;
    let connection = db_connection(&first).await?;
    let start = "2026-10-12T12:00:00Z".parse::<laravel::time::Timestamp>()?;
    let travel = |offset: Duration| {
        first.travel_to(start + offset);
        second.travel_to(start + offset);
    };

    let started = start.as_second();
    connection
        .query(db::sqlx::AssertSqlSafe(format!(
            "INSERT INTO omega_cache VALUES ('laravel_cache_old', '1', {})",
            started + 1
        )))
        .statement()
        .await?;
    connection
        .query(db::sqlx::AssertSqlSafe(format!(
            "INSERT INTO omega_cache_locks VALUES ('laravel:cache:prune:omega_cache', 'elsewhere', {})",
            started + 3600
        )))
        .statement()
        .await?;

    travel(Duration::from_secs(2));
    second
        .scope(async || laravel::cache::put("new", 1, HOUR * 2).await)
        .await?;
    first
        .scope(async || laravel::cache::put("newer", 1, HOUR * 2).await)
        .await?;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        count_expired(&first, "omega_cache").await?,
        1,
        "the expired value is still there"
    );

    travel(HOUR + Duration::from_secs(3));
    first
        .scope(async || laravel::cache::put("latest", 1, HOUR).await)
        .await?;
    assert!(
        eventually(async || Ok(count_expired(&first, "omega_cache").await? == 0)).await?,
        "the expired value is pruned"
    );
    assert_eq!(count_rows(&first, "omega_cache").await?, 3);
    Ok(())
}

#[tokio::test]
async fn stores_without_pruning_leave_expired_rows() -> laravel::Result<()> {
    let directory = TempDir::new("cache-sqlite-no-prune");
    let app = application(sqlite(&directory), DatabaseStore::new().without_pruning()).await?;
    app.freeze_time();

    app.scope(async || laravel::cache::put("old", 1, Duration::from_secs(1)).await)
        .await?;
    app.travel(Duration::from_secs(2));
    app.scope(async || laravel::cache::put("new", 1, HOUR).await).await?;
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert_eq!(count_expired(&app, "omega_cache").await?, 1);
    assert_eq!(count_rows(&app, "omega_cache_locks").await?, 0);
    Ok(())
}

#[tokio::test]
async fn background_pruning_clears_a_backlog_in_one_pass() -> laravel::Result<()> {
    let directory = TempDir::new("cache-sqlite-prune-backlog");
    let app = application(sqlite(&directory), DatabaseStore::new()).await?;
    app.freeze_time();

    app.scope(async || {
        let cache = laravel::cache::store("database")?;
        for batch in 0..5 {
            let expiring: Vec<(String, i64)> = (0..2500).map(|n| (format!("expiring:{batch}:{n}"), n)).collect();
            cache.put_many(expiring, Duration::from_secs(1)).await?;
        }
        Ok::<_, laravel::Error>(())
    })
    .await?;
    app.travel(HOUR + Duration::from_secs(2));
    app.scope(async || laravel::cache::put("new", 1, HOUR).await).await?;

    assert!(
        eventually(async || Ok(count_expired(&app, "omega_cache").await? == 0)).await?,
        "{} expired values are left after one prune",
        count_expired(&app, "omega_cache").await?
    );
    Ok(())
}

#[tokio::test]
async fn values_and_locks_last_at_least_their_lifetime() -> laravel::Result<()> {
    let directory = TempDir::new("cache-sqlite-whole-lifetime");
    let app = application(sqlite(&directory), DatabaseStore::new().without_pruning()).await?;
    let start = "2026-10-28T12:00:00.990Z".parse::<laravel::time::Timestamp>()?;

    app.travel_to(start);
    let first = app
        .scope(async || {
            laravel::cache::put("value", 1, Duration::from_secs(1)).await?;
            laravel::cache::lock("job", Duration::from_secs(1))?.acquire().await
        })
        .await?;
    app.travel_to(start + Duration::from_millis(10));
    let (value, second) = app
        .scope(async || {
            let value = laravel::cache::get::<i64>("value").await?;
            Ok::<_, laravel::Error>((
                value,
                laravel::cache::lock("job", Duration::from_secs(1))?.acquire().await?,
            ))
        })
        .await?;

    assert!(first);
    assert_eq!(value, Some(1), "a one-second value expired after 10 milliseconds");
    assert!(!second, "a second owner took a one-second lock 10 milliseconds later");
    Ok(())
}
