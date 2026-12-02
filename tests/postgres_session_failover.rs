//! Run through `python3 scripts/test-postgres-session-selection`, which owns the disposable nodes.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use laravel::config::database::{ConnectionConfig, Database, Endpoint, Host, TargetSessionAttrs};
use laravel::db::DatabaseManager;
use laravel::db::sqlx::{AssertSqlSafe, Postgres, Row as _};
use serde_json::json;

#[tokio::test]
#[ignore = "requires the two-node disposable fixture in scripts/test-postgres-session-selection"]
async fn real_promotion_keeps_the_same_hosts() -> laravel::Result<()> {
    let primary = std::env::var("LARAVEL_TEST_POSTGRES_URL")?;
    let standby = std::env::var("LARAVEL_TEST_POSTGRES_STANDBY_URL")?;
    let state = PathBuf::from(std::env::var("LARAVEL_TEST_POSTGRES_FAILOVER_DIR")?);
    let hosts = [(&primary, "node-a"), (&standby, "node-b")].map(|(url, name)| {
        let mut url = url::Url::parse(url).unwrap();
        url.query_pairs_mut().append_pair("application_name", name);
        url.to_string()
    });
    let config = ConnectionConfig::new(primary).max_connections(2).write(
        Endpoint {
            hosts: hosts.into_iter().map(Host::Url).collect(),
            ..Endpoint::default()
        }
        .target_session_attrs(TargetSessionAttrs::ReadWrite),
    );
    let db = DatabaseManager::new(&Database::default(), "/tmp")
        .connect(config)?
        .typed::<Postgres>()?;
    assert_eq!(
        db.query("SELECT current_setting('application_name')")
            .scalar::<String>()
            .await?
            .as_deref(),
        Some("node-a")
    );
    let table = format!("session_failover_{}", ulid::Ulid::new().to_string().to_lowercase());
    db.query(AssertSqlSafe(format!(
        "CREATE TABLE {table} (id integer PRIMARY KEY, value integer)"
    )))
    .statement()
    .await?;
    db.query(AssertSqlSafe(format!("INSERT INTO {table} VALUES (1, 0)")))
        .insert()
        .await?;
    let mut pending = db.begin().await?;
    pending
        .query(AssertSqlSafe(format!("INSERT INTO {table} VALUES (2, 100)")))
        .insert()
        .await?;
    // Keep a clean connection parked while another connection holds the interrupted transaction.
    db.clone()
        .outside_transaction()
        .query("SELECT 1")
        .scalar::<i32>()
        .await?;
    std::fs::write(state.join("ready"), "ready")?;
    tokio::time::timeout(Duration::from_secs(150), async {
        while !state.join("promoted").exists() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await?;
    let started = Instant::now();
    let value = db
        .clone()
        .outside_transaction()
        .query(AssertSqlSafe(format!(
            "UPDATE {table} SET value = value + 1 WHERE id = 1 RETURNING value"
        )))
        .update_returning()
        .await?;
    let acquisition_and_write_ms = started.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(value.unwrap().try_get::<i32, _>("value")?, 1);
    assert!(
        pending.commit().await.is_err(),
        "an interrupted transaction must not move to the new primary"
    );
    assert_eq!(
        db.query("SELECT current_setting('application_name')")
            .scalar::<String>()
            .await?
            .as_deref(),
        Some("node-b")
    );
    assert_eq!(
        db.query(AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
            .scalar::<i64>()
            .await?,
        Some(1)
    );
    assert_eq!(
        db.query(AssertSqlSafe(format!("SELECT value FROM {table} WHERE id = 1")))
            .scalar::<i32>()
            .await?,
        Some(1)
    );
    db.query(AssertSqlSafe(format!("DROP TABLE {table}")))
        .statement()
        .await?;
    let result = json!({
        "first_successful_acquisition_and_write_ms": acquisition_and_write_ms,
        "same_host_list": true,
        "old_primary_reachable_as_standby": true,
        "interrupted_transaction_replayed": false,
    });
    std::fs::write(state.join("result.json"), serde_json::to_vec_pretty(&result)?)?;
    println!("{result}");
    db.close().await;
    Ok(())
}
