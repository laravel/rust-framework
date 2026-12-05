# SQLx handle validation (#585)

Validated on PostgreSQL 18.7 and 16.4, MySQL 8.4.13, and SQLite. Rust 1.100.1,
Linux, AMD Ryzen 5 8500G. These are local loopback measurements through a PostgreSQL
protocol proxy, with TLS disabled; they are not production latency predictions.

## Correctness

- Complete database suite, all features: 438 passed, 205 ignored. The ignored MySQL
  handle test was then run separately against MySQL 8.4.13 and passed.
- PostgreSQL-specific regressions: 9 passed on each PostgreSQL version. These cover
  the original retained raw pool reproduction, SQLx-only recovery, exact checkout
  ping counts, recently terminated backends, queued waiters, stream cancellation,
  canceled and timed-out pings, idle thresholds, no SQL replay, preserved SQLSTATE,
  pinned test savepoints, and late errors from an obsolete generation.
- Internal pool tests: 3 passed, including generation retirement and close races.
- SQLx handle doctest: 1 passed; database configuration doctests: 15 passed.
- External consumer checks passed with the adapter off/on and SQLx macros off/on
  (four combinations), using SQLite as the selected driver.
- `cargo check --offline --no-default-features --all-targets`, formatting, whitespace,
  and workspace Clippy with all targets/features and `-D warnings` passed. Minimal
  configurations retain existing unused-import warnings outside this change.

Recovery below measures the failing query plus the first successful subsequent
query. It does not include the administrative backend termination. These are
single observations, not recovery latency percentiles:

| PostgreSQL | Framework observes loss | SQLx handle observes loss |
| --- | ---: | ---: |
| 18.7 | 4.114 ms | 4.111 ms |
| 16.4 | 4.024 ms | 4.215 ms |

The retained raw pool stayed `PoolClosed` in both reproductions. The same retained
SQLx handle subsequently succeeded. A separate sequence-based test confirmed that
the terminating query advanced the sequence exactly once, without replay.

## Release benchmark

Each scenario runs two warmup batches and seven measured batches of 1,000 sequential
`SELECT 1` operations, with one connection. Median batch time divided by 1,000 gives
mean operation time for that batch; latency percentiles use all 7,000 measured
operations. Throughput comes from the median batch. The raw baseline uses the same
configured writer SQLx pool without Laravel parking.

| PostgreSQL | Executor | Median batch µs/op | p50 µs | p95 µs | p99 µs | ops/s | Standalone Syncs / 1,000 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 18.7 | Raw pool | 179.793 | 171.597 | 242.894 | 283.160 | 5,562 | 1,000 |
| 18.7 | Handle, default | 104.015 | 100.813 | 144.325 | 161.589 | 9,614 | 0 |
| 18.7 | Handle, Always | 177.321 | 168.462 | 231.311 | 263.763 | 5,639 | 1,000 |
| 16.4 | Raw pool | 177.045 | 167.219 | 233.636 | 267.781 | 5,648 | 1,000 |
| 16.4 | Handle, default | 113.533 | 111.412 | 146.079 | 168.351 | 8,808 | 0 |
| 16.4 | Handle, Always | 172.030 | 164.284 | 225.551 | 256.670 | 5,813 | 1,000 |

Counts were identical in all seven measured batches. SQLx's PostgreSQL ping sends
Sync rather than SQL, so the proxy counts standalone frontend Sync messages.
The raw pool's count comes from SQLx's check-in verification; the Always handle's
count comes from checkout verification. A completed handle operation parks its
connection, avoiding SQLx check-in. Thus this compares the actual executor paths,
including their different release behavior, rather than isolating trait dispatch
or suggesting that an extra ping has no cost. The proxy contributes overhead.

## Reproduction

Use an isolated disposable database; the regression tests terminate their own
backend sessions and create a test database for the pinned-connection scenario.
Select a driver alongside `database-sqlx`.

```sh
export ISSUE585_DATABASE_URL=postgres://postgres@127.0.0.1:5432/laravel
cargo test --features database-postgres,database-sqlx --test postgres_sqlx_handle \
  -- --ignored --skip benchmark_healthy_sqlx_handle --nocapture
cargo test --release --features database-postgres,database-sqlx \
  --test postgres_sqlx_handle benchmark_healthy_sqlx_handle -- --ignored --nocapture

export ISSUE585_MYSQL_URL=mysql://root@127.0.0.1:3306/laravel
cargo test --all-features --test database database_sqlx::mysql_ -- --ignored
cargo test --all-features --test database
cargo test -p laravel-rust-database --all-features --lib db::pools::tests
cargo test -p laravel-rust-database --all-features --doc db::sqlx_handle
cargo test -p laravel-rust-core --all-features --doc config::database
cargo clippy --workspace --all-targets --all-features -- -D warnings
```

The full database suite needs the `sqlite3` CLI on PATH, and tests that open TCP
sockets need an environment that permits them.
