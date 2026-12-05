//! Opt-in benchmark: `python3 scripts/test-postgres-session-selection --benchmark`.
//! Uses pg_stat_statements in an isolated PostgreSQL server to verify the number of probes.

use std::time::Instant;

use laravel::config::database::{ConnectionConfig, Database, Endpoint, TargetSessionAttrs};
use laravel::db::sqlx::Postgres;
use laravel::db::{Connection, DatabaseManager};
use serde_json::{Value, json};

const OPERATIONS: usize = 1_000;
const WARMUPS: usize = 2;
const RUNS: usize = 7;

async fn batch(db: &Connection<Postgres>) -> laravel::Result<(f64, Vec<f64>)> {
    let started = Instant::now();
    let mut latencies = Vec::with_capacity(OPERATIONS);
    for _ in 0..OPERATIONS {
        let operation = Instant::now();
        assert_eq!(db.query("SELECT 1::int4").scalar::<i32>().await?, Some(1));
        latencies.push(operation.elapsed().as_secs_f64() * 1_000_000.0);
    }
    Ok((started.elapsed().as_secs_f64() * 1000.0, latencies))
}

fn summary(batches: &[Value], latencies: &mut [f64]) -> Value {
    let mut times: Vec<_> = batches
        .iter()
        .map(|sample| sample["elapsed_ms"].as_f64().unwrap())
        .collect();
    times.sort_by(f64::total_cmp);
    latencies.sort_by(f64::total_cmp);
    let median = times[times.len() / 2];
    json!({
        "median_batch_ms": median,
        "operations_per_second": OPERATIONS as f64 * 1000.0 / median,
        "p50_operation_us": latencies[latencies.len() / 2],
        "p95_operation_us": latencies[latencies.len() * 95 / 100],
        "batches": batches,
        "operation_latencies_us": latencies,
    })
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL server with pg_stat_statements; run the disposable fixture script"]
async fn checkout_overhead_and_probe_counts() -> laravel::Result<()> {
    let url = std::env::var("LARAVEL_TEST_POSTGRES_URL")?;
    let manager = DatabaseManager::new(&Database::default(), "/tmp");
    let observer = manager
        .connect(ConnectionConfig::new(&url).max_connections(1))?
        .typed::<Postgres>()?;
    let any = manager
        .connect(ConnectionConfig::new(&url).max_connections(1))?
        .typed::<Postgres>()?;
    let checked = manager
        .connect(
            ConnectionConfig::new(&url)
                .max_connections(1)
                .write(Endpoint::default().target_session_attrs(TargetSessionAttrs::ReadWrite)),
        )?
        .typed::<Postgres>()?;
    for _ in 0..WARMUPS {
        batch(&any).await?;
        batch(&checked).await?;
    }
    let (mut old, mut new, mut old_latencies, mut new_latencies) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for round in 0..RUNS {
        for check in if round % 2 == 0 { [false, true] } else { [true, false] } {
            observer.query("SELECT pg_stat_statements_reset()").statement().await?;
            let (elapsed, latencies) = batch(if check { &checked } else { &any }).await?;
            let probes = observer.query("SELECT COALESCE(SUM(calls), 0)::bigint FROM pg_stat_statements WHERE query LIKE 'SELECT NOT pg_catalog.pg_is_in_recovery()%'").scalar::<i64>().await?.unwrap();
            assert_eq!(probes, if check { OPERATIONS as i64 } else { 0 });
            let sample = json!({"elapsed_ms": elapsed, "probes": probes});
            if check {
                new.push(sample);
                new_latencies.extend(latencies);
            } else {
                old.push(sample);
                old_latencies.extend(latencies);
            }
        }
    }
    let any_result = summary(&old, &mut old_latencies);
    let checked_result = summary(&new, &mut new_latencies);
    let report = json!({
        "postgres": observer.query("SELECT version()").scalar::<String>().await?,
        "optimized_build": !cfg!(debug_assertions),
        "operations_per_batch": OPERATIONS,
        "warmup_batches_per_mode": WARMUPS,
        "measured_batches_per_mode": RUNS,
        "measurement": "client wall-clock for sequential SELECT 1 through framework acquisition and parked connection reuse; alternating modes",
        "any": any_result,
        "read_write": checked_result,
    });
    println!(
        "Any: {:.3} ms/1000 ops; ReadWrite: {:.3} ms/1000 ops; p95 {:.3} -> {:.3} us",
        report["any"]["median_batch_ms"].as_f64().unwrap(),
        report["read_write"]["median_batch_ms"].as_f64().unwrap(),
        report["any"]["p95_operation_us"].as_f64().unwrap(),
        report["read_write"]["p95_operation_us"].as_f64().unwrap()
    );
    if let Ok(path) = std::env::var("LARAVEL_SESSION_BENCHMARK_REPORT") {
        std::fs::write(path, serde_json::to_vec_pretty(&report)?)?;
    }
    checked.close().await;
    any.close().await;
    observer.close().await;
    Ok(())
}
