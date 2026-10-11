# Database

Laravel Omega provides named, lazy [SQLx](https://github.com/launchbadge/sqlx) connections for raw SQL, read/write routing and writer-pinned transactions. It does not include a relational query builder, models, migrations or automatic transaction retries.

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

This can live in the application's `src/config/database.rs`; declare it in `src/config/mod.rs` and call it from the configuration hook already registered with `with_config`. Rust modules are explicit: files are not discovered automatically. Without application overrides, `DB_CONNECTION` names the default (initially `sqlite`) and `DATABASE_URL` defines that connection. No URL means no implicitly configured database. Unlike Laravel Classic, this implementation uses URLs rather than separate `DB_HOST`, `DB_PORT`, `DB_DATABASE`, `DB_USERNAME` and `DB_PASSWORD` settings.

SQLite paths are resolved against `config.app.base_path`, not the current working directory. `mode=rwc` creates a missing file on first use; its parent directory must already exist. For an isolated in-memory database, use `sqlite::memory:` and set `max_connections = 1`. In-memory data lasts only while its physical connection exists; consider setting `idle_timeout` and `max_lifetime` to `None` for long-lived tests.

Pool settings include `max_connections`, `acquire_timeout`, `idle_timeout` and `max_lifetime`. Debug output redacts connection URLs.

## Read and write connections

One connection name can have a writer and one or more reader hosts:

```rust
use laravel::config::database::{ConnectionConfig, Endpoint};

let mut primary = ConnectionConfig::new("postgres://app:password@primary/app");
primary.write = Some(Endpoint::hosts(["primary", "standby"]));
primary.read = Some(Endpoint::hosts(["replica-1", "replica-2"]));
primary.sticky = true;
config.database.connections.insert("primary".into(), primary);
```

Host overrides inherit the main URL's port, database, credentials and driver options. `Endpoint::new(url)` replaces the complete URL instead, for a different port, database or credentials. An endpoint may contain both a replacement `url` and `hosts`; those hosts override the replacement URL's host. SQLite supports separate URL endpoints but not host overrides. Pool settings are shared configuration, applied independently to each endpoint pool. `write: None` uses the main URL; `read: None` uses the writer for everything. `sticky` defaults to `false`.

Routing follows the **operation**, never SQL parsing:

| Operation | Destination | Modification state |
| --- | --- | --- |
| `select`, `select_one` | Reader, subject to overrides below | Unchanged |
| `statement`, `insert` | Writer | Marked before execution, even for zero rows or execution failure |
| `update`, `delete` | Writer | Marked after success only if rows affected > 0; zero rows never clear an existing mark |
| `unprepared` | Writer | Marked after success, including zero rows; no bindings accepted |
| Queries through a transaction | Its pinned writer | Same operation-specific rules |

Reads use the writer while this scope has an active transaction for the logical connection, when explicitly forced, or when `sticky` is enabled and records have been marked modified. Rollback does **not** clear modification state. Each HTTP request, console invocation and `Application::scope` starts fresh state. Connection clones and repeated lookups share state within that scope; different names and replaced/purged definitions do not. Inherited tasks share their parent's scope. Routing is chosen at execution, not when a handle or query is created.

Outside application context, reads conservatively use the writer. Enter `app.scope(...)` for replica routing. Shared pools never retain another request's sticky or forced-write flags.

Force a single read onto the writer, including a locking read or a write that returns rows:

```rust
let row = connection.query("SELECT * FROM users WHERE id = $1 FOR UPDATE")
    .bind(42_i64).use_write_connection().select_one().await?;

let row = connection.query("INSERT INTO users (name) VALUES ($1) RETURNING id")
    .bind("Taylor").use_write_connection().select_one().await?;
connection.set_record_modification_state(true);
```

Use locking reads through a transaction for a lock that survives the query. A `select` terminal never marks modified, even for `RETURNING`; explicitly set state when a native or row-returning write should enable sticky reads.

For a scope-wide override on that logical connection:

```rust
connection.use_write_connection_when_reading(true);
let users = connection.query("SELECT * FROM users").select().await?;
connection.use_write_connection_when_reading(false);
```

Passing `false` removes only the explicit override, not sticky state or an active transaction. `has_modified_records()` inspects the current state; `set_record_modification_state(false)` explicitly clears it. Setters require application context.

Multiple hosts are randomized lazily. The writer remembers its working host until reconnect; the reader remembers its host per scope. Acquisition can try another host on failure, but SQL is **never replayed** after execution begins. A configured but unavailable reader returns an error; it does not silently fall back to the writer. Getting a native pool does no physical acquisition and therefore performs no host failover.

`max_connections` is per host pool, per application process; capacity can reach that limit on each configured host. `acquire_timeout` bounds each host acquisition, not query execution or the complete failover loop. Concurrent `join!` reads can run on separate pooled connections. A read concurrent with a write has no read-after-write guarantee: await the write first for sticky routing.

These rules follow Laravel Classic's [read PDO selection](https://github.com/laravel/framework/blob/13.x/src/Illuminate/Database/Connection.php#L1309-L1337), [modification tracking](https://github.com/laravel/framework/blob/13.x/src/Illuminate/Database/Connection.php#L545-L655) and [host resolution](https://github.com/laravel/framework/blob/13.x/src/Illuminate/Database/Connectors/ConnectionFactory.php#L196-L260). Deliberate Rust and pooling differences are listed in [Coming From PHP Laravel](coming-from-laravel.md#differs-database).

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

`select` returns native rows; `select_one` returns an optional row. `update` and `delete` return affected row counts. `insert`, `statement` and `unprepared` return the native SQLx query result. For PostgreSQL generated IDs, use `INSERT ... RETURNING id` with `use_write_connection().select_one()`.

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

For an ad-hoc definition without registering a name, use `manager.connect::<Sqlite>(ConnectionConfig::new(...))`. Retain that handle to reuse its pools.

| Lifecycle operation | Contract |
| --- | --- |
| `add_connection(name, config)` | Replace the definition for future lookups. Old handles keep their identity, config and pools. |
| `manager.disconnect(name)` / `connection.disconnect()` | Retire both pools immediately. All clones of that logical handle acquire fresh pools lazily next time. Existing checked-out transactions may finish; native pool clones are closed. |
| `manager.reconnect(name)` | Refresh both pools lazily on the existing identity; errors for an undefined name. |
| `manager.purge(name)` | Retain the definition but give future lookups a new identity and fresh pools. Old handles and transactions stay valid. |
| `manager.remove_connection(name)` | Remove the definition from future lookups. Old handles and transactions stay valid. |
| `connection.close().await` | Retire both pools without initializing them and wait for checked-out connections. All clones remain closed until disconnect/reconnect refreshes them. |

Disconnect/reconnect preserve scope-local modification and forced-read state; replacement/purge start a new identity with fresh state. These lifecycle methods affect shared application pools, so do not use them as per-request cleanup. Do not await `close` while holding a transaction or lease from the same connection: it waits for you to release it.

`manager.set_default_connection(name)` changes the application-wide default. For request-specific tenancy, select an explicit name instead; do not change the global default per request. There is no automatic tenant-pool eviction in this first pass.

## Transactions

Transactions pin one physical **writer** connection. A closure commits on success and rolls back on an error:

```rust
connection.transaction(|tx| Box::pin(async move {
    tx.query("UPDATE accounts SET balance = balance - ? WHERE id = ?")
        .bind(25_i64).bind(1_i64).update().await?;
    tx.query("UPDATE accounts SET balance = balance + ? WHERE id = ?")
        .bind(25_i64).bind(2_i64).update().await?;
    Ok(())
})).await?;
```

The boxed future allows the closure to borrow the transaction across awaits and works in `Send` HTTP handlers. The closure can return a value. There are no automatic transaction retries.

Manual transactions and nested savepoints use the same query API:

```rust
let mut transaction = connection.begin().await?;
transaction.query("INSERT INTO notes (body) VALUES (?)")
    .bind("Keep this note").insert().await?;

let mut savepoint = transaction.begin().await?;
savepoint.query("INSERT INTO notes (body) VALUES (?)")
    .bind("Discard this note").insert().await?;
savepoint.rollback().await?;

transaction.commit().await?;
```

Explicit `rollback().await` awaits rollback; dropping an unfinished transaction or canceling a closure queues rollback through SQLx. Inner commit releases a savepoint; only outer commit makes data durable. Rolling back a transaction or savepoint does not clear the scope's sticky modification state.

**Participating queries must use `transaction.query(...)`.** Queries through `connection.query(...)` run on a separate pooled connection, not the active transaction; reads still route to the writer while a transaction is active in their scope. With a pool limit of one, those separate queries wait for the transaction's lease and can time out. There are no ambient or cross-connection transactions, and unrelated concurrent tasks cannot accidentally join a transaction.

## Native SQLx access

`connection.pool().await?` returns a cheap clone of the writer `Pool<DB>`; `read_pool().await?` returns the pool selected by the current scope's read policy. Both remain physically lazy. Native queries use `&pool`, and `connection.acquire().await?` checks out a writer connection. Transactions expose their native physical connection through `&mut *transaction`.

Native access supports SQLx's `query_as`, streaming, `raw_sql` and backend-specific operations, but bypasses Omega's modification tracking and acquisition failover. Call `set_record_modification_state(true)` after a native write when sticky routing is needed.

Compile-time query macros are not required; applications choosing them must enable SQLx's macros feature and manage their schema/offline metadata themselves. Migration execution and coordinated framework shutdown of pools are not yet integrated; SQLx owns pool cleanup, and explicit `close` is available.
