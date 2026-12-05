//! Run against an isolated PostgreSQL database: ISSUE585_DATABASE_URL=... cargo test
//! --features database-postgres,database-sqlx --test postgres_sqlx_handle -- --ignored
use futures_util::TryStreamExt as _;
use laravel::config::database::{CheckoutPing, ConnectionConfig, Database};
use laravel::db::{
    Connection, DatabaseManager,
    sqlx::{self, Postgres},
};
use std::time::{Duration, Instant};
#[path = "fixtures/postgres_ping_proxy.rs"]
mod postgres_ping_proxy;
use postgres_ping_proxy::PingProxy;

fn url() -> String {
    std::env::var("ISSUE585_DATABASE_URL").expect("set ISSUE585_DATABASE_URL to an isolated PostgreSQL database")
}
fn connection(url: &str, ping: CheckoutPing, max: u32) -> laravel::Result<Connection<Postgres>> {
    DatabaseManager::new(&Database::default(), ".")
        .connect(ConnectionConfig::new(url).checkout_ping(ping).max_connections(max))?
        .typed()
}
async fn kill(admin: &sqlx::PgPool, pids: &[i32]) -> sqlx::Result<()> {
    for pid in pids {
        assert!(
            sqlx::query_scalar::<_, bool>("SELECT pg_terminate_backend($1)")
                .bind(pid)
                .fetch_one(admin)
                .await?
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn retained_handle_survives_original_raw_pool_reproduction_and_raw_only_errors() -> laravel::Result<()> {
    let url = url();
    let admin = sqlx::PgPool::connect(&url).await?;
    let connection = connection(&url, CheckoutPing::Never, 3)?;
    let handle = connection.sqlx();
    for framework in [true, false] {
        let old = connection.native_pool().await?;
        let mut held = Vec::new();
        let mut pids = Vec::new();
        for _ in 0..3 {
            let mut conn = old.acquire().await?;
            pids.push(
                sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()")
                    .fetch_one(&mut *conn)
                    .await?,
            );
            held.push(conn);
        }
        drop(held);
        tokio::time::timeout(Duration::from_secs(2), async {
            while old.num_idle() != 3 {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        kill(&admin, &pids).await?;
        let started = Instant::now();
        if framework {
            assert!(connection.query("SELECT 1").select().await.is_err());
        } else {
            let error = sqlx::query("SELECT 1").execute(&handle).await.unwrap_err();
            assert!(
                matches!(error, sqlx::Error::Io(_) | sqlx::Error::Database(_)),
                "{error:?}"
            );
        }
        assert!(old.is_closed());
        assert!(matches!(old.acquire().await, Err(sqlx::Error::PoolClosed)));
        assert_eq!(sqlx::query_scalar::<_, i32>("SELECT 42").fetch_one(&handle).await?, 42);
        eprintln!(
            "recovery framework={framework}: {:.3} ms",
            started.elapsed().as_secs_f64() * 1000.
        );
    }
    let error = sqlx::query("SELECT 1/0").execute(&handle).await.unwrap_err();
    assert_eq!(
        error.as_database_error().and_then(|e| e.code()).as_deref(),
        Some("22012")
    );
    assert!(!connection.native_pool().await?.is_closed());
    connection.close().await;
    admin.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn checkout_policy_counts_one_ping_per_reuse_and_handles_parked_connections() -> laravel::Result<()> {
    for policy in [CheckoutPing::Never, CheckoutPing::default(), CheckoutPing::Always] {
        let proxy = PingProxy::new(&url()).await?;
        let connection = connection(&proxy.url, policy, 1)?;
        let handle = connection.sqlx();
        // First checkout opens a physical connection; the next operations reuse the parked one.
        sqlx::query("SELECT 1").execute(&handle).await?;
        let before = proxy.count();
        for _ in 0..10 {
            sqlx::query("SELECT 1").execute(&handle).await?;
        }
        assert_eq!(
            proxy.count() - before,
            if policy == CheckoutPing::Always { 10 } else { 0 },
            "{policy:?}"
        );
        // Framework queries must obey exactly the same parking policy.
        let before = proxy.count();
        for _ in 0..10 {
            connection.query("SELECT 1").select().await?;
        }
        assert_eq!(
            proxy.count() - before,
            if policy == CheckoutPing::Always { 10 } else { 0 },
            "framework {policy:?}"
        );
        // SQLx's raw pool path also applies the policy (check-in adds its own ping).
        let raw = connection.native_pool().await?;
        connection.query("SELECT 1").select().await?;
        tokio::time::timeout(Duration::from_secs(3), async {
            while raw.num_idle() != 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        let before = proxy.count();
        let acquired = raw.acquire().await?;
        assert_eq!(proxy.count() - before, usize::from(policy == CheckoutPing::Always));
        drop(acquired);
        connection.close().await;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn always_ping_discards_recently_dead_parked_connection_without_query_failure() -> laravel::Result<()> {
    let url = url();
    let admin = sqlx::PgPool::connect(&url).await?;
    let connection = connection(&url, CheckoutPing::Always, 1)?;
    let handle = connection.sqlx();
    let pid = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()")
        .fetch_one(&handle)
        .await?;
    kill(&admin, &[pid]).await?;
    let next = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()")
        .fetch_one(&handle)
        .await?;
    assert_ne!(pid, next);
    connection.close().await;
    admin.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn waiters_move_to_new_generation_and_stream_cancellation_releases_capacity() -> laravel::Result<()> {
    let connection = connection(&url(), CheckoutPing::default(), 1)?;
    let handle = connection.sqlx();
    let old = handle.acquire().await?;
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let handle = handle.clone();
        tasks.spawn(async move { sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(&handle).await });
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
    connection.disconnect();
    drop(old);
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(result) = tasks.join_next().await {
            assert_eq!(result.unwrap().unwrap(), 1);
        }
    })
    .await?;
    let mut stream = sqlx::query("SELECT generate_series(1, 100000)").fetch(&handle);
    assert!(stream.try_next().await?.is_some());
    drop(stream);
    assert_eq!(sqlx::query_scalar::<_, i32>("SELECT 2").fetch_one(&handle).await?, 2);
    connection.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn canceled_or_timed_out_parked_ping_discards_connection_and_permits() -> laravel::Result<()> {
    let proxy = PingProxy::new(&url()).await?;
    let connection = DatabaseManager::new(&Database::default(), ".")
        .connect(
            ConnectionConfig::new(&proxy.url)
                .checkout_ping(CheckoutPing::Always)
                .max_connections(1)
                .acquire_timeout({
                    use laravel::time::ToSpan as _;
                    150.milliseconds()
                }),
        )?
        .typed::<Postgres>()?;
    let handle = connection.sqlx();
    for cancel in [true, false] {
        let before = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()")
            .fetch_one(&handle)
            .await?;
        proxy.hold_ping.store(true, std::sync::atomic::Ordering::Release);
        let task = tokio::spawn({
            let handle = handle.clone();
            async move { handle.acquire().await }
        });
        tokio::time::timeout(Duration::from_secs(2), proxy.ping_started.notified()).await?;
        if cancel {
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
        } else {
            assert!(matches!(task.await?, Err(sqlx::Error::PoolTimedOut)));
        }
        proxy.release_ping.notify_one();
        let after = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()")
            .fetch_one(&handle)
            .await?;
        assert_ne!(before, after);
    }
    connection.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn lost_query_is_not_replayed_and_keeps_its_sqlstate() -> laravel::Result<()> {
    let connection = connection(&url(), CheckoutPing::Never, 1)?;
    let handle = connection.sqlx();
    sqlx::query("DROP SEQUENCE IF EXISTS issue585_no_replay")
        .execute(&handle)
        .await?;
    sqlx::query("CREATE SEQUENCE issue585_no_replay")
        .execute(&handle)
        .await?;
    let error = sqlx::query("WITH effect AS MATERIALIZED (SELECT nextval('issue585_no_replay')) SELECT pg_terminate_backend(pg_backend_pid()) FROM effect")
        .execute(&handle).await.unwrap_err();
    assert_eq!(
        error.as_database_error().and_then(|e| e.code()).as_deref(),
        Some("57P01")
    );
    let (last, called): (i64, bool) = sqlx::query_as("SELECT last_value, is_called FROM issue585_no_replay")
        .fetch_one(&handle)
        .await?;
    assert_eq!((last, called), (1, true));
    sqlx::query("DROP SEQUENCE issue585_no_replay").execute(&handle).await?;
    connection.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn idle_after_checks_parked_connections_only_after_threshold() -> laravel::Result<()> {
    let proxy = PingProxy::new(&url()).await?;
    let connection = connection(
        &proxy.url,
        CheckoutPing::IdleAfter(Duration::from_millis(100).into()),
        1,
    )?;
    let handle = connection.sqlx();
    sqlx::query("SELECT 1").execute(&handle).await?;
    let before = proxy.count();
    tokio::time::sleep(Duration::from_millis(150)).await;
    sqlx::query("SELECT 1").execute(&handle).await?;
    assert_eq!(proxy.count() - before, 1);
    sqlx::query("SELECT 1").execute(&handle).await?;
    assert_eq!(proxy.count() - before, 1);
    connection.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "release benchmark; requires isolated PostgreSQL"]
async fn benchmark_healthy_sqlx_handle() -> laravel::Result<()> {
    for label in ["raw", "handle-default", "handle-always"] {
        let proxy = PingProxy::new(&url()).await?;
        let policy = if label == "handle-always" {
            CheckoutPing::Always
        } else {
            CheckoutPing::default()
        };
        let connection = connection(&proxy.url, policy, 1)?;
        let handle = connection.sqlx();
        let raw = connection.native_pool().await?;
        let mut batches = Vec::new();
        let mut counts = Vec::new();
        let mut latencies = Vec::new();
        for batch in 0..9 {
            let before = proxy.count();
            let started = Instant::now();
            for _ in 0..1000 {
                let operation = Instant::now();
                let value: i32 = if label == "raw" {
                    sqlx::query_scalar("SELECT 1").fetch_one(&raw).await?
                } else {
                    sqlx::query_scalar("SELECT 1").fetch_one(&handle).await?
                };
                assert_eq!(value, 1);
                if batch >= 2 {
                    latencies.push(operation.elapsed().as_secs_f64() * 1e6);
                }
            }
            if batch >= 2 {
                batches.push(started.elapsed().as_secs_f64());
                counts.push(proxy.count() - before);
            }
        }
        batches.sort_by(f64::total_cmp);
        latencies.sort_by(f64::total_cmp);
        eprintln!(
            "{label}: p50={:.3} p95={:.3} p99={:.3} us",
            latencies[3500], latencies[6650], latencies[6930]
        );
        eprintln!(
            "{label}: median {:.3} us/op; {:.0} ops/s; batches(s)={batches:?}; pings/1000={counts:?}",
            batches[3] * 1000.,
            1000. / batches[3]
        );
        connection.close().await;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn always_policy_preserves_pinned_test_connection_and_savepoint_recovery() -> laravel::Result<()> {
    let url = url();
    let app = laravel::Application::configure()
        .replace_env(laravel::config::Env::from_iter([
            ("APP_ENV", "testing"),
            ("DATABASE_URL", url.as_str()),
        ]))
        .with_config(|config, _| {
            for connection in config.database.connections.values_mut() {
                connection.checkout_ping = CheckoutPing::Always;
            }
        })
        .refresh_database()
        .create();
    let manager = app.resolve::<DatabaseManager>().await;
    let connection = manager.default_connection()?.typed::<Postgres>()?;
    let handle = connection.sqlx();
    let before = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()")
        .fetch_one(&handle)
        .await?;
    sqlx::query("CREATE TEMP TABLE pinned_records(value INTEGER UNIQUE)")
        .execute(&handle)
        .await?;
    sqlx::query("INSERT INTO pinned_records VALUES (1)")
        .execute(&handle)
        .await?;
    let error = sqlx::query("INSERT INTO pinned_records VALUES (1)")
        .execute(&handle)
        .await
        .unwrap_err();
    assert_eq!(
        error.as_database_error().and_then(|e| e.code()).as_deref(),
        Some("23505")
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pinned_records")
            .fetch_one(&handle)
            .await?,
        1
    );
    let after = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()")
        .fetch_one(&handle)
        .await?;
    assert_eq!(before, after);
    manager.shutdown().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn delayed_old_query_failure_does_not_retire_the_new_generation() -> laravel::Result<()> {
    let url = url();
    let admin = sqlx::PgPool::connect(&url).await?;
    for framework in [false, true] {
        let connection = connection(&url, CheckoutPing::Never, 1)?;
        let handle = connection.sqlx();
        let old_pid = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()")
            .fetch_one(&handle)
            .await?;
        let task = tokio::spawn({
            let connection = connection.clone();
            let handle = handle.clone();
            async move {
                if framework {
                    connection.query("SELECT pg_sleep(60)").select().await.map(|_| ())
                } else {
                    sqlx::query("SELECT pg_sleep(60)")
                        .execute(&handle)
                        .await
                        .map(|_| ())
                        .map_err(laravel::Error::from)
                }
            }
        });
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let sleeping: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE pid = $1 AND wait_event = 'PgSleep')",
                )
                .bind(old_pid)
                .fetch_one(&admin)
                .await?;
                if sleeping {
                    return Ok::<_, sqlx::Error>(());
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await??;
        connection.disconnect();
        let healthy = connection.native_pool().await?;
        let new_pid = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()")
            .fetch_one(&handle)
            .await?;
        kill(&admin, &[old_pid]).await?;
        assert!(task.await?.is_err());
        assert!(
            !healthy.is_closed(),
            "late failure closed the healthy generation; framework={framework}"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()")
                .fetch_one(&handle)
                .await?,
            new_pid
        );
        connection.close().await;
    }
    admin.close().await;
    Ok(())
}
