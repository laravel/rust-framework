# Database

- [Introduction](#introduction)
    - [Drivers](#drivers)
- [Configuration](#configuration)
    - [Typed options and session policy](#typed-options-and-session-policy)
- [Read and write connections](#read-and-write-connections)
- [Running queries](#raw-queries)
    - [Running a select query](#running-a-select-query)
    - [Running insert, update, and delete statements](#running-insert-update-and-delete-statements)
    - [Binding values](#captured-bindings)
    - [Choosing a connection](#driver-neutral-connections)
    - [Mapping rows to structs](#mapping-rows-to-structs)
    - [Inserts and returning writes](#typed-and-bulk-returning-writes)
    - [JSON, collections, and identifiers](#json-collections-and-identifiers)
    - [Enums and IP addresses](#enums-and-ip-addresses)
    - [Dates, timestamps, and decimals](#dates-timestamps-and-decimals)
    - [Typed access](#typed-access)
    - [Explicit bindings](#explicit-bindings)
    - [Scalars, streaming, and multiple results](#scalars-streaming-and-multiple-results)
    - [Metadata, errors, and escaping](#metadata-errors-and-escaping)
- [Query diagnostics](#query-diagnostics)
- [Lost-connection recovery](#lost-connection-recovery)
- [Transactions](#transactions)
    - [Retrying concurrency failures](#retrying-concurrency-failures)
    - [After-commit work](#after-commit-work-from-business-logic)
    - [After-rollback work](#after-rollback-work)
- [Laziness and dynamic connections](#laziness-and-dynamic-connections)
    - [Scoped default connections](#scoped-default-connections)
- [Native SQLx access](#native-sqlx-access)
- [Events](#events)

<a name="introduction"></a>
## Introduction

Almost every web application talks to a database. Laravel Omega gives you named connections built on [SQLx](https://github.com/launchbadge/sqlx). You write plain SQL with the `db::query!` macro, which binds your variables as query parameters. You can also split reads and writes across replicas, wrap work in transactions, retry deadlocks, and defer work until a transaction commits.

There's no query builder, ORM, or migration runner yet. For now, you write SQL yourself and map rows into plain Rust structs.

<a name="drivers"></a>
### Drivers

Each database driver is a Cargo feature on `laravel-omega`. A connection URL's scheme picks the driver:

| Feature | Driver | URL schemes |
| --- | --- | --- |
| `database-postgres` | PostgreSQL | `postgres://`, `postgresql://` |
| `database-sqlite` | SQLite | `sqlite:` |
| `database-mysql` | MySQL and MariaDB | `mysql://`, `mariadb://` |

No driver is on by default, so your application compiles only the drivers it enables. The skeleton enables `database-postgres`. To add a driver, list its feature in `Cargo.toml`:

```toml
[dependencies]
laravel-omega = { path = "../omega-framework", features = ["database-postgres", "database-sqlite"] }
```

Without a driver feature, the `laravel::db` module doesn't exist. The `database` session driver then stops the application at startup, and the `database` cache store returns an error on first use. Both errors name the driver features.

Laravel Omega re-exports SQLx as `laravel::db::sqlx`.

<a name="configuration"></a>
## Configuration

Your application's database settings live in `src/config/database.rs`. The skeleton defines one connection, named `postgres`. The `DB_CONNECTION` environment variable chooses the default connection, and the skeleton's `.env.example` sets it to `postgres`. `DATABASE_URL` replaces the default connection's URL and keeps its other settings. If the config file doesn't define that connection, `DATABASE_URL` defines it:

```ini
DB_CONNECTION=postgres
DATABASE_URL=postgres://postgres@127.0.0.1/laravel
```

To use SQLite instead, replace `database-postgres` with `database-sqlite` in `Cargo.toml`, then set both variables:

```ini
DB_CONNECTION=sqlite
DATABASE_URL=sqlite://storage/app/database.sqlite?mode=rwc
```

`config.database.default` holds a connection name, not a driver. You can define as many connections as you like, including several that use the same driver. Laravel Omega describes each connection with a single URL:

```rust
use laravel::config::Env;
use laravel::config::database::{ConnectionConfig, Database};

pub fn config(env: &Env) -> Database {
    let mut database = Database::from_env(env);

    database.add_connection("reporting", ConnectionConfig::new("sqlite://storage/app/reporting.sqlite?mode=rwc"));

    database
}
```

`add_connection` replaces any existing connection with the same name. When you need more control, `database.connections` is an ordinary map.

Laravel Omega resolves SQLite paths against the application's base path, not the current working directory. The `mode=rwc` option creates a missing database file on first use, but its parent directory must already exist. For an isolated in-memory database, use `sqlite::memory:` with `max_connections = 1`. In-memory data lives only as long as its physical connection, so for long-running tests, also set `idle_timeout` and `max_lifetime` to `None`.

Each connection has a few pool settings:

| Setting | Default |
| --- | --- |
| `max_connections` | 5 |
| `acquire_timeout` | 30 seconds |
| `idle_timeout` | 10 minutes |
| `max_lifetime` | 30 minutes |

Debug output redacts each connection's source, which may contain credentials, along with its initialization SQL.

<a name="typed-options-and-session-policy"></a>
### Typed options and session policy

For credentials, TLS, sockets, timeouts, or other driver-specific settings, use SQLx's typed builders instead of a URL:

```rust
use laravel::config::database::ConnectionConfig;
use laravel::db::sqlx::{postgres::PgConnectOptions, mysql::MySqlConnectOptions};

let postgres = ConnectionConfig::postgres(
    PgConnectOptions::new().host("primary").username("app").database("app")
).initialize("SET TIME ZONE 'UTC'")
 .initialize("SET search_path TO public");

let mysql = ConnectionConfig::mysql(
    MySqlConnectOptions::new().host("primary").username("app").database("app")
        .charset("utf8mb4")
).initialize("SET time_zone = '+00:00'");

let sqlite = ConnectionConfig::new("sqlite://storage/app/database.sqlite?mode=rwc")
    .initialize("PRAGMA foreign_keys = ON");
```

`ConnectionConfig::sqlite(SqliteConnectOptions)` works the same way for journal mode, busy timeout, and other SQLite settings. A connection's `source` holds either a URL or typed options: `Source::Url`, `Source::Sqlite`, `Source::Postgres`, or `Source::MySql`. You can also swap only the source of an existing definition.

`initialize` runs trusted SQL, in order, on every newly opened physical connection, including replacements after a reconnect. It doesn't run on ordinary checkouts. If it fails, the pool never hands out that connection. As with queries, wrap dynamically built initialization SQL in `AssertSqlSafe`.

> [!NOTE]
> Laravel Omega keeps SQLx's defaults for SQL modes, isolation level, timezone, and SQLite pragmas. For example, SQLite foreign keys stay off unless you enable them as shown above.

<a name="read-and-write-connections"></a>
## Read and write connections

Sometimes you want to send `SELECT` statements to read replicas while writes go to your primary database. A single connection name can have a writer and any number of reader hosts:

```rust
use laravel::config::database::{ConnectionConfig, Endpoint};

let mut primary = ConnectionConfig::new("postgres://app:password@primary/app");
primary.write = Some(Endpoint::hosts(["primary", "standby"]));
primary.read = Some(Endpoint::hosts(["replica-1", "replica-2"]));
primary.sticky = true;
config.database.add_connection("primary", primary);
```

Host overrides keep the source's port, database, credentials, and options. To change any of those, use `Endpoint::new(url)` instead. SQLite supports separate URL endpoints but not host overrides. With `read: None`, everything uses the writer. Pool settings and initialization SQL apply to each endpoint's pool independently.

Routing follows the query method you call, because Laravel Omega never parses your SQL:

| Operation | Destination | Marks records modified |
| --- | --- | --- |
| `select`, `select_one`, `scalar`, `cursor`, result-set reads | Reader | Never |
| `statement`, `insert` | Writer | Before execution, even if it fails or affects no rows |
| `update`, `delete` | Writer | After success, when rows were affected |
| `unprepared` | Writer | After success |
| Queries through a transaction | Its writer | Same as above |

Reads use the writer instead while a transaction is active on that connection in the current scope, when you force it, or when the connection is `sticky` and the current scope has modified records. Each HTTP request, console command, and `Application::scope` starts with fresh state. Rolling back a transaction doesn't clear the modified state. Outside an application context, reads always use the writer.

With multiple hosts, Laravel Omega picks one at random and tries another host if one fails to connect. A configured reader that's unavailable returns an error rather than quietly falling back to the writer. `max_connections` and `acquire_timeout` apply to each host's pool separately.

> [!WARNING]
> A read running concurrently with a write has no read-after-write guarantee. Await the write first so sticky routing can take effect.

To force a single read onto the writer, such as a locking read or a write that returns rows, call `use_write_connection`:

```rust
let row = connection.query("SELECT * FROM users WHERE id = $1 FOR UPDATE")
    .bind(42_i64).use_write_connection().select_one().await?;

let row = connection.query("INSERT INTO users (name) VALUES ($1) RETURNING id")
    .bind("Taylor").use_write_connection().select_one().await?;
connection.set_record_modification_state(true);
```

A `select` never marks records modified, even with `RETURNING`, so the example sets the state itself. The [returning-write methods](#typed-and-bulk-returning-writes) handle this for you. For a lock that outlives the query, run the locking read through a transaction.

To send every read in the current scope to the writer:

```rust
connection.use_write_connection_when_reading(true);
let users = connection.query("SELECT * FROM users").select().await?;
connection.use_write_connection_when_reading(false);
```

Passing `false` removes only your override. `has_modified_records()` inspects the current state, and `set_record_modification_state(false)` clears it. These setters require an application context.

Sticky bookkeeping doesn't prove that a failed write had no effect. If you catch a write error and then read to check what happened, force the writer explicitly.

<a name="raw-queries"></a>
## Running queries

Once you've configured your database connection, you can run queries with the `db::query!` macro. Write your SQL as you normally would, and wrap any Rust variable you'd like to use in braces. The macro binds each one as a query parameter, so your variables can't inject SQL:

```rust
use laravel::db;

let email = "taylor@example.com";

let user = db::query!("SELECT id, name FROM users WHERE email = {email}")
    .select_one()
    .await?;
```

That's the same as writing `?` placeholders and passing the bindings separately, but you can't get the order wrong.

<a name="running-a-select-query"></a>
### Running a select query

`select` returns every matching row, and `select_one` returns the first, if there is one. Read a row's columns with `try_get`, by name or by zero-based index:

```rust
let active = true;

let users = db::query!("SELECT id, name FROM users WHERE active = {active}")
    .select()
    .await?;

for user in users {
    let name: String = user.try_get("name")?;
}
```

Usually, you'll want rows as structs instead. Derive `db::FromRow` and call `select_as` or `select_one_as`, described in [Mapping rows to structs](#mapping-rows-to-structs). To get a single value, such as a count, use [`scalar`](#scalars-streaming-and-multiple-results).

<a name="running-insert-update-and-delete-statements"></a>
### Running insert, update, and delete statements

The `insert`, `update`, and `delete` methods run a write. `update` and `delete` return the number of rows affected:

```rust
let (name, email) = ("Taylor", "taylor@example.com");

db::query!("INSERT INTO users (name, email) VALUES ({name}, {email})")
    .insert()
    .await?;

let updated = db::query!("UPDATE users SET votes = 100 WHERE name = {name}")
    .update()
    .await?;

let deleted = db::query!("DELETE FROM users WHERE votes < 10").delete().await?;
```

To get the new row's ID, or any other column, back from an insert, see [Inserts and returning writes](#typed-and-bulk-returning-writes). Writes always run on the writer connection.

Some statements don't return anything, such as creating a table. For those, use `statement`:

```rust
db::query!("DROP TABLE users").statement().await?;
```

<a name="captured-bindings"></a>
### Binding values

You can capture variables and field paths, such as `{email}`, `{user.id}`, `{user.profile.email}`, and `{pair.0}`. The macro borrows captures, so you can still use your variables afterward.

To match against a list, spread a vector, array, or slice with `{...name}`. It expands to one parameter per item, so it fits an `IN` clause:

```rust
let roles = vec!["admin", "editor"];

let users = db::query!("SELECT * FROM users WHERE role IN ({...roles})")
    .select()
    .await?;
```

An empty list returns an error without running the query, including for `NOT IN`.

The macro accepts only plain variables and field paths. Method calls, indexing, arithmetic, and SQL fragments won't compile, so compute a value into a variable first. A few more rules:

- Place captures outside SQL quotes and comments, and escape literal braces as `{{` and `}}`.
- Don't mix captures with manual `?` or `$1` parameters.
- For dialect-specific syntax the macro can't safely scan, such as PostgreSQL's `?` and `#` operators, use [explicit bindings](#explicit-bindings) instead.

<a name="bulk-row-expansion"></a>
#### Bulk row expansion

`{...users(name, email)}` expands a collection into comma-separated, parenthesized rows, binding each field as its own parameter:

```rust
struct NewUser {
    name: String,
    email: String,
}

let users: Vec<NewUser> = validated_users;
let inserted = db::query!(
    "INSERT INTO users (name, email) VALUES {...users(name, email)}"
).insert().await?;
let count = inserted.rows_affected();
```

This builds a single `INSERT`. Keep the column list explicit and put the expansion directly after `VALUES`, without extra parentheses. Nested fields such as `{...users(profile.email, status)}`, tuple fields such as `{...pairs(0, 1)}`, and collections on a field such as `{...batch.users(name, email)}` all work. An empty collection fails before acquiring a connection.

The macro doesn't chunk anything for you, so split large collections yourself to stay within your database's parameter limits. When the chunks must commit together, wrap them in a transaction.

<a name="driver-neutral-connections"></a>
### Choosing a connection

Without a connection, `db::query!` runs on your default connection. To use another, pass it first. `db::connection()` returns the default connection, and `db::named` returns one by name. A transaction works here too:

```rust
use laravel::db;

let reporting = db::named("reporting")?;
let email = "taylor@example.com";

let user = db::query!(reporting, "SELECT id, email FROM users WHERE email = {email}")
    .select_one()
    .await?;

let mut transaction = db::connection()?.begin().await?;
db::query!(transaction, "UPDATE users SET active = true WHERE email = {email}").update().await?;
transaction.commit().await?;
```

Looking up a connection never opens one. Resolve connections when you run a query rather than at startup, so that [scoped defaults](#scoped-default-connections) apply. The connection-free form uses `?` on lookup errors, so it needs a function that returns a `Result`. Handlers and services can also inject `Inject<laravel::db::DatabaseManager>` and call `database.connection()`, `database.named("reporting")`, or `database.connect(config)`. Code that holds the application, such as a `booted` hook, uses `app.resolve::<DatabaseManager>().await`.

Connections are driver-neutral. They return Laravel Omega's `AnyConnection`, `AnyQuery`, `AnyRow`, and `AnyQueryResult` types, which dispatch to the concrete driver. Laravel Omega doesn't translate SQL between databases, so use `connection.driver()` when you need dialect-specific SQL.

Driver-neutral queries bind and decode these types:

- `bool`, signed and unsigned integers, `f32` and `f64`, strings, and byte slices, plus `Option<T>` of any of them.
- JSON, collections, UUIDs and ULIDs, enums, IP addresses, dates, and decimals, described in the sections below.

SQL NULL always decodes into `Option<T>`. Integer decoding checks the range rather than truncating. MySQL supports the full `u64` range, while PostgreSQL and SQLite reject unsigned values above `i64::MAX` before acquiring a connection. This interface doesn't support native PostgreSQL arrays. Rows decode only the columns you ask for, and `len` and `column_names` inspect a row's metadata.

<a name="mapping-rows-to-structs"></a>
### Mapping rows to structs

To map rows directly into structs, derive `db::FromRow` and call `select_as` or `select_one_as`:

```rust
use laravel::db;

#[derive(Debug, db::FromRow)]
struct User {
    id: i64,
    #[db(rename = "email_address")]
    email: String,
    nickname: Option<String>,
}

let id = 42;
let user: Option<User> = db::query!(
    "SELECT id, email_address, nickname FROM users WHERE id = {id}"
).select_one_as().await?;

let users = db::query!("SELECT id, email_address, nickname FROM users")
    .select_as::<User>().await?;
```

Fields map by column name, so SQL aliases work too. Mapping ignores extra columns, while missing columns and incompatible values return errors. `Option<T>` accepts SQL NULL, not a missing column. The row struct doesn't need Serde derives.

Use `#[db(json)]` to decode a JSON column straight into a field:

```rust
#[derive(db::FromRow)]
struct User {
    id: i64,
    #[db(json)]
    roles: Vec<String>,
}

let users = db::query!("SELECT id, roles FROM users").select_as::<User>().await?;
```

The field type must implement `serde::de::DeserializeOwned`, and `rename` combines with it: `#[db(rename = "permissions", json)]`. A `#[db(json)]` column must not be SQL NULL. An `Option<T>` field there accepts only the JSON value `null`. For a nullable column, use `#[db(json(nullable))]`:

```rust
#[derive(serde::Deserialize)]
struct Preferences { theme: String }

#[derive(db::FromRow)]
struct User {
    id: i64,
    #[db(json(nullable))]
    preferences: Option<Preferences>,
}
```

SQL NULL becomes `None`, and any other value decodes as JSON wrapped in `Some`. Write the `Option<T>` out explicitly rather than through a type alias.

`cursor_as::<User>()` streams mapped rows, stopping at the first error. For custom mapping, implement `db::FromRow::from_row(&db::AnyRow)` yourself. Native SQLx `query_as` uses SQLx's own, separate `FromRow` trait.

<a name="typed-and-bulk-returning-writes"></a>
### Inserts and returning writes

`statement` and `insert` return completion metadata. `rows_affected()` gives the native count, and `last_insert_id()?` returns an `Option<i64>`. PostgreSQL always returns `None` there, so use `RETURNING` instead. On SQLite, rely on it only for insert results.

When an insert returns values, use `insert_returning_id` or `insert_returning`:

```rust
let name = "Taylor";
let id: Option<i64> = db::query!("INSERT INTO users (name) VALUES ({name}) RETURNING id")
    .insert_returning_id().await?;
let user = db::query!("INSERT INTO users (name) VALUES ({name}) RETURNING id, name")
    .insert_returning().await?;
```

`insert_returning_id` returns the first integer ID and rejects NULL, non-integer, and multi-column results. `insert_returning` returns the first row, so you can decode UUIDs, timestamps, or any other columns. Write the `RETURNING` clause yourself on PostgreSQL and SQLite. On MySQL, `insert_returning_id` reads the auto-increment ID from an ordinary `INSERT` without `RETURNING`.

Driver-neutral queries can also map returned rows with `db::FromRow`, and every write has first-row and all-rows variants:

```rust
#[derive(db::FromRow)]
struct User { id: i64, name: String }

let name = "Taylor";
let user: Option<User> = db::query!(
    "INSERT INTO users (name) VALUES ({name}) RETURNING id, name"
).insert_returning_as().await?;

let id = 42;
let user = db::query!(
    "UPDATE users SET name = {name} WHERE id = {id} RETURNING id, name"
).update_returning_as::<User>().await?;

let removed = db::query!("DELETE FROM users WHERE id = {id} RETURNING id, name")
    .delete_returning_as::<User>().await?;

let users = [("Taylor",), ("Jess",)];
let inserted = db::query!("INSERT INTO users (name) VALUES {...users(0)} RETURNING id, name")
    .insert_returning_all_as::<User>().await?;
```

| Operation | First mapped row | All mapped rows |
| --- | --- | --- |
| Insert | `insert_returning_as::<T>()` | `insert_returning_all_as::<T>()` |
| Update | `update_returning_as::<T>()` | `update_returning_all_as::<T>()` |
| Delete | `delete_returning_as::<T>()` | `delete_returning_all_as::<T>()` |

The first-row methods return `Option<T>`, and the all-row methods return `Vec<T>`. Without `_as`, they return rows instead. First-row methods don't limit how many records your SQL changes, and the order of returned rows is up to the database.

These methods always use the writer and track modifications like `insert`, `update`, and `delete`, so you don't need to force the writer yourself. Support for `RETURNING` varies. PostgreSQL and SQLite support it on all three statements, MariaDB supports it on `INSERT` and `DELETE`, and standard MySQL doesn't support it. Laravel Omega never rewrites your SQL or emulates `RETURNING` with a follow-up query.

> [!WARNING]
> These methods decode rows after the write executes, so a decoding error doesn't undo the write. Use a transaction when a mapping failure must roll the write back.

<a name="json-collections-and-identifiers"></a>
### JSON, collections, and identifiers

On driver-neutral queries, `{roles}` binds a collection as a single JSON parameter, while `{...roles}` expands it into individual parameters. Byte vectors and slices stay binary. To store them as JSON instead, wrap them in `db::Json(bytes)`. Your own types opt into direct JSON binding with `#[derive(db::Json)]`:

```rust
use laravel::db;

#[derive(serde::Serialize, serde::Deserialize, db::Json)]
struct Preferences {
    theme: String,
    notifications: bool,
}

let preferences = Preferences { theme: "dark".into(), notifications: true };
let roles = vec!["admin", "editor"];
db::query!("INSERT INTO users (preferences, roles) VALUES ({preferences}, {roles})")
    .insert().await?;
let users = db::query!("SELECT * FROM users WHERE role IN ({...roles})")
    .select().await?;
let row = db::query!("SELECT preferences, roles FROM users LIMIT 1")
    .select_one().await?.unwrap();
let preferences: db::Json<Preferences> = row.try_get("preferences")?;
let roles: serde_json::Value = row.try_get("roles")?;
```

For any other serializable value, use `db::Json(value)` or `db::Value::json(&value)`. PostgreSQL and MySQL store JSON as native JSON, and SQLite stores it as text. Serialization errors return before the query acquires a connection.

Keep JSON `null` and SQL NULL apart. `serde_json::Value::Null` and `db::Json(None::<i64>)` are JSON `null`, while `None::<db::Json<i64>>` is SQL NULL.

UUIDs and ULIDs use their own crates, so add `uuid = "1"` or `ulid = "1"` to your dependencies, along with their `serde` or generation features, such as `v4`, if you need them. `uuid::Uuid` binds as a native UUID on PostgreSQL and as text elsewhere. `ulid::Ulid` always binds as text. Both work in captures and list expansions, and decode with `row.try_get::<uuid::Uuid>("id")`. Binary UUID columns need [typed access](#typed-access).

<a name="enums-and-ip-addresses"></a>
### Enums and IP addresses

To store a fieldless enum as text, derive `db::Enum`:

```rust
use laravel::db;

#[derive(serde::Serialize, serde::Deserialize, db::Enum)]
#[serde(rename_all = "snake_case")]
enum Status {
    PendingReview,
    #[serde(rename = "enabled", alias = "old-active")]
    Active,
}

let status = Status::Active;
let ip: std::net::IpAddr = "2001:db8::42".parse()?;
db::query!("INSERT INTO users (status, ip) VALUES ({status}, {ip})")
    .insert().await?;
let row = db::query!("SELECT status, ip FROM users LIMIT 1")
    .select_one().await?.unwrap();
let status: Status = row.try_get("status")?;
let ip: std::net::IpAddr = row.try_get("ip")?;
```

This stores `enabled`, not the JSON string `"enabled"`. Serde owns the mapping in both directions, including renames and aliases, and unknown strings fail to decode. The derive rejects variants with data at compile time. For structured enum representations, use `db::Json` instead.

`IpAddr`, `Ipv4Addr`, and `Ipv6Addr` bind and decode as text, so store them in `TEXT` or `VARCHAR` columns. Laravel Omega doesn't include native PostgreSQL `inet` and `cidr` codecs, but you can write `CAST({ip} AS inet)` and select `ip::text`.

Enums and IP addresses also work in validated request structs, `Option<T>` values, and `{...values}` expansions.

<a name="dates-timestamps-and-decimals"></a>
### Dates, timestamps, and decimals

Dates and times use the Jiff types in [`laravel::time`](time.md), and exact decimals use `laravel::numeric::Decimal`:

```rust
use laravel::{db, numeric::Decimal, time::{Timestamp, civil::Date}};

let birthday: Date = "1990-04-17".parse()?;
let created_at: Timestamp = "2026-10-11T15:30:00Z".parse()?;
let balance: Decimal = "12345678901234567890.123456789".parse()?;

db::query!("INSERT INTO users (birthday, created_at, balance) VALUES ({birthday}, {created_at}, {balance})")
    .insert().await?;

let user = db::query!("SELECT birthday, created_at, balance FROM users LIMIT 1")
    .select_one().await?.unwrap();
let birthday: Option<Date> = user.try_get("birthday")?;
let created_at: Timestamp = user.try_get("created_at")?;
let balance: Decimal = user.try_get("balance")?;
```

| Rust value | Meaning | PostgreSQL | MySQL | SQLite |
| --- | --- | --- | --- | --- |
| `time::civil::Date` | Calendar date | `DATE` | `DATE` | Date text |
| `time::civil::Time` | Time of day, not a duration | `TIME` | `TIME`, within the time-of-day range | Time text |
| `time::civil::DateTime` | Local date-time, no timezone | `TIMESTAMP` | `DATETIME` | Date-time text |
| `time::Timestamp` | An instant, normalized to UTC | `TIMESTAMPTZ` | `TIMESTAMP`, or UTC-valued `DATETIME` | RFC 3339 text |
| `numeric::Decimal` | Arbitrary-precision decimal, a `BigDecimal` | `NUMERIC` or `DECIMAL` | `DECIMAL` | TEXT-affinity column |

Invalid or out-of-range values return errors rather than wrapping. A few things to keep in mind:

- Timestamps preserve the instant, not the timezone it was displayed in.
- On MySQL, timestamps need a UTC session. SQLx sets `time_zone = '+00:00'` by default, so don't override it when using `Timestamp`.
- PostgreSQL and MySQL truncate below microseconds, so choose fractional column precision explicitly, such as `DATETIME(6)`. SQLite's text format keeps nanoseconds.
- Decimals never pass through a float. Parse them from strings. The database still rounds them to a column's declared scale.

> [!WARNING]
> SQLite has no exact decimal type. Store decimals in a `TEXT` column, because `NUMERIC` and `DECIMAL` columns can convert them to a lossy `REAL` without warning. Decimal decoding rejects `REAL` and `INTEGER` values. Text sorts lexically, so do arithmetic in Rust or use a database with native decimals. Native SQLx access on SQLite uses `sqlx::types::Text<Decimal>`.

`Decimal` works without database features too, so validated request structs can use it directly:

```rust
use laravel::{numeric::Decimal, validation::Validate};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize, Validate)]
struct NewPayment {
    #[validate(required, decimal(2), min_value = 0)]
    amount: Decimal,
    #[validate(required, min_value = 1)]
    quantity: u32,
    #[validate(decimal(2))]
    discount: Option<Decimal>,
}
```

`Valid<NewPayment>` accepts form strings and JSON numbers or strings without rounding through `f64`. You can then bind `{input.amount}` directly. Decimals serialize back to JSON as strings, so JavaScript clients don't lose precision. See [Validation](validation.md) for the cases where quoted decimal strings are required.

<a name="typed-access"></a>
### Typed access

When you need SQLx's native types, ask for a typed connection with `db::connection_for::<Postgres>()` or `db::named_for::<Postgres>("reporting")`. The manager has matching `connection_for`, `named_for`, and `connect_for` methods. You can also convert a neutral handle without creating new pools:

```rust
let connection = db::connection()?;
let postgres = connection.typed::<Postgres>()?; // Errors on a driver mismatch.
let pool = postgres.pool().await?; // Native SQLx escape hatch.
```

Both handles share the same pools and routing state.

<a name="explicit-bindings"></a>
### Explicit bindings

Typed connections bind values with `bind`, keeping SQLx's native value and row types available:

```rust
use laravel::db::{self, sqlx::{Row, Sqlite}};

async fn active_users() -> laravel::Result<Vec<String>> {
    let connection = db::connection_for::<Sqlite>()?;
    let rows = connection.query("SELECT name FROM users WHERE active = ?")
        .bind(true)
        .select()
        .await?;

    rows.into_iter().map(|row| Ok(row.try_get("name")?)).collect()
}
```

SQLite and MySQL use `?` placeholders, while PostgreSQL uses `$1`, `$2`, and so on. You can't bind identifiers as values. SQLx accepts SQL literals directly. Check dynamically built SQL for injection, then wrap it in `sqlx::AssertSqlSafe(...)`.

Each operation has its own method:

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

`select` returns rows, and `select_one` returns an optional row. `update` and `delete` return the number of affected rows, and `insert`, `statement`, and `unprepared` return SQLx's query result.

> [!NOTE]
> Each connection caches its prepared statements. On PostgreSQL in particular, keep parameter types stable for the same SQL text, or the server may reject the cached statement.

<a name="scalars-streaming-and-multiple-results"></a>
### Scalars, streaming, and multiple results

```rust
let count = connection.query("SELECT COUNT(*) FROM users").scalar::<i64>().await?;
let nullable = connection.query("SELECT NULL").scalar::<Option<String>>().await?;

use futures_util::TryStreamExt;
let mut cursor = connection.query("SELECT * FROM users ORDER BY id").cursor();
while let Some(row) = cursor.try_next().await? {
    // Process a native row without collecting the complete result.
}
drop(cursor);

connection.query("SELECT email FROM users").each(|row| async move {
    let email: String = row.try_get("email")?;
    println!("{email}");
    Ok(())
}).await?;

let results = connection.query("CALL reporting_summary(?)")
    .bind(2026_i32).select_result_sets().await?;
for result in results {
    let rows = result.rows;
    let native_completion = result.result;
}
```

`scalar` reads the first column of the first row, which must be the only column. If there's no row, it returns `None`. SQL NULL needs an optional type and returns `Some(None)`.

A cursor streams rows without collecting them and holds its connection until it finishes or you drop it. `each` awaits a callback for each row in turn and stops at the first error. The connection stays checked out while your callback runs, so avoid slow external work there when pool capacity matters. Use `cursor` directly when you need to `break` early or transform the stream.

`select_result_sets` returns every result set a statement produces, such as from a stored procedure, and `unprepared_result_sets` does the same for unbound batches. Both count as reads, so force the writer and mark records modified yourself for calls with side effects.

<a name="metadata-errors-and-escaping"></a>
### Metadata, errors, and escaping

`connection.driver_name()` and `configuration()` inspect a handle without connecting, while `server_version().await` asks the writer. Query errors carry the connection name, SQL, and binding metadata, and you can still match them with `error.is::<sqlx::Error>()`. `db::is_unique_violation(&error)` and `db::is_lost_connection(&error)` check native error codes.

Always prefer bindings. When SQL can't accept a parameter, `connection.escape(value)` returns a driver-specific quoted literal for nulls, booleans, numbers, text, and bytes.

> [!WARNING]
> `escape` quotes values, not identifiers. Never use it for table or column names.

<a name="query-diagnostics"></a>
## Query diagnostics

You can listen for executed queries, or inspect them before they run, on the manager or on a single connection:

```rust
manager.listen(|query| {
    tracing::debug!(connection = %query.connection, sql = %query.sql, elapsed = ?query.elapsed);
});
manager.before_executing(|query| {
    // Return an error to prevent acquisition and execution.
    Ok(())
});
```

Hooks are synchronous and can call back into the framework. Listeners see each successful query with its execution time, excluding the wait for a connection. Laravel Omega doesn't keep a query log or total query time, but you can collect both from a listener.

Bindings show their Rust type but redact their values. `.bind_visible(value)` opts a binding into its `Debug` representation. Literal SQL and database error messages can still contain secrets, so take care when you log them.

<a name="lost-connection-recovery"></a>
## Lost-connection recovery

Laravel Omega doesn't replay a query after a lost connection unless you opt in:

```rust
let count = connection.query("SELECT COUNT(*) FROM users")
    .retry_on_lost_connection().scalar::<i64>().await?;
```

This replays the query once after reconnecting. Use it only for idempotent queries, because even a `SELECT` can call a function with side effects. Laravel Omega never replays transactions, cursors, or commits.

<a name="transactions"></a>
## Transactions

A transaction pins one writer connection. The `transaction` method commits when your closure succeeds and rolls back when it returns an error:

```rust
connection.transaction(async |tx| {
    tx.query("UPDATE accounts SET balance = balance - ? WHERE id = ?")
        .bind(25_i64).bind(1_i64).update().await?;
    tx.query("UPDATE accounts SET balance = balance + ? WHERE id = ?")
        .bind(25_i64).bind(2_i64).update().await?;
    Ok(())
}).await?;
```

The closure is an async closure, so it can borrow the transaction and your local variables across awaits. It can also return a value.

> [!WARNING]
> Queries join the transaction only when they run through it, using `tx.query(...)` or `db::query!(tx, ...)`. A query through the connection, or a connection-free `db::query!`, runs on a separate pooled connection. With a pool size of one, that query waits for the transaction's connection and may time out. Likewise, calling `transaction` or `begin` on another connection inside the closure starts a separate transaction. On the same connection it returns an error straight away, because a second writer would wait for the transaction around it. Use `tx.begin()` to nest.

You can also manage transactions yourself. Calling `begin` on a transaction creates a savepoint:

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

Dropping an unfinished transaction rolls it back. Committing a savepoint releases it, and only the outermost commit makes data durable. `transaction.level()` returns the nesting level, and `before_starting_transaction` on the manager or a connection installs a guard that runs before each `BEGIN` or savepoint.

Once a transaction fails in a way that leaves its state uncertain, such as a timed-out savepoint or a PostgreSQL statement error, Laravel Omega rejects further queries and commits on it, even if you caught the original error. Roll back and start again. Run schema changes outside transactions, because some statements, such as MySQL DDL, commit implicitly.

<a name="retrying-concurrency-failures"></a>
### Retrying concurrency failures

`transaction_with_attempts` retries the closure when the database reports a deadlock or similar conflict:

```rust
connection.transaction_with_attempts(3, async |tx| {
    tx.query("UPDATE accounts SET balance = balance + 1 WHERE id = ?")
        .bind(42_i64).update().await?;
    Ok(())
}).await?;
```

The number counts total attempts, including the first. Each attempt runs a fresh copy of the closure, so it must be `Clone`. Borrowing local variables works, but mutating them doesn't: to count attempts, use an atomic such as `AtomicUsize`. `transaction_with_attempts` always begins a transaction of its own, so it can also retry inside another connection's transaction closure. A savepoint can't retry by itself. There's no backoff between attempts.

Retries cover these errors:

- PostgreSQL serialization failures and deadlocks, with codes `40001` and `40P01`.
- MySQL and MariaDB deadlocks and lock wait timeouts, with codes `1213` and `1205`.
- SQLite's `BUSY` and `LOCKED` errors.

Constraint violations, lost connections, and your own errors don't trigger a retry. Each failed attempt rolls back and discards its after-commit callbacks.

Keep other side effects out of a retryable body, or make them idempotent, and register follow-up work with `after_commit`.

<a name="after-commit-work-from-business-logic"></a>
### After-commit work

Sometimes you want to send an email or notify another service only once your data is committed. `db::after_commit` registers that work from anywhere inside a transaction, without passing the transaction around:

```rust
async fn announce_order(order_id: i64) -> laravel::Result<()> {
    laravel::db::after_commit(move || async move {
        tracing::info!(order_id, "Order committed");
        Ok(())
    }).await
}

connection.transaction(async |tx| {
    tx.query("INSERT INTO orders (id) VALUES (?)").bind(42_i64).insert().await?;
    announce_order(42).await?;
    Ok(())
}).await?;
```

With no transaction in progress, the callback runs immediately. The transaction helpers set this up for you. With a manual transaction, register directly with `tx.after_commit(...)`, or wrap business logic in `tx.scope` so `db::after_commit` can find it:

```rust
let mut tx = connection.begin().await?;
tx.scope(async |tx| {
    tx.query("INSERT INTO orders (id) VALUES (?)").bind(43_i64).insert().await?;
    announce_order(43).await?;
    Ok(())
}).await?;
tx.after_commit(|| async { Ok(()) }).await?;
tx.commit().await?;
```

Savepoints work the same way. Work registered in a savepoint waits for the outermost commit. Laravel Omega discards it if that savepoint, or any transaction around it, rolls back. Callbacks run in the order they were registered, with a savepoint's callbacks before its parent's.

`db::after_commit`, `db::after_rollback`, and held events don't name a connection. They belong to the innermost transaction whose closure or `scope` is running, whatever its connection. A transaction you begin on another connection inside a transaction's closure commits on its own, so its callbacks run when it commits or rolls back, and the outer transaction's outcome doesn't affect them:

```rust
connection.transaction(async |tx| {
    tx.query("INSERT INTO orders (id) VALUES (?)").bind(44_i64).insert().await?;
    db::named("audit")?.transaction(async |audit| {
        audit.query("INSERT INTO entries (order_id) VALUES (?)").bind(44_i64).insert().await?;
        // Runs when the audit transaction commits.
        announce_order(44).await
    }).await?;
    // Waits for the outer transaction again.
    announce_order(44).await
}).await?;
```

Callbacks run after the commit, once the connection has been released, so they can query the committed data or start new transactions. They must be `Send + 'static`, so capture owned values. The first callback error stops the rest and returns an `AfterCommitError`, but the data stays committed.

Work spawned with `task::spawn` or `task::spawn_blocking` belongs to the same transaction, but raw `tokio::spawn` tasks don't. Await any spawned work that registers callbacks before the transaction finishes. Nothing awaits `task::background` work, so it never belongs to the transaction it starts in: its callbacks run straight away, and it can begin transactions of its own on the same connection.

To hold an application-defined event's listeners until commit, mark the event with [`#[event(after_commit)]`](events.md#dispatching-events-after-commit), or individual listeners with `#[listener(after_commit)]`. Framework-produced notifications ignore after-commit deferral.

> [!NOTE]
> After-commit callbacks live in memory. If the process exits before they run, they're lost.

<a name="after-rollback-work"></a>
### After-rollback work

Likewise, `db::after_rollback` registers work to run if the transaction rolls back:

```rust
connection.transaction(async |tx| {
    db::after_rollback(|| async {
        tracing::info!("Transaction rolled back");
        Ok(())
    }).await?;
    tx.query("INSERT INTO orders (id) VALUES (?)").bind(42_i64).insert().await?;
    Ok(())
}).await?;
```

Outside a transaction, it does nothing. You can also register synchronously with `tx.after_rollback(callback)?`. Callbacks run when a rollback is awaited, including for failed retry attempts, and a successful commit discards them. A failing callback returns an `AfterRollbackError`. Dropped or cancelled transactions, and commits whose outcome is unknown, discard rollback callbacks without running them.

<a name="laziness-and-dynamic-connections"></a>
## Laziness and dynamic connections

Connections are lazy. Booting the application, registering connections, and looking them up never open a database. The first query, acquisition, or transaction does, and that's when configuration and connectivity errors surface. An unused database never stops `route:list` or other commands from running, unless your own boot code queries it.

You can register connections at runtime, such as from a `booted` callback:

```rust
use laravel::{Application, db::DatabaseManager};
use laravel::config::database::ConnectionConfig;

Application::configure().booted(|app| async move {
    app.resolve::<DatabaseManager>().await?.add_connection(
        "reporting",
        ConnectionConfig::new("sqlite://storage/app/reporting.sqlite?mode=rwc"),
    );

    Ok(())
});
```

Providers can do the same in `boot`, and requests and commands can use `db::manager().add_connection(...)` or inject `DatabaseManager`. For a one-off connection that doesn't need a name, use `manager.connect_for::<Sqlite>(ConnectionConfig::new(...))` and keep the handle to reuse its pools. Dropping its last handle closes them.

The manager also controls connection lifecycles:

| Method | Effect |
| --- | --- |
| `add_connection(name, config)` | Replaces the definition for future lookups. Existing handles keep their old config and pools, which close once those handles are dropped. |
| `manager.disconnect(name)` or `connection.disconnect()` | Retires the pools. They reopen lazily on next use. |
| `manager.reconnect(name)` | Refreshes the pools lazily, keeping the connection's identity. |
| `manager.purge(name)` | Gives future lookups a fresh identity and pools. Existing handles stay valid, and the old pools close once they're dropped. |
| `manager.remove_connection(name)` | Removes the definition. Existing handles stay valid, and its pools close once they're dropped. |
| `connection.close().await` | Closes the pools and waits for checked-out connections. |
| `manager.shutdown().await` | Permanently closes every pool the manager opened, apart from native pools that outlived their connection. |

These methods affect pools that the whole application shares, so don't use them for per-request cleanup. Don't await `close` while holding a transaction from the same connection, since it waits for you to release it.

A replaced, purged, or removed definition, or a one-off connection, closes its pools in the background once nothing uses it, that is, once you drop the last handle, query, stream, or transaction. Work in flight finishes first. To close a definition's pools straight away, call `disconnect(name)` before replacing or removing it. Checked-out connections and transactions still finish, but native pool clones stop handing out connections.

A native pool from `pool()` or `read_pool()` that outlives every handle to its connection becomes yours. Laravel Omega no longer closes it, even at shutdown, and SQLx closes its connections when you drop the last clone. If you want Laravel Omega to close a long-lived native pool, keep the connection handle alongside it.

The server closes database pools during [graceful shutdown](console.md#stopping-gracefully), after requests and background work finish, and console commands close them when they end. If you run your own server or runtime, call `manager.shutdown()` after draining your work.

<a name="scoped-default-connections"></a>
### Scoped default connections

`manager.set_default_connection(name)` changes the default for the whole application. For per-request choices such as tenancy, use a named connection or a scoped override instead:

```rust
db::using_connection("tenant_42", async {
    let tenant = db::connection_for::<Sqlite>()?;
    tenant.query("SELECT 1").select().await?;
    Ok::<_, laravel::Error>(())
}).await?;
```

Overrides nest, and each one restores the previous default when it ends, even on cancellation or panic. Tasks spawned through the framework inherit them, but raw Tokio tasks don't. `manager.using_connection(name, future)` works outside an application context too. For introspection, the manager offers `default_connection`, `connection_names`, `configuration(name)`, `supported_drivers`, and `available_drivers`.

<a name="native-sqlx-access"></a>
## Native SQLx access

When you need something Laravel Omega doesn't wrap, such as `query_as`, `raw_sql`, or backend-specific features, use SQLx directly. `connection.pool().await?` returns the writer pool, `read_pool().await?` returns the pool the current scope would read from, and `connection.acquire().await?` checks out a writer connection. A transaction exposes its connection through `&mut *transaction`.

Native queries bypass Laravel Omega's modification tracking, diagnostics, retries, and host failover. Call `set_record_modification_state(true)` after a native write if you rely on sticky reads. Inside a transaction, propagate native errors rather than catching them and continuing, and use Laravel Omega's transactions and savepoints rather than SQL `BEGIN` statements when you need after-commit callbacks.

You don't need SQLx's compile-time query macros. If you use them, enable SQLx's `macros` feature and manage your schema and offline metadata yourself. Laravel Omega doesn't integrate migrations yet.

<a name="events"></a>
## Events

Database connections dispatch [events](events.md) from `laravel::db::events`:

| Event | Dispatched when |
| --- | --- |
| `ConnectionEstablished` | The first typed lookup creates a managed connection wrapper |
| `QueryExecuted` | A managed query succeeds |
| `TransactionBeginning` | A transaction begins or a savepoint is created |
| `TransactionCommitting` | A transaction is about to attempt commit or release a savepoint |
| `TransactionCommitted` | Commit or savepoint release succeeds, after completion callbacks finish |
| `TransactionRolledBack` | An awaited rollback is confirmed and rollback callbacks finish |

Register listeners through `with_events`:

```rust
use laravel::Application;
use laravel::db::events::QueryExecuted;
use laravel::event::Event;

let app = Application::configure().with_events(|events, _| {
	events.listen(|event: Event<QueryExecuted>| async move {
		tracing::debug!(sql = %event.query.sql, elapsed = ?event.query.elapsed);
	});
}).create();
```

`QueryExecuted` carries owned `QueryInfo` with the same binding redaction as [query diagnostics](#query-diagnostics). Synchronous diagnostic listeners run first, followed by awaited event listeners. Failed queries do not emit `QueryExecuted`. Cursors emit it on the first successful fetch, including an empty result. A later streaming error does not undo that event. Native SQLx queries bypass these events.

Transaction events carry the connection name, driver, and nesting `level`, starting at one for a root transaction. A savepoint commit does not mean the outer transaction committed. Completion events run after callbacks, even when a callback returns an error. Drop, cancellation, failed begins, and uncertain rollback outcomes do not emit confirmed completion events.

Database notifications follow the [built-in event contract](events.md#built-in-events). They ignore event-level and listener-level after-commit deferral, including `listen_after_commit`. Listeners observe queries and transaction stages as they occur, even when the transaction or savepoint later rolls back.

Root completion listeners run after the connection is released and may query it again. Begin, committing, transaction-query, and cursor listeners still hold a connection. Do not acquire from the same pool in those listeners if all its connections could be in use.

`ConnectionEstablished` describes a logical wrapper, not an open socket. Repeated lookups and clones do not emit it again. Purging or replacing the connection definition creates a new identity that can emit it. Configuration and connectivity remain lazy.

Connection lookup is synchronous, so `ConnectionEstablished` uses [background delivery](events.md#background-dispatch). Its listeners need not finish before lookup returns or before query listeners run. Background delivery requires a Tokio runtime and stops accepting events during shutdown.

All database events require an application context. Standalone managers retain diagnostics without dispatching application events. Listener errors and unwinding panics are reported without changing database results or retry decisions. Failed observers do not stop later listeners or callbacks. Except for `ConnectionEstablished`, listeners are awaited in registration order, so listener latency delays the caller. Cancelling the caller can interrupt delivery. Explicit application `db::after_commit` callbacks retain their normal [failure behavior](#after-commit-work-from-business-logic).
