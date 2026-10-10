# Database

Laravel Omega provides named, lazy [SQLx](https://github.com/launchbadge/sqlx) connections for raw SQL. This first layer includes parameter bindings, selects, inserts, updates, deletes, statements and native SQLx transactions. It does not include a relational query builder, models, migrations, read/write splitting or automatic transaction retries.

## Drivers

SQLite is enabled by default. Enable PostgreSQL or MySQL/MariaDB in your application's dependency:

```toml
laravel-omega = { path = "../omega-framework", features = ["database-postgres", "database-mysql"] }
```

The database features require Rust 1.94 or later. Applications disabling default features can enable any of `database-sqlite`, `database-postgres`, or `database-mysql`. SQLx is re-exported as `laravel::db::sqlx`.

## Configuration

`config.database.default` is a connection **name**, not a driver. Define any number of names, including multiple connections using the same driver:

```rust
use laravel::config::{Config, Env};
use laravel::config::database::ConnectionConfig;

pub fn configure(config: &mut Config, env: &Env) {
    config.database.default = "primary".into();
    config.database.connections.insert(
        "primary".into(),
        ConnectionConfig::new(env.get::<String>("PRIMARY_DATABASE_URL")
            .unwrap_or_else(|| "sqlite://storage/app/database.sqlite?mode=rwc".into())),
    );
    config.database.connections.insert(
        "reporting".into(),
        ConnectionConfig::new("sqlite://storage/app/reporting.sqlite?mode=rwc"),
    );
}
```

Register this function with `with_config` as usual. Without application overrides, `DB_CONNECTION` names the default (initially `sqlite`) and `DATABASE_URL` defines that connection. No URL means no implicitly configured database. Unlike Laravel Classic, this initial implementation uses URLs rather than separate `DB_HOST`, `DB_PORT`, `DB_DATABASE`, `DB_USERNAME` and `DB_PASSWORD` settings.

SQLite paths are resolved against `config.app.base_path`, not the current working directory. `mode=rwc` creates a missing file on first use; its parent directory must already exist. For an isolated in-memory database, use `sqlite::memory:` and set `max_connections = 1`. In-memory data lasts only while its physical connection exists; consider setting `idle_timeout` and `max_lifetime` to `None` for long-lived tests.

Pool settings include `max_connections`, `acquire_timeout`, `idle_timeout` and `max_lifetime`. Debug output redacts connection URLs.

## Raw queries

Select the backend explicitly so SQLx's native value and row types remain available:

```rust
use laravel::db::{self, sqlx::{Row, Sqlite}};

async fn active_users() -> laravel::Result<Vec<String>> {
    let connection = db::connection::<Sqlite>()?;
    let rows = connection.query("SELECT name FROM users WHERE active = ?")
        .bind(true)
        .select()
        .await?;

    rows.into_iter().map(|row| Ok(row.try_get("name")?)).collect()
}
```

Use `db::named::<Sqlite>("reporting")` for a specific connection, or `Postgres` / `MySql` for other drivers. These helpers work inside requests, console commands and `Application::scope`. Outside application context, use `app.resolve::<DatabaseManager>().await` and call `connection` or `named` on the manager.

Values are parameter bindings, not SQL interpolation. SQLite and MySQL use `?`; PostgreSQL uses `$1`, `$2`, etc. SQL is not translated between dialects, and identifiers cannot be bound as values.

SQLx 0.9 accepts SQL literals directly. Dynamically constructed SQL must be explicitly wrapped in `sqlx::AssertSqlSafe(...)` after auditing it for injection vulnerabilities; Omega preserves that boundary rather than automatically bypassing it.

```rust
let inserted = connection.query("INSERT INTO users (name) VALUES (?)")
    .bind("Taylor").insert().await?;
let id = inserted.last_insert_rowid(); // SQLite-specific metadata.

let affected = connection.query("UPDATE users SET name = ? WHERE id = ?")
    .bind("Taylor Otwell").bind(id).update().await?;

let row = connection.query("SELECT * FROM users WHERE id = ?")
    .bind(id).select_one().await?; // Option<SqliteRow>.

let deleted = connection.query("DELETE FROM users WHERE id = ?")
    .bind(id).delete().await?;

connection.query("CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT)")
    .statement().await?;
```

`select` returns native rows; `select_one` returns an optional row. `update` and `delete` return affected row counts. `insert` and `statement` return the native SQLx query result. For PostgreSQL generated IDs, use `INSERT ... RETURNING id` with `select_one`.

SQLx errors pass through the framework's normal error conversion and remain matchable with `error.is::<sqlx::Error>()`.

## Laziness and dynamic connections

Application creation, boot, connection registration and connection lookup do not open databases. Pools are constructed only when needed, with a minimum of zero physical connections. Even getting the native pool does not open a physical connection. Acquisition, queries and transactions do; configuration and connectivity failures are reported then. An unused database cannot prevent `route:list` or another non-database command from running, unless application boot code explicitly performs database work.

The manager is a shared service, so registration works with the container's immutable boot callbacks:

```rust
use laravel::{Application, db::DatabaseManager};
use laravel::config::database::ConnectionConfig;

Application::configure().booted(|app| {
    app.resolve::<DatabaseManager>().add_connection(
        "reporting",
        ConnectionConfig::new("sqlite://storage/app/reporting.sqlite?mode=rwc"),
    );
});
```

Providers can do the same in `boot`; their `register` hooks can supply defaults through configuration or replace the manager service. Requests and commands can use `db::manager().add_connection(...)`, or inject `DatabaseManager`.

Replacing a name affects future lookups. Existing handles and transactions keep their original pool. `manager.purge(name)` retains the definition but makes future lookups use a fresh lazy pool; existing handles are not forcibly closed. `connection.close().await` closes an already initialized pool for every clone of that handle and waits for checked-out connections. Closing an unused handle does nothing. Register again or purge before obtaining a new handle to reconnect.

`manager.set_default_connection(name)` changes the application-wide default. For request-specific tenancy, select an explicit name instead; do not change the global default per request. There is no automatic tenant-pool eviction in this first pass.

## Transactions and native SQLx access

Transactions pin one physical connection. Use that transaction for every participating query:

```rust
use laravel::db::sqlx;

let mut transaction = connection.begin().await?;
sqlx::query("UPDATE accounts SET balance = balance - ? WHERE id = ?")
    .bind(25_i64).bind(1_i64).execute(&mut *transaction).await?;
sqlx::query("UPDATE accounts SET balance = balance + ? WHERE id = ?")
    .bind(25_i64).bind(2_i64).execute(&mut *transaction).await?;
transaction.commit().await?;
```

Explicit `rollback().await` rolls back immediately; dropping an unfinished SQLx transaction queues rollback. Queries through `connection.query(...)` run against the pool, **not** an active transaction. There are no ambient or cross-connection transactions.

`connection.pool().await?` exposes `&Pool<DB>` for SQLx's `query_as`, streaming, `raw_sql` and backend-specific operations. `connection.acquire().await?` checks out a physical connection. Compile-time query macros are not required; applications choosing them must enable SQLx's macros feature and manage their schema/offline metadata themselves. Migration execution and coordinated framework shutdown of pools are not yet integrated; SQLx owns pool cleanup, and explicit `close` is available.
