//! Opt-in reproduction of #557 using 1.2 million committed rows and the normal query planner.
//!
//! Run with a disposable superuser database in `LARAVEL_TEST_POSTGRES_URL`:
//! `cargo test --features database-postgres --test postgres_timestamp_benchmark -- --ignored --nocapture`
//! Set `LARAVEL_TIMESTAMP_BENCHMARK_REPORT` to save samples and full EXPLAIN plans as JSON.
//! Times measure PostgreSQL execution via EXPLAIN ANALYZE, not transfer/decoding of result rows.

use std::time::Instant;

use laravel::config::database::{ConnectionConfig, Database};
use laravel::db::sqlx::AssertSqlSafe;
use laravel::db::{AnyTransaction, DatabaseManager};
use laravel::time::Timestamp;
use serde_json::{Value, json};

const ROWS: u64 = 1_200_000;
const WARMUPS: usize = 2;
const RUNS: usize = 7;
const POLICY: &str = "CASE WHEN current_setting('app.issue557_team') = 'all' THEN true ELSE team_id = current_setting('app.issue557_team')::integer END";

fn has_temporal_index_condition(value: &Value) -> bool {
    match value {
        Value::Object(fields) => {
            fields
                .get("Index Cond")
                .and_then(Value::as_str)
                .is_some_and(|condition| condition.contains("published_at"))
                || fields.values().any(has_temporal_index_condition)
        }
        Value::Array(values) => values.iter().any(has_temporal_index_condition),
        _ => false,
    }
}

async fn sample(tx: &mut AnyTransaction<'_>, table: &str, cutoff: Timestamp, expected: u64) -> laravel::Result<Value> {
    let started = Instant::now();
    let explain = tx
        .query(AssertSqlSafe(format!(
            "EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) SELECT id FROM {table} WHERE published_at > $1"
        )))
        .bind(cutoff)
        .scalar::<Value>()
        .await?
        .expect("EXPLAIN returns a plan");
    let elapsed = started.elapsed().as_secs_f64() * 1000.0;
    let plan = &explain[0];
    // PostgreSQL 18 reports averaged row counts as JSON decimals, including whole row counts.
    assert_eq!(plan["Plan"]["Actual Rows"].as_f64(), Some(expected as f64));
    Ok(json!({
        "execution_ms": plan["Execution Time"],
        "planning_ms": plan["Planning Time"],
        "explain_roundtrip_ms": elapsed,
        "temporal_index_condition": has_temporal_index_condition(&plan["Plan"]),
        "explain": explain,
    }))
}

fn summary(samples: &[Value]) -> Value {
    let mut times: Vec<_> = samples
        .iter()
        .map(|sample| sample["execution_ms"].as_f64().unwrap())
        .collect();
    times.sort_by(f64::total_cmp);
    json!({
        "median_ms": times[times.len() / 2],
        "min_ms": times[0],
        "max_ms": times[times.len() - 1],
        "samples": samples,
    })
}

async fn compare(
    tx: &mut AnyTransaction<'_>,
    boundary: &str,
    before: &str,
    after: &str,
    results: &mut Vec<Value>,
) -> laravel::Result<()> {
    for (range, since, expected) in [
        ("five_minutes", "2025-12-31T23:55:00Z", 4),
        ("one_year", "2025-01-01T00:00:00Z", 525_599),
    ] {
        let cutoff: Timestamp = since.parse()?;
        let (mut old, mut new) = (Vec::new(), Vec::new());
        for round in 0..(WARMUPS + RUNS) {
            // Warm both relations, then alternate which schema runs first to limit cache/order bias.
            let (before_sample, after_sample) = if round % 2 == 0 {
                let old = sample(tx, before, cutoff, expected).await?;
                let new = sample(tx, after, cutoff, expected).await?;
                (old, new)
            } else {
                let new = sample(tx, after, cutoff, expected).await?;
                let old = sample(tx, before, cutoff, expected).await?;
                (old, new)
            };
            if range == "five_minutes" {
                assert_eq!(before_sample["temporal_index_condition"], boundary == "without_rls");
                assert_eq!(after_sample["temporal_index_condition"], true);
            }
            if round >= WARMUPS {
                old.push(before_sample);
                new.push(after_sample);
            }
        }
        let (old, new) = (summary(&old), summary(&new));
        let speedup = old["median_ms"].as_f64().unwrap() / new["median_ms"].as_f64().unwrap();
        println!(
            "{boundary}/{range}: {:.3} ms -> {:.3} ms (median, {speedup:.2}x)",
            old["median_ms"].as_f64().unwrap(),
            new["median_ms"].as_f64().unwrap()
        );
        results.push(json!({
            "boundary": boundary,
            "range": range,
            "cutoff": since,
            "returned_rows": expected,
            "before": old,
            "after": new,
            "speedup": speedup,
        }));
    }
    Ok(())
}

#[tokio::test]
#[ignore = "benchmark: requires a disposable PostgreSQL superuser database and creates 1.2 million rows per table"]
async fn timestamp_ranges_under_security_boundaries() -> laravel::Result<()> {
    let url = std::env::var("LARAVEL_TEST_POSTGRES_URL")?;
    let db =
        DatabaseManager::new(&Database::default(), "/tmp").connect(ConnectionConfig::new(url).max_connections(1))?;
    let suffix = ulid::Ulid::new().to_string().to_lowercase();
    let schema = format!("timestamp_bench_{suffix}");
    let role = format!("timestamp_reader_{suffix}");
    let mut setup = db.begin().await?;
    assert_eq!(
        setup
            .query("SELECT rolsuper FROM pg_roles WHERE rolname = current_user")
            .scalar::<bool>()
            .await?,
        Some(true)
    );
    setup
        .query(AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .statement()
        .await?;
    setup
        .query(AssertSqlSafe(format!("SET LOCAL search_path = {schema}, public")))
        .statement()
        .await?;
    for (table, old_schema) in [("before_events", true), ("after_events", false)] {
        setup
            .schema()
            .create(table, |columns| {
                columns.integer("id");
                columns.integer("team_id");
                if old_schema {
                    // date_time emits the same DDL as timestamp() before the #557 fix.
                    columns.date_time("published_at").index();
                } else {
                    columns.timestamp("published_at").index();
                }
            })
            .await?;
        setup
            .query(AssertSqlSafe(format!("ALTER TABLE {table} ENABLE ROW LEVEL SECURITY")))
            .statement()
            .await?;
        setup
            .query(AssertSqlSafe(format!(
                "CREATE POLICY tenant ON {table} USING ({POLICY})"
            )))
            .statement()
            .await?;
    }
    setup.query(AssertSqlSafe(format!(
        "INSERT INTO before_events SELECT i, i % 100, timestamp '2026-01-01 00:00:00' - i * interval '1 minute' FROM generate_series(1, {ROWS}) i"
    ))).statement().await?;
    setup
        .query("INSERT INTO after_events SELECT id, team_id, published_at AT TIME ZONE 'UTC' FROM before_events")
        .statement()
        .await?;
    for (view, table) in [("visible_before", "before_events"), ("visible_after", "after_events")] {
        setup
            .query(AssertSqlSafe(format!(
                "CREATE VIEW {view} WITH (security_barrier = true) AS SELECT * FROM {table} WHERE {POLICY}"
            )))
            .statement()
            .await?;
    }
    setup
        .query(AssertSqlSafe(format!("CREATE ROLE {role} NOSUPERUSER NOBYPASSRLS")))
        .statement()
        .await?;
    setup
        .query(AssertSqlSafe(format!("GRANT USAGE ON SCHEMA {schema} TO {role}")))
        .statement()
        .await?;
    setup
        .query(AssertSqlSafe(format!(
            "GRANT SELECT ON ALL TABLES IN SCHEMA {schema} TO {role}"
        )))
        .statement()
        .await?;
    setup.commit().await?;
    // Use committed, vacuumed data, allowing the planner to select parallel scans normally.
    for table in ["before_events", "after_events"] {
        db.query(AssertSqlSafe(format!("VACUUM ANALYZE {schema}.{table}")))
            .statement()
            .await?;
    }
    let mut tx = db.begin().await?;
    tx.query(AssertSqlSafe(format!("SET LOCAL search_path = {schema}, public")))
        .statement()
        .await?;
    tx.query("SET LOCAL app.issue557_team = 'all'").statement().await?;
    assert_eq!(
        tx.query("SHOW enable_seqscan").scalar::<String>().await?.as_deref(),
        Some("on")
    );
    assert_eq!(
        tx.query("SHOW TimeZone").scalar::<String>().await?.as_deref(),
        Some("UTC")
    );
    let version = tx.query("SELECT version()").scalar::<String>().await?.unwrap();
    let parameter_type = tx
        .query("SELECT pg_typeof($1)::text")
        .bind("2025-01-01T00:00:00Z".parse::<Timestamp>()?)
        .scalar::<String>()
        .await?;
    assert_eq!(parameter_type.as_deref(), Some("timestamp with time zone"));
    let mut settings = serde_json::Map::new();
    for setting in [
        "shared_buffers",
        "jit",
        "max_parallel_workers_per_gather",
        "plan_cache_mode",
        "random_page_cost",
        "seq_page_cost",
    ] {
        let value = tx
            .query(AssertSqlSafe(format!("SHOW {setting}")))
            .scalar::<String>()
            .await?;
        settings.insert(setting.into(), json!(value));
    }
    let column_types = tx.query("SELECT table_name, data_type FROM information_schema.columns WHERE table_schema = current_schema() AND column_name = 'published_at' AND table_name IN ('before_events', 'after_events') ORDER BY table_name").select().await?;
    let column_types: Vec<Value> = column_types
        .iter()
        .map(|row| {
            Ok(json!({
                "table": row.try_get::<String>("table_name")?,
                "type": row.try_get::<String>("data_type")?,
            }))
        })
        .collect::<laravel::Result<_>>()?;
    println!("{version}; {ROWS} rows per table, {WARMUPS} warmups and {RUNS} measured samples");
    let mut results = Vec::new();
    compare(&mut tx, "without_rls", "before_events", "after_events", &mut results).await?;
    tx.query(AssertSqlSafe(format!("SET LOCAL ROLE {role}")))
        .statement()
        .await?;
    assert_eq!(
        tx.query("SELECT NOT rolsuper AND NOT rolbypassrls FROM pg_roles WHERE rolname = current_user")
            .scalar::<bool>()
            .await?,
        Some(true)
    );
    compare(&mut tx, "rls", "before_events", "after_events", &mut results).await?;
    compare(
        &mut tx,
        "security_barrier",
        "visible_before",
        "visible_after",
        &mut results,
    )
    .await?;
    tx.rollback().await?;
    db.query(AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
        .statement()
        .await?;
    db.query(AssertSqlSafe(format!("DROP ROLE {role}"))).statement().await?;
    let report = json!({
        "postgres": version,
        "rows_per_table": ROWS,
        "distribution": "one row per minute, descending from 2026-01-01T00:00:00Z; 100 teams; policy allows all 1.2 million rows",
        "warmups_per_variant": WARMUPS,
        "samples_per_variant": RUNS,
        "measurement": "EXPLAIN ANALYZE execution time in milliseconds; TIMING OFF; BUFFERS; default planner; not result transfer/decoding",
        "column_types": column_types,
        "parameter_type": parameter_type,
        "settings": settings,
        "results": results,
    });
    if let Ok(path) = std::env::var("LARAVEL_TIMESTAMP_BENCHMARK_REPORT") {
        std::fs::write(&path, serde_json::to_vec_pretty(&report)?)?;
        println!("Full report: {path}");
    }
    db.close().await;
    Ok(())
}
