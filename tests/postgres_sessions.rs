use std::time::Duration;

use laravel::config::database::{ConnectionConfig, Database, Endpoint, Host, TargetSessionAttrs};
use laravel::db::DatabaseManager;
use laravel::db::sqlx::AssertSqlSafe;
use laravel::db::sqlx::Postgres;

fn config(url: &str) -> ConnectionConfig {
    let mut config = ConnectionConfig::new(url).max_connections(1);
    config.acquire_timeout = Duration::from_secs(2).into();
    config
}

fn manager() -> DatabaseManager {
    DatabaseManager::new(&Database::default(), "/tmp")
}

fn urls(urls: impl IntoIterator<Item = String>) -> Endpoint {
    Endpoint {
        hosts: urls.into_iter().map(Host::Url).collect(),
        ..Endpoint::default()
    }
}

fn host(url: &str, name: &str, read_only: bool) -> String {
    let mut url = url::Url::parse(url).unwrap();
    url.query_pairs_mut().append_pair("application_name", name);
    if read_only {
        url.query_pairs_mut()
            .append_pair("options[default_transaction_read_only]", "on");
    }
    url.into()
}

#[rstest::rstest]
#[case::source_url("source")]
#[case::writer_url("writer")]
#[case::environment("environment")]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL pointing to a disposable PostgreSQL database"]
async fn writer_url_rejects_a_read_only_session(#[case] location: &str) -> laravel::Result<()> {
    let base = std::env::var("LARAVEL_TEST_POSTGRES_URL")?;
    let mut url = url::Url::parse(&base)?;
    url.query_pairs_mut()
        .append_pair("target_session_attrs", "read-write")
        .append_pair("options[default_transaction_read_only]", "on");
    let db = match location {
        "source" => manager().connect(config(url.as_str()))?,
        "writer" => manager().connect(config(&base).write(Endpoint::new(url.to_string())))?,
        "environment" => {
            let env =
                laravel::config::Env::from_iter([("DATABASE_URL", base.as_str()), ("DB_WRITE_URL", url.as_str())]);
            let definition = Database::from_env(&env);
            DatabaseManager::new(&definition, "/tmp").default_connection()?
        }
        _ => unreachable!(),
    }
    .typed::<Postgres>()?;
    let error = db
        .acquire()
        .await
        .expect_err("a read-only session must not qualify as read-write");
    assert!(format!("{error:?}").contains("read-write"), "{error:?}");
    db.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL"]
async fn default_any_and_explicit_any_keep_read_only_sessions() -> laravel::Result<()> {
    let url = host(&std::env::var("LARAVEL_TEST_POSTGRES_URL")?, "any", true);
    for explicit in [false, true] {
        let mut parsed = url::Url::parse(&url)?;
        let mut config = config(&url);
        if explicit {
            parsed
                .query_pairs_mut()
                .append_pair("target_session_attrs", "read-write");
            config.write = Some(Endpoint::new(parsed.to_string()).target_session_attrs(TargetSessionAttrs::Any));
        }
        let db = manager().connect(config)?.typed::<Postgres>()?;
        assert_eq!(
            db.query("SHOW transaction_read_only")
                .scalar::<String>()
                .await?
                .as_deref(),
            Some("on")
        );
        db.close().await;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL"]
async fn checked_endpoints_skip_unavailable_and_read_only_hosts_concurrently() -> laravel::Result<()> {
    use futures_util::future::try_join_all;
    let url = std::env::var("LARAVEL_TEST_POSTGRES_URL")?;
    let unavailable = std::net::TcpListener::bind("127.0.0.1:0")?;
    let address = unavailable.local_addr()?;
    drop(unavailable);
    let db = manager()
        .connect(
            config(&url).write(
                urls([
                    host(&url, "read-only", true),
                    format!("postgres://postgres@{address}/laravel"),
                    host(&url, "writable", false),
                ])
                .target_session_attrs(TargetSessionAttrs::ReadWrite),
            ),
        )?
        .typed::<Postgres>()?;
    let results = try_join_all((0..8).map(|_| {
        db.query("SELECT current_setting('application_name')")
            .scalar::<String>()
    }))
    .await?;
    assert!(results.iter().all(|name| name.as_deref() == Some("writable")));
    db.query("CREATE TEMP TABLE session_selection_writes (id integer)")
        .statement()
        .await?;
    db.query("INSERT INTO session_selection_writes VALUES (1)")
        .insert()
        .await?;
    db.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL"]
async fn parked_sessions_are_checked_again_before_the_next_query() -> laravel::Result<()> {
    let url = std::env::var("LARAVEL_TEST_POSTGRES_URL")?;
    let db = manager()
        .connect(
            config(&url).write(
                urls([host(&url, "node-a", false), host(&url, "node-b", false)])
                    .target_session_attrs(TargetSessionAttrs::ReadWrite),
            ),
        )?
        .typed::<Postgres>()?;
    let first = db
        .query("SELECT current_setting('application_name')")
        .scalar::<String>()
        .await?;
    db.query("SET default_transaction_read_only = on").statement().await?;
    let second = db
        .query("SELECT current_setting('application_name')")
        .scalar::<String>()
        .await?;
    assert_ne!(first, second, "the parked read-only session must be discarded");
    let mut tx = db.begin().await?;
    let pid = tx.query("SELECT pg_backend_pid()").scalar::<i32>().await?;
    tx.query("SET LOCAL default_transaction_read_only = on")
        .statement()
        .await?;
    assert_eq!(tx.query("SELECT pg_backend_pid()").scalar::<i32>().await?, pid);
    tx.rollback().await?;
    db.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL"]
async fn native_options_are_checked_after_initialization() -> laravel::Result<()> {
    let url = std::env::var("LARAVEL_TEST_POSTGRES_URL")?;
    let config = ConnectionConfig::postgres(url.parse()?)
        .initialize("SET default_transaction_read_only = on")
        .write(Endpoint::default().target_session_attrs(TargetSessionAttrs::ReadWrite));
    let db = manager().connect(config)?.typed::<Postgres>()?;
    assert!(format!("{:?}", db.acquire().await.unwrap_err()).contains("read-write"));
    db.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL"]
async fn address_hosts_inherit_selection_but_full_urls_replace_it() -> laravel::Result<()> {
    let url = host(&std::env::var("LARAVEL_TEST_POSTGRES_URL")?, "inherited", true);
    let mut source = url::Url::parse(&url)?;
    source
        .query_pairs_mut()
        .append_pair("target_session_attrs", "read-write");
    let address = format!("{}:{}", source.host_str().unwrap(), source.port().unwrap_or(5432));
    let db = manager()
        .connect(config(source.as_str()).write(Endpoint::hosts([address])))?
        .typed::<Postgres>()?;
    assert!(db.acquire().await.is_err());
    db.close().await;
    let db = manager()
        .connect(config(source.as_str()).write(Endpoint::new(url)))?
        .typed::<Postgres>()?;
    assert_eq!(
        db.query("SHOW transaction_read_only")
            .scalar::<String>()
            .await?
            .as_deref(),
        Some("on")
    );
    db.close().await;
    Ok(())
}

#[rstest::rstest]
#[case::cancel(true)]
#[case::timeout(false)]
#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL"]
async fn canceled_or_timed_out_probes_discard_connections_and_release_permits(
    #[case] cancel: bool,
) -> laravel::Result<()> {
    use std::sync::atomic::Ordering;
    let url = std::env::var("LARAVEL_TEST_POSTGRES_URL")?;
    let proxy = super::postgres_proxy::PostgresProxy::new(&url).await?;
    let mut config = config(&proxy.url).write(Endpoint::default().target_session_attrs(TargetSessionAttrs::ReadWrite));
    config.acquire_timeout = Duration::from_millis(500).into();
    let db = manager().connect(config)?.typed::<Postgres>()?;
    let first = db.query("SELECT pg_backend_pid()").scalar::<i32>().await?;
    proxy.pause_select.store(true, Ordering::Release);
    let mut acquire = Box::pin(db.acquire());
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::select! {
            () = proxy.started.notified() => {},
            _ = &mut acquire => panic!("the probe completed before the proxy released it"),
        }
    })
    .await?;
    if cancel {
        drop(acquire);
    } else {
        assert!(acquire.await.is_err());
    }
    proxy.release.notify_one();
    let second = db.query("SELECT pg_backend_pid()").scalar::<i32>().await?;
    assert_ne!(first, second);
    db.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires LARAVEL_TEST_POSTGRES_URL"]
async fn an_interrupted_non_idempotent_write_is_not_replayed() -> laravel::Result<()> {
    use std::sync::atomic::Ordering;
    let url = std::env::var("LARAVEL_TEST_POSTGRES_URL")?;
    let proxy = super::postgres_proxy::PostgresProxy::new(&url).await?;
    let db = manager()
        .connect(config(&proxy.url).write(Endpoint::default().target_session_attrs(TargetSessionAttrs::ReadWrite)))?
        .typed::<Postgres>()?;
    let observer = manager().connect(config(&url))?.typed::<Postgres>()?;
    let table = format!("session_write_{}", ulid::Ulid::new().to_string().to_lowercase());
    observer
        .query(AssertSqlSafe(format!(
            "CREATE TABLE {table} (id bigserial PRIMARY KEY, value integer)"
        )))
        .statement()
        .await?;
    proxy.pause_write.store(true, Ordering::Release);
    let mut write = Box::pin(
        db.query(AssertSqlSafe(format!(
            "INSERT INTO {table} (value) VALUES (42) RETURNING id"
        )))
        .insert_returning_id(),
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::select! {
            () = proxy.started.notified() => {},
            _ = &mut write => panic!("the write completed before its response was released"),
        }
    })
    .await?;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if observer
                .query(AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
                .scalar::<i64>()
                .await?
                == Some(1)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok::<_, laravel::Error>(())
    })
    .await??;
    proxy.disconnect_after_release.store(true, Ordering::Release);
    proxy.release.notify_one();
    assert!(write.await.is_err());
    assert_eq!(
        observer
            .query(AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
            .scalar::<i64>()
            .await?,
        Some(1)
    );
    observer
        .query(AssertSqlSafe(format!("DROP TABLE {table}")))
        .statement()
        .await?;
    db.close().await;
    observer.close().await;
    Ok(())
}
