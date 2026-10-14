# Database

- [Introduction](#introduction)
    - [Drivers](#drivers)
- [Configuration](#configuration)
    - [Typed Options and Session Policy](#typed-options-and-session-policy)
- [Read and Write Connections](#read-and-write-connections)
- [Running Queries](#raw-queries)
    - [Running a Select Query](#running-a-select-query)
    - [Running Insert, Update and Delete Statements](#running-insert-update-and-delete-statements)
    - [Binding Values](#captured-bindings)
    - [Choosing a Connection](#driver-neutral-connections)
    - [Mapping Rows to Structs](#mapping-rows-to-structs)
    - [Inserts and Returning Writes](#typed-and-bulk-returning-writes)
    - [JSON, Collections and Identifiers](#json-collections-and-identifiers)
    - [Enums and IP Addresses](#enums-and-ip-addresses)
    - [Dates, Timestamps and Decimals](#dates-timestamps-and-decimals)
    - [Typed Access](#typed-access)
    - [Explicit Bindings](#explicit-bindings)
    - [Scalars, Streaming and Multiple Results](#scalars-streaming-and-multiple-results)
    - [Metadata, Errors and Escaping](#metadata-errors-and-escaping)
- [Query Diagnostics](#query-diagnostics)
- [Lost-Connection Recovery](#lost-connection-recovery)
- [Transactions](#transactions)
    - [Retrying Concurrency Failures](#retrying-concurrency-failures)
    - [After-Commit Work](#after-commit-work-from-business-logic)
    - [After-Rollback Work](#after-rollback-work)
- [Laziness and Dynamic Connections](#laziness-and-dynamic-connections)
    - [Scoped Default Connections](#scoped-default-connections)
- [Native SQLx Access](#native-sqlx-access)

<a name="introduction"></a>
## Introduction

Almost every web application talks to a database. Laravel Omega gives you named connections built on [SQLx](https://github.com/launchbadge/sqlx), so you can write plain SQL with the `db::query!` macro and have your variables bound safely, split reads and writes across replicas, wrap work in transactions, retry deadlocks and defer work until a transaction commits.

There's no query builder, ORM or migration runner yet. For now, you write SQL yourself and map rows into plain Rust structs.

<a name="drivers"></a>
### Drivers

SQLite, PostgreSQL and MySQL/MariaDB are all enabled by default, so you don't need any feature flags. If you disable the framework's default features, enable whichever of `database-sqlite`, `database-postgres` or `database-mysql` you need. SQLx itself is re-exported as `laravel::db::sqlx`.

A connection URL's scheme picks its driver, using the schemes SQLx accepts: `sqlite:`, `postgres://` or `postgresql://`, and `mysql://` or `mariadb://`.

<a name="configuration"></a>
## Configuration

Your application's database settings live in `src/config/database.rs`. The skeleton defines three connections, named `sqlite`, `mysql` and `postgres`. The `DB_CONNECTION` environment variable chooses the default connection (`sqlite` out of the box), and `DATABASE_URL` replaces that connection's URL while keeping its other settings:

```ini
DB_CONNECTION=sqlite
DATABASE_URL=sqlite://storage/app/database.sqlite?mode=rwc
```

Note that `config.database.default` is a connection **name**, not a driver. You can define as many connections as you like, including several that use the same driver. Unlike Laravel Classic, each connection is described by a URL rather than separate `DB_HOST`, `DB_PORT`, `DB_DATABASE`, `DB_USERNAME` and `DB_PASSWORD` settings:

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

SQLite paths are resolved against the application's base path, not the current working directory. The `mode=rwc` option creates a missing database file on first use, though its parent directory must already exist. For an isolated in-memory database, use `sqlite::memory:` with `max_connections = 1`. In-memory data only lives as long as its physical connection, so long-running tests may also want `idle_timeout` and `max_lifetime` set to `None`.

Each connection has a few pool settings:

| Setting | Default |
| --- | --- |
| `max_connections` | 5 |
| `acquire_timeout` | 30 seconds |
| `idle_timeout` | 10 minutes |
| `max_lifetime` | 30 minutes |

Debug output redacts each connection's source, which may contain credentials, along with its initialization SQL.

<a name="typed-options-and-session-policy"></a>
### Typed Options and Session Policy

For credentials, TLS, sockets, timeouts or other driver-specific settings, you may use SQLx's typed builders instead of a URL:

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

`ConnectionConfig::sqlite(SqliteConnectOptions)` works the same way for journal mode, busy timeout and other SQLite settings. A connection's `source` is either a URL or typed options (`Source::Url`, `Source::Sqlite`, `Source::Postgres` or `Source::MySql`), so you may also swap just the source of an existing definition.

`initialize` runs trusted SQL, in order, on every newly opened physical connection, including replacements after a reconnect. It doesn't run on ordinary checkouts. If it fails, that connection is never handed out. Like queries, dynamically built initialization SQL must be wrapped in `AssertSqlSafe`.

> [!NOTE]
> Laravel Omega keeps SQLx's defaults rather than applying Laravel Classic's SQL modes, isolation level, timezone or SQLite pragmas. For example, SQLite foreign keys stay off unless you enable them as shown above.

<a name="read-and-write-connections"></a>
## Read and Write Connections

Sometimes you may wish to send `SELECT` statements to read replicas while writes go to your primary database. A single connection name can have a writer and any number of reader hosts:

```rust
use laravel::config::database::{ConnectionConfig, Endpoint};

let mut primary = ConnectionConfig::new("postgres://app:password@primary/app");
primary.write = Some(Endpoint::hosts(["primary", "standby"]));
primary.read = Some(Endpoint::hosts(["replica-1", "replica-2"]));
primary.sticky = true;
config.database.add_connection("primary", primary);
```

Host overrides keep the source's port, database, credentials and options. To change any of those, use `Endpoint::new(url)` instead. SQLite supports separate URL endpoints but not host overrides. With `read: None`, everything uses the writer. Pool settings and initialization SQL apply to each endpoint's pool independently.

Routing follows the query **method** you call. Omega never parses your SQL:

| Operation | Destination | Marks records modified |
| --- | --- | --- |
| `select`, `select_one`, `scalar`, `cursor`, result-set reads | Reader | Never |
| `statement`, `insert` | Writer | Before execution, even if it fails or affects no rows |
| `update`, `delete` | Writer | After success, when rows were affected |
| `unprepared` | Writer | After success |
| Queries through a transaction | Its writer | Same as above |

Reads use the writer instead while a transaction is active on that connection in the current scope, when you force it, or when the connection is `sticky` and the current scope has modified records. Each HTTP request, console command and `Application::scope` starts with fresh state. Rolling back a transaction does **not** clear the modified state. Outside application context, reads always use the writer.

Multiple hosts are chosen at random, and acquisition tries another host if one fails. A configured reader that's unavailable returns an error rather than quietly falling back to the writer. `max_connections` and `acquire_timeout` apply to each host's pool separately.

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

A `select` never marks records modified, even with `RETURNING`, which is why the example sets the state itself. The [returning-write methods](#typed-and-bulk-returning-writes) handle this for you. For a lock that outlives the query, run the locking read through a transaction.

To send every read in the current scope to the writer:

```rust
connection.use_write_connection_when_reading(true);
let users = connection.query("SELECT * FROM users").select().await?;
connection.use_write_connection_when_reading(false);
```

Passing `false` only removes your override. `has_modified_records()` inspects the current state and `set_record_modification_state(false)` clears it. These setters require application context.

Sticky bookkeeping doesn't prove that a failed write had no effect. If you catch a write error and then read to check what happened, force the writer explicitly. For a closer look at how this compares to Laravel Classic, see [Coming From PHP Laravel](coming-from-laravel.md#differs-database).

<a name="raw-queries"></a>
## Running Queries

Once your database connection is configured, you may run queries with the `db::query!` macro. Write your SQL as you normally would, and wrap any Rust variable you'd like to use in braces. The macro binds each one as a query parameter, so your SQL is always safe from injection:

```rust
use laravel::db;

let email = "taylor@example.com";

let user = db::query!("SELECT id, name FROM users WHERE email = {email}")
    .select_one()
    .await?;
```

That's the same as writing `?` placeholders and passing the bindings separately, as you might with Laravel Classic's `DB::select`, but you can't get the order wrong.

<a name="running-a-select-query"></a>
### Running a Select Query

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

Usually, you'll want rows as structs instead. Derive `db::FromRow` and call `select_as` or `select_one_as`, described in [Mapping Rows to Structs](#mapping-rows-to-structs). To get a single value, such as a count, use [`scalar`](#scalars-streaming-and-multiple-results).

<a name="running-insert-update-and-delete-statements"></a>
### Running Insert, Update and Delete Statements

The `insert`, `update` and `delete` methods run a write. `update` and `delete` return the number of rows affected:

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

To get the new row's ID, or any other column, back from an insert, see [Inserts and Returning Writes](#typed-and-bulk-returning-writes). Writes always run on the writer connection.

Some statements don't return anything, such as creating a table. For those, use `statement`:

```rust
db::query!("DROP TABLE users").statement().await?;
```

<a name="captured-bindings"></a>
### Binding Values

You may capture variables and field paths, such as `{email}`, `{user.id}`, `{user.profile.email}` and `{pair.0}`. Captures are borrowed, so your variables are still yours to use afterward.

To match against a list, spread a vector, array or slice with `{...name}`. It expands to one parameter per item, so it's perfect for an `IN` clause:

```rust
let roles = vec!["admin", "editor"];

let users = db::query!("SELECT * FROM users WHERE role IN ({...roles})")
    .select()
    .await?;
```

An empty list returns an error without running the query, including for `NOT IN`.

The macro only accepts plain variables and field paths. Method calls, indexing, arithmetic and SQL fragments won't compile, so compute a value into a variable first. A few more rules:

- Place captures outside SQL quotes and comments, and escape literal braces as `{{` and `}}`.
- Don't mix captures with manual `?` or `$1` parameters.
- For dialect-specific syntax the macro can't safely scan, such as PostgreSQL's `?` and `#` operators, use [explicit bindings](#explicit-bindings) instead.

<a name="bulk-row-expansion"></a>
#### Bulk Row Expansion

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

This builds a single `INSERT`. Keep the column list explicit and put the expansion directly after `VALUES`, without extra parentheses. Nested fields (`{...users(profile.email, status)}`), tuple fields (`{...pairs(0, 1)}`) and collections on a field (`{...batch.users(name, email)}`) all work. An empty collection fails before acquiring a connection.

Nothing is chunked for you, so split large collections yourself to stay within your database's parameter limits, wrapping the chunks in a transaction when they must commit together.

<a name="driver-neutral-connections"></a>
### Choosing a Connection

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

Looking up a connection never opens one, so resolve connections when you run a query rather than at startup, so [scoped defaults](#scoped-default-connections) apply. The connection-free form uses `?` on lookup errors, so it needs a function that returns a `Result`. Handlers and services may also inject `Inject<laravel::db::DatabaseManager>` and call `database.connection()`, `database.named("reporting")` or `database.connect(config)`. Code that holds the application, such as a `booted` hook, uses `app.resolve::<DatabaseManager>().await`.

Connections are driver-neutral: they return Laravel Omega's `AnyConnection`, `AnyQuery`, `AnyRow` and `AnyQueryResult` types, which dispatch to the concrete driver. SQL isn't translated between databases, so use `connection.driver()` when you need dialect-specific SQL.

Driver-neutral queries bind and decode these types:

- `bool`, signed and unsigned integers, `f32`/`f64`, strings and byte slices, plus `Option<T>` of any of them.
- JSON, collections, UUIDs and ULIDs, enums, IP addresses, dates and decimals, described in the sections below.

SQL NULL always decodes into `Option<T>`. Integer decoding is checked rather than truncated. MySQL supports the full `u64` range, while PostgreSQL and SQLite reject unsigned values above `i64::MAX` before acquiring a connection. Native PostgreSQL arrays aren't supported through this interface. Rows decode only the columns you ask for, and `len` and `column_names` inspect a row's metadata.

<a name="mapping-rows-to-structs"></a>
### Mapping Rows to Structs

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

Fields map by column name, so SQL aliases work too. Extra columns are ignored, while missing columns and incompatible values return errors. `Option<T>` accepts SQL NULL, not a missing column. No Serde derives are needed on the row struct.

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

The field type must implement `serde::de::DeserializeOwned`, and `rename` combines with it: `#[db(rename = "permissions", json)]`. A `#[db(json)]` column must not be SQL NULL; an `Option<T>` field there only accepts the JSON value `null`. For a nullable column, use `#[db(json(nullable))]`:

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

SQL NULL becomes `None`, and any other value is decoded as JSON and wrapped in `Some`. Write the `Option<T>` out explicitly rather than through a type alias.

`cursor_as::<User>()` streams mapped rows, stopping at the first error. For custom mapping, implement `db::FromRow::from_row(&db::AnyRow)` yourself. Native SQLx `query_as` uses SQLx's own, separate `FromRow` trait.

<a name="typed-and-bulk-returning-writes"></a>
### Inserts and Returning Writes

`statement` and `insert` return completion metadata. `rows_affected()` gives the native count and `last_insert_id()?` returns an `Option<i64>`. PostgreSQL always returns `None` there, so use `RETURNING` instead. On SQLite, only rely on it for insert results.

When an insert returns values, use `insert_returning_id` or `insert_returning`:

```rust
let name = "Taylor";
let id: Option<i64> = db::query!("INSERT INTO users (name) VALUES ({name}) RETURNING id")
    .insert_returning_id().await?;
let user = db::query!("INSERT INTO users (name) VALUES ({name}) RETURNING id, name")
    .insert_returning().await?;
```

`insert_returning_id` returns the first integer ID and rejects NULL, non-integer and multi-column results. `insert_returning` returns the first row, so you can decode UUIDs, timestamps or any other columns. Write the `RETURNING` clause yourself on PostgreSQL and SQLite. On MySQL, `insert_returning_id` reads the auto-increment ID from an ordinary `INSERT` **without** `RETURNING`.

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

The first-row methods return `Option<T>` and the all-row methods return `Vec<T>`. Without `_as`, they return rows instead. First-row methods don't limit how many records your SQL changes, and the order of returned rows is up to the database.

These methods always use the writer and track modifications like `insert`, `update` and `delete`, so you don't need to force the writer yourself. Support for `RETURNING` varies: PostgreSQL and SQLite support it on all three, MariaDB on `INSERT` and `DELETE`, and standard MySQL not at all. Omega never rewrites your SQL or emulates `RETURNING` with a follow-up query.

> [!WARNING]
> Rows are decoded after the write executes, so a decoding error doesn't undo the write. Use a transaction when a mapping failure must roll it back.

<a name="json-collections-and-identifiers"></a>
### JSON, Collections and Identifiers

On driver-neutral queries, `{roles}` binds a collection as a single JSON parameter, while `{...roles}` expands it into individual parameters. Byte vectors and slices stay binary; wrap them in `db::Json(bytes)` to store them as JSON instead. Your own types opt into direct JSON binding with `#[derive(db::Json)]`:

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

For any other serializable value, use `db::Json(value)` or `db::Value::json(&value)`. JSON is stored as native JSON on PostgreSQL and MySQL, and as text on SQLite. Serialization errors are returned before acquiring a connection.

Be careful to distinguish JSON `null` from SQL NULL: `serde_json::Value::Null` and `db::Json(None::<i64>)` are JSON `null`, while `None::<db::Json<i64>>` is SQL NULL.

UUIDs and ULIDs come straight from their own crates, so add `uuid = "1"` or `ulid = "1"` to your dependencies, along with their `serde` or generation features (such as `v4`) if you need them. `uuid::Uuid` binds as a native UUID on PostgreSQL and as text elsewhere; `ulid::Ulid` always binds as text. Both work in captures and list expansions, and decode with `row.try_get::<uuid::Uuid>("id")`. Binary UUID columns need [typed access](#typed-access).

<a name="enums-and-ip-addresses"></a>
### Enums and IP Addresses

Fieldless enums can be stored as text by deriving `db::Enum`:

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

This stores `enabled`, not the JSON string `"enabled"`. Serde owns the mapping in both directions, including renames and aliases, and unknown strings fail to decode. Variants with data are rejected at compile time. For structured enum representations, use `db::Json` instead.

`IpAddr`, `Ipv4Addr` and `Ipv6Addr` bind and decode as text, so store them in `TEXT` or `VARCHAR` columns. Native PostgreSQL `inet` and `cidr` codecs aren't included, though you may write `CAST({ip} AS inet)` and select `ip::text`.

Enums and IP addresses also work in validated request structs, `Option<T>` values and `{...values}` expansions.

<a name="dates-timestamps-and-decimals"></a>
### Dates, Timestamps and Decimals

Dates and times use the framework's [`laravel::time`](time.md) (Jiff) types, and exact decimals use `laravel::numeric::Decimal`:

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
| `time::civil::Time` | Time of day, not a duration | `TIME` | `TIME` (time-of-day subset) | Time text |
| `time::civil::DateTime` | Local date-time, no timezone | `TIMESTAMP` | `DATETIME` | Date-time text |
| `time::Timestamp` | An instant, normalized to UTC | `TIMESTAMPTZ` | `TIMESTAMP`, or UTC-valued `DATETIME` | RFC 3339 text |
| `numeric::Decimal` | Arbitrary-precision decimal (`BigDecimal`) | `NUMERIC` / `DECIMAL` | `DECIMAL` | **TEXT-affinity column** |

Invalid or out-of-range values return errors rather than wrapping. A few things to keep in mind:

- Timestamps preserve the instant, not the timezone it was displayed in.
- On MySQL, timestamps need a UTC session. SQLx sets `time_zone = '+00:00'` by default, so don't override it when using `Timestamp`.
- PostgreSQL and MySQL truncate below microseconds, so choose fractional column precision explicitly, such as `DATETIME(6)`. SQLite's text format keeps nanoseconds.
- Decimals never pass through a float. Parse them from strings, and remember the database still rounds to a column's declared scale.

> [!WARNING]
> SQLite has no exact decimal type. Store decimals in a `TEXT` column, **not** `NUMERIC` or `DECIMAL`, which can silently convert them to a lossy `REAL`. Decimal decoding rejects `REAL` and `INTEGER` values. Text sorts lexically, so do arithmetic in Rust or use a database with native decimals. Native SQLx access on SQLite uses `sqlx::types::Text<Decimal>`.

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

`Valid<NewPayment>` accepts form strings and JSON numbers or strings without rounding through `f64`, then you may bind `{input.amount}` directly. Decimals serialize back to JSON as strings, protecting their precision in JavaScript clients. See [validation](validation.md) for the cases where quoted decimal strings are required.

<a name="typed-access"></a>
### Typed Access

When you need SQLx's native types, ask for a typed connection with `db::connection_for::<Postgres>()` or `db::named_for::<Postgres>("reporting")`. The manager has matching `connection_for`, `named_for` and `connect_for` methods. You can also convert a neutral handle without creating new pools:

```rust
let connection = db::connection()?;
let postgres = connection.typed::<Postgres>()?; // Errors on a driver mismatch.
let pool = postgres.pool().await?; // Native SQLx escape hatch.
```

Both handles share the same pools and routing state.

<a name="explicit-bindings"></a>
### Explicit Bindings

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

SQLite and MySQL use `?` placeholders, while PostgreSQL uses `$1`, `$2` and so on. Identifiers can't be bound as values. SQLx accepts SQL literals directly, but dynamically built SQL must be wrapped in `sqlx::AssertSqlSafe(...)` once you've checked it for injection.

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

`select` returns rows and `select_one` an optional row. `update` and `delete` return the number of affected rows, and `insert`, `statement` and `unprepared` return SQLx's query result.

> [!NOTE]
> Prepared statements are cached per connection. On PostgreSQL in particular, keep parameter types stable for the same SQL text, or the server may reject the cached statement.

<a name="scalars-streaming-and-multiple-results"></a>
### Scalars, Streaming and Multiple Results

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

`scalar` reads the first column of the first row, which must be the only column. No row returns `None`, and SQL NULL needs an optional type and returns `Some(None)`.

A cursor streams rows without collecting them, holding its connection until it finishes or is dropped. `each` awaits a callback for each row in turn, stopping at the first error. Since the connection stays checked out while your callback runs, avoid slow external work there when pool capacity matters. Use `cursor` directly when you need to `break` early or transform the stream.

`select_result_sets` returns every result set a statement produces, such as from a stored procedure, and `unprepared_result_sets` does the same for unbound batches. Both are treated as **reads**, so force the writer and mark records modified yourself for calls with side effects.

<a name="metadata-errors-and-escaping"></a>
### Metadata, Errors and Escaping

`connection.driver_name()` and `configuration()` inspect a handle without connecting, while `server_version().await` asks the writer. Query errors carry the connection name, SQL and binding metadata, and stay matchable with `error.is::<sqlx::Error>()`. `db::is_unique_violation(&error)` and `db::is_lost_connection(&error)` check native error codes.

Always prefer bindings. When SQL can't accept a parameter, `connection.escape(value)` returns a driver-specific quoted literal for nulls, booleans, numbers, text and bytes.

> [!WARNING]
> `escape` quotes **values**, not identifiers. Never use it for table or column names.

<a name="query-diagnostics"></a>
## Query Diagnostics

You may listen for executed queries, or inspect them before they run, on the manager or on a single connection:

```rust
manager.listen(|query| {
    tracing::debug!(connection = %query.connection, sql = %query.sql, elapsed = ?query.elapsed);
});
manager.before_executing(|query| {
    // Return an error to prevent acquisition and execution.
    Ok(())
});
```

Hooks are synchronous and may call back into the framework. Listeners see each successful query with its execution time, excluding the wait for a connection. Omega doesn't keep a query log or total query time, but you can collect both from a listener.

Bindings show their Rust type but redact their values. `.bind_visible(value)` opts a binding into its `Debug` representation. Literal SQL and database error messages can still contain secrets, so keep that in mind when logging them.

With [OpenTelemetry](telemetry.md#database-queries) enabled, managed queries also create child spans automatically. Exported metadata identifies the driver, logical connection and recognized SQL operation, never SQL text or binding values. Spans include acquisition time; cursor spans cover consumption through exhaustion, error or drop. Existing listener timings and behavior are unchanged.

<a name="lost-connection-recovery"></a>
## Lost-Connection Recovery

Queries aren't replayed after a lost connection unless you opt in:

```rust
let count = connection.query("SELECT COUNT(*) FROM users")
    .retry_on_lost_connection().scalar::<i64>().await?;
```

This replays the query **once** after reconnecting. Only use it for idempotent queries, since even a `SELECT` can call a function with side effects. Transactions, cursors and commits are never replayed. Unlike Laravel Classic, which may replay a lost write, this is always opt-in.

<a name="transactions"></a>
## Transactions

A transaction pins one **writer** connection. The `transaction` method commits when your closure succeeds and rolls back when it returns an error:

```rust
connection.transaction(|tx| Box::pin(async move {
    tx.query("UPDATE accounts SET balance = balance - ? WHERE id = ?")
        .bind(25_i64).bind(1_i64).update().await?;
    tx.query("UPDATE accounts SET balance = balance + ? WHERE id = ?")
        .bind(25_i64).bind(2_i64).update().await?;
    Ok(())
})).await?;
```

The `Box::pin` lets the closure borrow the transaction across awaits and keeps the future `Send` for HTTP handlers. The closure may also return a value.

> [!WARNING]
> Queries only join the transaction when they run through it, using `tx.query(...)` or `db::query!(tx, ...)`. A query through the connection, or a connection-free `db::query!`, runs on a separate pooled connection, and with a pool size of one it will wait for the transaction's connection and may time out. Likewise, calling `transaction` or `begin` on another connection inside the closure starts a separate transaction. On the same connection it returns an error straight away, since a second writer would wait for the transaction around it. Use `tx.begin()` to nest.

You may also manage transactions yourself. Calling `begin` on a transaction creates a savepoint:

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

Once a transaction fails in a way that leaves its state uncertain, such as a timed-out savepoint or a PostgreSQL statement error, Omega rejects further queries and commits on it, even if you caught the original error. Roll back and start again. Run schema changes outside transactions, since statements like MySQL DDL commit implicitly.

<a name="retrying-concurrency-failures"></a>
### Retrying Concurrency Failures

`transaction_with_attempts` retries the closure when the database reports a deadlock or similar conflict:

```rust
connection.transaction_with_attempts(3, |tx| Box::pin(async move {
    tx.query("UPDATE accounts SET balance = balance + 1 WHERE id = ?")
        .bind(42_i64).update().await?;
    Ok(())
})).await?;
```

The number counts **total attempts**, including the first. Each attempt creates a new future, so clone any owned values the body needs inside the closure, before `Box::pin`. It always begins a transaction of its own, so it may retry inside another connection's transaction closure too, but a savepoint can't retry by itself. There's no backoff between attempts.

Retries cover PostgreSQL serialization failures and deadlocks (`40001`, `40P01`), MySQL and MariaDB deadlocks and lock wait timeouts (`1213`, `1205`), and SQLite's `BUSY` and `LOCKED` errors. Constraint violations, lost connections and your own errors aren't retried. Each failed attempt rolls back and discards its after-commit callbacks.

Keep other side effects out of a retryable body, or make them idempotent, and register follow-up work with `after_commit`.

<a name="after-commit-work-from-business-logic"></a>
### After-Commit Work

Sometimes you only want to send an email or notify another service once your data is safely committed. `db::after_commit` registers that work from anywhere inside a transaction, without passing the transaction around:

```rust
async fn announce_order(order_id: i64) -> laravel::Result<()> {
    laravel::db::after_commit(move || async move {
        tracing::info!(order_id, "Order committed");
        Ok(())
    }).await
}

connection.transaction(|tx| Box::pin(async move {
    tx.query("INSERT INTO orders (id) VALUES (?)").bind(42_i64).insert().await?;
    announce_order(42).await?;
    Ok(())
})).await?;
```

With no transaction in progress, the callback runs immediately. The transaction helpers set this up automatically. With a manual transaction, register directly with `tx.after_commit(...)`, or wrap business logic in `tx.scope` so `db::after_commit` can find it:

```rust
let mut tx = connection.begin().await?;
tx.scope(|tx| Box::pin(async move {
    tx.query("INSERT INTO orders (id) VALUES (?)").bind(43_i64).insert().await?;
    announce_order(43).await?;
    Ok(())
})).await?;
tx.after_commit(|| async { Ok(()) }).await?;
tx.commit().await?;
```

Savepoints work the same way. Work registered in a savepoint waits for the outermost commit, and is discarded if that savepoint, or any transaction around it, rolls back. Callbacks run in the order they were registered, with a savepoint's callbacks before its parent's.

`db::after_commit`, `db::after_rollback` and held events don't name a connection. They belong to the innermost transaction whose closure or `scope` is running, whatever its connection. A transaction you begin on another connection inside a transaction's closure commits on its own, so its callbacks run when it commits or rolls back, and the outer transaction's outcome doesn't affect them:

```rust
connection.transaction(|tx| Box::pin(async move {
    tx.query("INSERT INTO orders (id) VALUES (?)").bind(44_i64).insert().await?;
    db::named("audit")?.transaction(|audit| Box::pin(async move {
        audit.query("INSERT INTO entries (order_id) VALUES (?)").bind(44_i64).insert().await?;
        // Runs when the audit transaction commits.
        announce_order(44).await
    })).await?;
    // Waits for the outer transaction again.
    announce_order(44).await
})).await?;
```

Callbacks run after the commit, once the connection has been released, so they may query the committed data or start new transactions. They must be `Send + 'static`, so capture owned values. The first callback error stops the rest and returns an `AfterCommitError`, but the data stays committed.

Work spawned with `task::spawn` or `task::spawn_blocking` belongs to the same transaction, but raw `tokio::spawn` tasks don't. Await any spawned work that registers callbacks before the transaction finishes.

To hold an event's listeners until commit, mark the event with [`#[after_commit]`](events.md#dispatching-events-after-commit), or individual listeners with `#[listener(after_commit)]`.

> [!NOTE]
> After-commit callbacks live in memory. If the process exits before they run, they're lost.

<a name="after-rollback-work"></a>
### After-Rollback Work

Likewise, `db::after_rollback` registers work to run if the transaction rolls back:

```rust
connection.transaction(|tx| Box::pin(async move {
    db::after_rollback(|| async {
        tracing::info!("Transaction rolled back");
        Ok(())
    }).await?;
    tx.query("INSERT INTO orders (id) VALUES (?)").bind(42_i64).insert().await?;
    Ok(())
})).await?;
```

Outside a transaction, it does nothing. You may also register synchronously with `tx.after_rollback(callback)?`. Callbacks run when a rollback is awaited, including for failed retry attempts, and a successful commit discards them. A failing callback returns an `AfterRollbackError`. Dropped or cancelled transactions, and commits whose outcome is unknown, discard rollback callbacks without running them.

<a name="laziness-and-dynamic-connections"></a>
## Laziness and Dynamic Connections

Connections are lazy. Booting the application, registering connections and looking them up never open a database. The first query, acquisition or transaction does, and that's when configuration and connectivity errors surface. An unused database never stops `route:list` or other commands from running, unless your own boot code queries it.

You may register connections at runtime, such as from a `booted` callback:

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

The manager also manages connection lifecycles:

| Method | Effect |
| --- | --- |
| `add_connection(name, config)` | Replaces the definition for future lookups. Existing handles keep their old config and pools, which close once those handles are dropped. |
| `manager.disconnect(name)` / `connection.disconnect()` | Retires the pools. They reopen lazily on next use. |
| `manager.reconnect(name)` | Refreshes the pools lazily, keeping the connection's identity. |
| `manager.purge(name)` | Gives future lookups a fresh identity and pools. Existing handles stay valid, and the old pools close once they're dropped. |
| `manager.remove_connection(name)` | Removes the definition. Existing handles stay valid, and its pools close once they're dropped. |
| `connection.close().await` | Closes the pools and waits for checked-out connections. |
| `manager.shutdown().await` | Permanently closes every pool the manager opened, apart from native pools that outlived their connection. |

These affect pools shared by the whole application, so don't use them for per-request cleanup. Don't await `close` while holding a transaction from the same connection, since it waits for you to release it.

A replaced, purged or removed definition, or a one-off connection, closes its pools in the background once nothing uses it: when the last handle, query, stream or transaction is dropped. Work in flight finishes first. To close a definition's pools straight away, call `disconnect(name)` before replacing or removing it; checked-out connections and transactions still finish, but native pool clones stop handing out connections.

A native pool from `pool()` or `read_pool()` that outlives every handle to its connection becomes yours: Omega no longer closes it, even at shutdown, and SQLx closes its connections when you drop the last clone. Keep the connection handle alongside a long-lived native pool if you want Omega to close it.

The server closes database pools during [graceful shutdown](console.md#stopping-gracefully), after requests and background work finish, and console commands close them when they end. If you run your own server or runtime, call `manager.shutdown()` after draining your work.

<a name="scoped-default-connections"></a>
### Scoped Default Connections

`manager.set_default_connection(name)` changes the default for the whole application. For per-request choices such as tenancy, use a named connection or a scoped override instead:

```rust
db::using_connection("tenant_42", async {
    let tenant = db::connection_for::<Sqlite>()?;
    tenant.query("SELECT 1").select().await?;
    Ok::<_, laravel::Error>(())
}).await?;
```

Overrides nest and are restored automatically, even on cancellation or panic. Tasks spawned through the framework inherit them, but raw Tokio tasks don't. `manager.using_connection(name, future)` works outside application context too. For introspection, the manager offers `default_connection`, `connection_names`, `configuration(name)`, `supported_drivers` and `available_drivers`.

<a name="native-sqlx-access"></a>
## Native SQLx Access

When you need something Omega doesn't wrap, such as `query_as`, `raw_sql` or backend-specific features, drop down to SQLx. `connection.pool().await?` returns the writer pool, `read_pool().await?` returns the pool the current scope would read from, and `connection.acquire().await?` checks out a writer connection. A transaction exposes its connection through `&mut *transaction`.

Native queries bypass Omega's modification tracking, diagnostics, retries and host failover. Call `set_record_modification_state(true)` after a native write if you rely on sticky reads. Inside a transaction, propagate native errors rather than catching them and continuing, and use Omega's transactions and savepoints rather than SQL `BEGIN` statements when you need after-commit callbacks.

SQLx's compile-time query macros aren't required. If you choose them, enable SQLx's `macros` feature and manage your schema and offline metadata yourself. Migrations aren't integrated yet.
