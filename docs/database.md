# Database

Laravel Omega provides named, lazy [SQLx](https://github.com/launchbadge/sqlx) connections for raw SQL, read/write routing, writer-pinned transactions, concurrency retries and after-commit callbacks. It does not include a relational query builder, models or migrations.

## Drivers

SQLite, PostgreSQL and MySQL/MariaDB are enabled by default. Applications do not need driver feature flags:

```toml
laravel-omega = { path = "../omega-framework" }
```

The database features require Rust 1.94 or later. Applications disabling default features can enable any of `database-sqlite`, `database-postgres`, or `database-mysql`. SQLx is re-exported as `laravel::db::sqlx`.

A connection URL's scheme selects its driver, using the schemes SQLx accepts: `sqlite:`, `postgres://` or `postgresql://`, and `mysql://` or `mariadb://`.

## Configuration

`config.database.default` is a connection **name**, not a driver. `DB_CONNECTION` sets it (initially `sqlite`), and `DATABASE_URL` defines that connection; with no URL, no connection is configured implicitly. Define any number of other names, including several using the same driver:

```rust
use laravel::config::Env;
use laravel::config::database::{ConnectionConfig, Database};

pub fn config(env: &Env) -> Database {
    let mut database = Database::from_env(env);

    database.add_connection("reporting", ConnectionConfig::new("sqlite://storage/app/reporting.sqlite?mode=rwc"));

    database
}
```

`add_connection` replaces any connection with the same name, including the one `DATABASE_URL` defined; `database.connections` is an ordinary map when you need more control. To give the default connection settings of its own while `DATABASE_URL` still says where it connects, replace only its `source`:

```rust
use laravel::config::database::{ConnectionConfig, Source};

let mut primary = ConnectionConfig::new("sqlite://storage/app/database.sqlite?mode=rwc");
primary.max_connections = 20;
if let Some(url) = env.get::<String>("DATABASE_URL") {
    primary.source = Source::Url(url);
}
database.add_connection("primary", primary);
```

This can live in the application's `src/config/database.rs`. Declare `mod database;` in `src/config/mod.rs` and assign `config.database = database::config(env)` in its `configure(config: &mut Config, env: &Env)` hook, alongside `config.cors = cors::config()`. Rust modules are explicit: files are not discovered automatically. Unlike Laravel Classic, connections use URLs rather than separate `DB_HOST`, `DB_PORT`, `DB_DATABASE`, `DB_USERNAME` and `DB_PASSWORD` settings.

SQLite paths are resolved against `config.app.base_path`, not the current working directory. `mode=rwc` creates a missing file on first use; its parent directory must already exist. For an isolated in-memory database, use `sqlite::memory:` and set `max_connections = 1`. In-memory data lasts only while its physical connection exists; consider setting `idle_timeout` and `max_lifetime` to `None` for long-lived tests.

Pool settings include `max_connections`, `acquire_timeout`, `idle_timeout` and `max_lifetime`. Debug output redacts each connection's source, which may contain credentials, and its initialization SQL.

### Typed options and session policy

Use SQLx's typed builders instead of a URL for credentials, TLS, sockets, timeouts or driver-specific settings:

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

`ConnectionConfig::sqlite(SqliteConnectOptions)` also exposes journal mode, busy timeout and other SQLite settings. A connection's `source` is either a URL or typed options: `Source::Url`, `Source::Sqlite`, `Source::Postgres` or `Source::MySql`. SQLite filenames in typed options still resolve against the application base path.

`initialize` executes trusted SQL in order on **every newly opened physical connection**, including replacements after reconnect. It does not run on ordinary checkout or reset application-made session changes. Initialization failure prevents that connection from being leased; SQLx retries opening within the acquisition timeout. Use bound queries for application data; dynamic trusted initialization SQL requires `AssertSqlSafe` just like dynamic queries.

Omega retains SQLx's defaults rather than silently imposing Laravel Classic's SQL modes, isolation, timezone or SQLite pragma policy. Configure those explicitly through typed options and initialization SQL. These are built-in driver options, not custom connector/pool registration.

## Read and write connections

One connection name can have a writer and one or more reader hosts:

```rust
use laravel::config::database::{ConnectionConfig, Endpoint};

let mut primary = ConnectionConfig::new("postgres://app:password@primary/app");
primary.write = Some(Endpoint::hosts(["primary", "standby"]));
primary.read = Some(Endpoint::hosts(["replica-1", "replica-2"]));
primary.sticky = true;
config.database.add_connection("primary", primary);
```

Host overrides keep the connection source's port, database, credentials and options. `Endpoint::new(url)` replaces the source instead, for a different port, database or credentials. With both a `url` and `hosts`, the hosts replace the URL's host. SQLite supports separate URL endpoints but not host overrides. Pool settings and initialization SQL are shared, applied independently to each endpoint's pool. `write: None` uses the connection's source; `read: None` uses the writer for everything. `sticky` defaults to `false`.

Routing follows the **operation**, never SQL parsing:

| Operation | Destination | Modification state |
| --- | --- | --- |
| `select`, `select_one`, `scalar`, `cursor`, result-set reads | Reader, subject to overrides below | Unchanged |
| `statement`, `insert` | Writer | Marked before execution, even for zero rows or execution failure |
| `update`, `delete` | Writer | Marked after success only if rows affected > 0; zero rows never clear an existing mark |
| `unprepared` | Writer | Marked after success, including zero rows; no bindings accepted |
| Queries through a transaction | Its pinned writer | Same operation-specific rules |

Reads use the writer while this scope has an active transaction for the logical connection, when explicitly forced, or when `sticky` is enabled and records have been marked modified. Rollback does **not** clear modification state. Each HTTP request, console invocation and `Application::scope` starts fresh state. Connection clones and repeated lookups share state within that scope; different names and replaced/purged definitions do not. Inherited tasks share their parent's scope. Routing is chosen at execution, not when a handle or query is created.

Outside application context, reads conservatively use the writer. Enter `app.scope(...)` for replica routing. Shared pools never retain another request's sticky or forced-write flags.

Sticky bookkeeping is not proof that a failed or canceled write had no effect. An
`unprepared` batch outside a transaction can persist earlier statements before a later
statement fails, without reaching its success-only modification mark. If you catch a
write error and read to reconcile the outcome, explicitly force the writer with
`connection.use_write_connection_when_reading(true)`. Use a transaction for atomic
multi-statement work where the database supports it.

Force a single read onto the writer, including a locking read or a write that returns rows:

```rust
let row = connection.query("SELECT * FROM users WHERE id = $1 FOR UPDATE")
    .bind(42_i64).use_write_connection().select_one().await?;

let row = connection.query("INSERT INTO users (name) VALUES ($1) RETURNING id")
    .bind("Taylor").use_write_connection().select_one().await?;
connection.set_record_modification_state(true);
```

Use locking reads through a transaction for a lock that survives the query. A `select` terminal never marks modified, even for `RETURNING`; prefer the managed returning-write methods below, or explicitly set state when using native or select-based writes.

For a scope-wide override on that logical connection:

```rust
connection.use_write_connection_when_reading(true);
let users = connection.query("SELECT * FROM users").select().await?;
connection.use_write_connection_when_reading(false);
```

Passing `false` removes only the explicit override, not sticky state or an active transaction. `has_modified_records()` inspects the current state; `set_record_modification_state(false)` explicitly clears it. Setters require application context.

Multiple hosts are randomized lazily. The writer remembers its working host until reconnect; the reader remembers its host per scope. Acquisition can try another host on failure. SQL is not replayed after execution begins unless a non-streaming, non-transaction query explicitly opts into [lost-connection retry](#lost-connection-recovery). A configured but unavailable reader returns an error; it does not silently fall back to the writer. Getting a native pool does no physical acquisition and therefore performs no host failover.

`max_connections` is per host pool, per application process; capacity can reach that limit on each configured host. `acquire_timeout` bounds each host acquisition, not query execution or the complete failover loop. Concurrent `join!` reads can run on separate pooled connections. A read concurrent with a write has no read-after-write guarantee: await the write first for sticky routing.

These rules follow Laravel Classic's [read PDO selection](https://github.com/laravel/framework/blob/13.x/src/Illuminate/Database/Connection.php#L1309-L1337), [modification tracking](https://github.com/laravel/framework/blob/13.x/src/Illuminate/Database/Connection.php#L545-L655) and [host resolution](https://github.com/laravel/framework/blob/13.x/src/Illuminate/Database/Connectors/ConnectionFactory.php#L196-L260). Deliberate Rust and pooling differences are listed in [Coming From PHP Laravel](coming-from-laravel.md#differs-database).

## Raw queries

### Driver-neutral connections

Resolve a connection without knowing its configured driver:

```rust
use laravel::db;

let connection = db::connection()?; // Effective default, including scoped overrides.
let reporting = db::named("reporting")?;
let email = String::from("taylor@example.com");
let user = db::query!(connection,
    "SELECT id, email FROM users WHERE email = {email}"
).select_one().await?;
if let Some(user) = user {
    let id: i64 = user.try_get("id")?;
    let email: String = user.try_get("email")?;
}

// Omit the connection to resolve the effective default when constructing the query.
let user = db::query!("SELECT id, email FROM users WHERE email = {email}")
    .select_one().await?;
```

These return `AnyConnection`, `AnyQuery`, `AnyRow`, and `AnyQueryResult` from Omega,
not SQLx's `Any` backend. They dispatch to the existing concrete driver implementations:
there is no second registry, pool set or transaction state machine. Lookup selects the
driver from one captured definition and opens no physical connection. Queries retain
that identity even if the default or definition changes afterward. Routing remains
execution-time and scope-local.

Handlers and services can request `Inject<laravel::db::DatabaseManager>` and use
`database.connection()`, `database.named("reporting")` or `database.connect(config)`.
This also works outside application context through `app.resolve::<DatabaseManager>().await`.
Integrations should resolve at operation time to honor scoped defaults; a handle retained
at startup deliberately retains its original connection. Use `connection.driver()` to
choose dialect-specific SQL; the neutral interface does not translate SQL dialects.

The first pass supports `bool`, `i8`/`i16`/`i32`/`i64`, `u8`/`u16`/`u32`/`u64`/`usize`, `f32`/`f64`, `String`/`&str`,
`Vec<u8>`/byte slices, and nullable versions through `Option<T>`. Strings and bytes
may be borrowed while binding; the native encoder owns the resulting query arguments,
so callers may reuse, mutate or drop their originals before execution. SQL NULL retains
its parameter type. Row decoding uses owned strings/bytes and checked integer conversions,
not stringification or truncation. SQL NULL requires `Option<T>` on every driver.
MySQL supports the full `u64` range through unsigned parameters and columns. PostgreSQL
and SQLite bind unsigned values as signed 64-bit integers, rejecting values above
`i64::MAX` before acquiring a connection. Decoding into an unsigned type rejects negative
values or values exceeding that type's range. Byte collections still bind as binary, not JSON.
Booleans and floats retain native decoding rules. Jiff dates/times and exact decimals
are supported as described below, along with JSON, supported collections and UUIDs/ULIDs.
`{...values}` expands collections into individual parameters for `IN` clauses.
Native PostgreSQL arrays and custom neutral codecs remain outside this interface.

Rows retain the native row and decode only the requested column, so an unsupported sibling
column does not make the fetch fail. `try_get` accepts a name or zero-based `usize`; `len`
and `column_names` inspect metadata. `scalar` preserves the distinction between no row
(`None`) and SQL NULL (`Some(None)` with an optional decoding type).

To map rows directly into structs, derive `db::FromRow` and use `select_as` or
`select_one_as` on a driver-neutral query:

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

Fields map by column name, not position; SQL aliases work too. Extra columns are
ignored. Missing columns, incompatible values and integer overflow return errors.
`Option<T>` accepts SQL NULL, not a missing column. Fields use the same codecs as
`try_get`, including exact decimals, Jiff types, JSON and enums. No Serde derives are
required for the row struct.

Use `#[db(json)]` to deserialize a JSON column directly into a field without a
`db::Json` wrapper:

```rust
#[derive(db::FromRow)]
struct User {
    id: i64,
    #[db(json)]
    roles: Vec<String>,
}

let users = db::query!("SELECT id, roles FROM users").select_as::<User>().await?;
```

The field type must implement `serde::de::DeserializeOwned`; nested structs derive
`serde::Deserialize`. Renaming composes with JSON decoding:
`#[db(rename = "permissions", json)]`. Invalid JSON or a mismatched shape returns a
decoding error. Like SQLx's `#[sqlx(json)]`, this expects a non-NULL SQL column:
an `Option<T>` field accepts the JSON value `null`, not SQL NULL. For a nullable SQL
column, use `#[db(json(nullable))]` on an `Option<T>` field:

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

SQL NULL becomes `None`; non-NULL JSON is decoded as `T` and wrapped in `Some`.
For `Preferences` above, JSON `null` or an invalid object returns an error. Missing
columns still fail. This also composes with `rename`; use an explicit `Option<T>`
field rather than a type alias for the option.

These methods preserve managed read routing, bindings and transaction behavior.
`cursor_as::<User>()` streams mapped rows and ends on the first query or mapping error.
For custom mapping, implement `db::FromRow::from_row(&db::AnyRow)` yourself; it also
works for a single row returned by `insert_returning()`. This is an owned row mapping
interface, not an ORM. Native SQLx `query_as` uses SQLx's separate `FromRow` trait.

`statement`/`insert` return native-backed completion metadata. `rows_affected()` returns
the native count; `last_insert_id()?` returns `Option<i64>`. PostgreSQL returns `None`
(use `RETURNING`); MySQL returns `None` for its zero/no-generated-ID sentinel and rejects
IDs exceeding `i64::MAX`; SQLite preserves native last-insert-rowid semantics, so only
rely on it for insert results. Matching the result enum gives full native metadata.

For inserts that return values, both typed and neutral connection/transaction queries offer:

```rust
let name = "Taylor";
let id: Option<i64> = db::query!("INSERT INTO users (name) VALUES ({name}) RETURNING id")
    .insert_returning_id().await?;
let user = db::query!("INSERT INTO users (name) VALUES ({name}) RETURNING id, name")
    .insert_returning().await?;
```

Both operations use the writer and mark modification state before execution, exactly like
`insert()`, including failed and zero-row inserts. No manual writer forcing or sticky-read
bookkeeping is needed. `insert_returning()` returns the first row as `Option<Row>`;
decode UUIDs, timestamps or other returned columns normally. `insert_returning_id()` returns
the first integer ID as `Option<i64>`, widening PostgreSQL SMALLINT/INTEGER/BIGINT without
truncation. It rejects NULL, noninteger and multiple-column results. Decode errors occur
**after** the insert executes; use a transaction if the insert must roll back on decoding failure.

Supply `RETURNING` explicitly on PostgreSQL and SQLite. MySQL's `insert_returning_id()`
instead uses native auto-increment metadata with ordinary INSERT SQL **without `RETURNING`**;
it returns `None` for the no-generated-ID sentinel and rejects IDs above `i64::MAX`.
`insert_returning()` requires backend support for returning rows (standard MySQL has none;
MariaDB supports INSERT RETURNING). SQL is never rewritten or schema-inferred.
These two helpers return only the first row/ID; use the all-row methods below for bulk inserts. MySQL upserts,
ignored inserts and explicit IDs retain native metadata semantics; they are not portable
primary-key lookup mechanisms. SQLite uses returned rows here, not potentially stale rowid
metadata. `ON CONFLICT DO NOTHING RETURNING id` therefore returns `None` when no row is inserted.

### Typed and bulk returning writes

Driver-neutral queries map returned rows through the same `db::FromRow` derive as
`select_as`, including renamed, JSON and nullable fields:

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

The first-row methods return `Option<T>`; the all-row methods return `Vec<T>`.
Without `_as`, the same methods return native/neutral rows and work on both typed
and neutral connections and transactions. No rows means `None` or an empty vector.
First-row methods consume the complete execution but retain only one returned row;
they do not limit how many records the SQL changes. Returned order is database-defined.

Every operation uses the writer. Insert bookkeeping marks before execution; updates
and deletes mark after success when native affected-row metadata is positive, even
if the SQL returns no rows. Mapping happens after execution and bookkeeping; a mapping
error does **not** undo the write. Use a transaction helper and propagate the error
when decoding failure must roll back the operation.

Supply the SQL explicitly: PostgreSQL and SQLite support INSERT/UPDATE/DELETE
RETURNING. MariaDB supports INSERT/DELETE RETURNING on suitable versions, but not
UPDATE RETURNING; standard MySQL does not support these RETURNING clauses. Unsupported
syntax produces a database error—there is no emulated follow-up SELECT or SQL rewriting.
Without a returning clause, the write still executes but there may be no rows to map.
These methods do not change `insert_returning_id()`'s MySQL auto-increment behavior.

Neutral queries support the same writer overrides, explicit lost-connection replay,
result sets, `cursor` and sequential `each`. Neutral transactions support `begin`,
savepoints, `scope`, commit/rollback callbacks and the existing transaction helpers/retries.
Pass the transaction explicitly to the macro: **a connection-free query never implicitly
joins an active transaction**, and may wait for a pool lease if the transaction holds the only one.

### JSON, collections and identifiers

On neutral queries, `{roles}` binds a supported vector, slice or serializable array as
one JSON parameter; `{...roles}` expands individual bound parameters for an `IN` clause.
Neither form interpolates values into SQL. Byte vectors/slices/arrays remain binary;
use `db::Json(bytes)` to explicitly store them as JSON instead.

Custom serializable types opt into direct binding with `#[derive(db::Json)]`:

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

The derive supports generic types and borrowed fields. Ordinary JSON collection elements
include strings, numbers, booleans, JSON values, UUIDs/ULIDs and JSON-derived types;
nested serializable collections and optional elements work too. `JsonElement` marks
elements for automatic collection conversion, excluding `u8` to preserve binary buffers.
For any other serializable value, use `db::Json(value)` or `db::Value::json(&value)`;
the wrapper also works with typed SQLx queries. Automatic conversions belong to the
neutral API; typed connections retain SQLx's native codec requirements.

JSON uses native PostgreSQL JSON/JSONB and MySQL JSON encoding, and JSON text on SQLite;
text columns can also store JSON where accepted by the backend. This does not add native
PostgreSQL array support. `serde_json::Value::Null` or `db::Json(None::<i64>)` is JSON null;
`None::<db::Json<i64>>` is SQL NULL. Decode SQL NULL as `Option<T>`; JSON null remains a
present JSON value. Invalid JSON and incompatible column types return decoding errors.
Serialization occurs at binding, so originals remain reusable. Serialization errors are
retained and returned on execution before acquiring a database connection.

Use the types directly from their crates; add `uuid = "1"` and/or `ulid = "1"`
to your application's dependencies. Enable their `serde` features if your DTOs
serialize or deserialize identifiers, and UUID generation features such as `v4`
if needed. There are no identifier re-exports in `db`.

`uuid::Uuid` binds as native UUID on PostgreSQL and canonical text on MySQL/SQLite.
`ulid::Ulid` binds as canonical text everywhere. Both support borrowing, `Option`,
field captures and list expansion, and `row.try_get::<uuid::Uuid>("id")` /
`row.try_get::<ulid::Ulid>("id")` decode them. UUID decoding accepts native PostgreSQL
UUID or textual UUID columns; binary UUID layouts require typed/native access.

### Enums and IP addresses

Fieldless enums opt into scalar text binding and decoding with `#[derive(db::Enum)]`:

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

This stores `enabled`, not JSON `"enabled"`. Serde owns the mapping in both directions,
including renames, aliases and any deliberately configured deserialization fallback.
Unknown strings otherwise fail decoding. The derive requires `Serialize` and owned
`Deserialize`; numeric discriminants are not implicitly stored. Associated-data variants
are rejected at compilation. Tagged, untagged or custom serialization must produce a
string, otherwise execution returns an encoding error before acquiring a connection.
Use `db::Json` for structured enum representations instead; do not derive both on one type.

`std::net::IpAddr`, `Ipv4Addr` and `Ipv6Addr` bind as canonical address text and decode
from text. Invalid addresses and address-family mismatches return decoding errors.
Use TEXT/VARCHAR columns; native PostgreSQL `inet`/`cidr` codecs are not included.
An explicit `CAST({ip} AS inet)` can write an `inet` column; select `ip::text` to decode
a host address, removing any subnet suffix explicitly if your schema stores networks.

Both enums and IPs work directly in validated DTO fields, borrowed bindings, nullable
`Option<T>` values and scalar `{...values}` expansions. Collections without `...` use JSON,
as with other supported collection elements. These conversions belong to driver-neutral
connections and transactions; typed SQLx queries retain their native codec requirements.

### Dates, timestamps and decimals

Use the framework's existing `laravel::time` (Jiff) types and `laravel::numeric::Decimal`:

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

Binding encodes Rust values into database parameters; **row decoding** does the reverse:
`try_get::<Date>("birthday")` converts that returned column to a Rust date. Incompatible,
invalid or out-of-range values return errors; SQL NULL requires `Option<T>`.
Owned, borrowed and optional values work with ordinary bindings and captured macros,
including transaction queries and list expansion.

| Rust value | Meaning | PostgreSQL | MySQL | SQLite |
| --- | --- | --- | --- | --- |
| `time::civil::Date` | Calendar date | `DATE` | `DATE` | Date text |
| `time::civil::Time` | Time of day, not a duration | `TIME` | `TIME` (time-of-day subset) | Time text |
| `time::civil::DateTime` | Local date-time, no timezone | `TIMESTAMP` | `DATETIME` | Date-time text |
| `time::Timestamp` | An instant, normalized to UTC | `TIMESTAMPTZ` | `TIMESTAMP`, or UTC-valued `DATETIME` | RFC 3339 text |
| `numeric::Decimal` | Arbitrary-precision decimal (`BigDecimal`) | `NUMERIC` / `DECIMAL` | `DECIMAL` | **TEXT-affinity column** |

Jiff remains the public temporal interface; SQLx's chrono codecs are an internal bridge.
Timestamps preserve the instant, not its original display timezone. MySQL instant encoding
and decoding require a UTC session: SQLx sets `time_zone = '+00:00'` by default. Do not
override that with typed options or session SQL when using `Timestamp`; interpreting a
`DATETIME` as a timestamp explicitly assumes its fields are UTC. Native server ranges
still apply, including MySQL's restricted TIMESTAMP range and pre-epoch parameter rejection.

PostgreSQL and MySQL codecs truncate sub-microsecond precision; choose fractional column
precision explicitly (for example, `DATETIME(6)`). PostgreSQL truncates signed durations
relative to its 2000 epoch, including before that epoch. SQLite's text codec preserves
nanoseconds; its native decoder also accepts integer Unix seconds and real Julian days,
though REAL representations are approximate. Unsupported infinity, out-of-range dates,
leap-second times and PostgreSQL `24:00:00` return decoding errors rather than wrapping.

Decimals never pass through a float. Parse them from text rather than constructing them
from approximate floating-point values. Database precision/scale limits still apply and
the server can round to a column's declared scale. Decimal numeric value is preserved
within those limits; PostgreSQL may normalize display scale/trailing zeroes.

Validated request structs can use `numeric::Decimal` directly. It is a re-export of
BigDecimal available even without database features, not a persistence-specific wrapper:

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

`Valid<NewPayment>` accepts form strings, quoted JSON decimals, and JSON numbers without
first rounding through `f64`. JSON preserves the written decimal digits, so both `12.00`
and `"12.00"` pass `decimal(2)`. Bind fields directly with `{input.amount}` and
`{input.quantity}`; `None` binds SQL NULL. Decimal responses serialize as strings to avoid
losing precision in JavaScript clients. A client that constructs its amount with floating-point
arithmetic can already have lost precision before sending it; quoted decimal strings remain
the safest wire representation.

Exact numeric input is supported by Omega's request decoder for ordinary Decimal fields,
including optional fields, collections and nested structs. Serde's `untagged` enums and
`flatten` can buffer numbers before the Decimal decoder sees them; use quoted decimal
strings in those structures. Direct `serde_json` deserialization uses BigDecimal's own
decoder, which can convert JSON numbers through floating point; use strings there too.

SQLite has no native exact decimal arithmetic: **do not use NUMERIC/DECIMAL affinity**
for this storage, since SQLite can convert bound text into a lossy REAL. Neutral decimal
decoding requires TEXT and rejects REAL/INTEGER instead of pretending their precision
can be recovered. TEXT ordering is lexical, not numeric; do arithmetic in Rust or use a
database with native decimals. Native SQLx SQLite access uses `sqlx::types::Text<Decimal>`.

### Typed access

Typed lookups now use `db::connection_for::<Postgres>()` and
`db::named_for::<Postgres>("reporting")`. The manager equivalents are `connection_for`,
`named_for` and `connect_for`; this replaces the earlier generic lookup names.
Recover a typed handle without allocating new pools:

```rust
let connection = db::connection()?;
let postgres = connection.typed::<Postgres>()?; // Errors on a driver mismatch.
let pool = postgres.pool().await?; // Native SQLx escape hatch.
```

Both handles share identity, lifecycle, diagnostics and scoped routing state. Matching
the public connection/query/row/result/transaction enums also exposes their native typed
variants. Native SQLx operations still bypass Omega's managed bookkeeping.

### Captured bindings

`db::query!` accepts a typed or neutral connection/transaction and a SQL literal, or
just a literal to resolve the effective default. The connection-free form uses `?`
for lookup errors and therefore requires a fallible surrounding context. Captured variables
are borrowed, encoded as parameters, and never inserted into the SQL text:

```rust
let connection = db::named("reporting")?;
let email = String::from("taylor@example.com");
let roles = vec!["admin", "editor"];

let users = db::query!(connection,
    "SELECT * FROM users WHERE email = {email} AND role IN ({...roles})"
).select().await?;

let mut transaction = connection.begin().await?;
let active = true;
db::query!(transaction,
    "UPDATE users SET active = {active} WHERE email = {email}"
).update().await?;
transaction.commit().await?;
```

The connection expression is evaluated once without consuming an existing handle.
Transactions are mutably borrowed until the query is consumed or dropped, then can
be used again. Values and collections remain usable afterward. Lists use `.iter()`,
supporting vectors, arrays and slices; each item gets its own parameter. Repeated
captures are bound separately. Placeholder numbering spans both scalar and list
captures: PostgreSQL uses `$1`, `$2`, etc.; MySQL and SQLite use `?`.

#### Bulk row expansion

`{...users(name, email)}` expands a collection into comma-separated, parenthesized rows.
Each field gets its own bound parameter; no values become SQL text:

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

This creates one INSERT statement for any nonempty collection length. Keep the SQL column
list explicit and put the row expansion directly after `VALUES`, without another pair of
parentheses. Rows use `.iter()`, so vectors, slices and arrays remain usable afterward.
Nested fields work (`{...users(profile.email, status)}`), as do tuple fields
(`{...pairs(0, 1)}`) and collections on a field (`{...batch.users(name, email)}`).
Scalar captures and multiple expansions share one parameter sequence. Fields use the
receiver's usual codecs, including neutral enum/IP/JSON/temporal/decimal/nullable support;
typed receivers still require SQLx-native codecs. Pass a transaction explicitly to keep
the insert in that transaction. No schema inference, generated-ID collection or automatic
chunking is performed; affected-row counts and metadata retain normal `insert()` behavior.
Chunk large collections explicitly to respect backend parameter and statement-size limits,
using a transaction when all chunks must commit together.

An empty list returns a binding error on execution, including for `NOT IN`, without
executing the statement. Empty row expansions also fail before acquiring a connection.
The old `{values*}` syntax is no longer accepted; use `{...values}` instead.
Database parameter limits still apply. The returned query
supports the same writer overrides, diagnostics, retries, cursors and `each` as
ordinary queries; binding values remain redacted.

Variables and field paths are accepted: `{email}`, `{user.id}`, `{user.profile.email}`
and `{...user.roles}` (tuple fields such as `{pair.0}` also work). Fields are borrowed,
not moved, so `user` remains usable. Method calls, indexing, arithmetic, SQL identifiers
and SQL fragments are not accepted. Place captures outside SQL quotes and comments. Escape
literal braces as `{{` and `}}`, including in JSON literals and comments. There is no
compile-time schema validation. Manual `?` and `$1` parameters cannot be mixed with
captures. The lexer conservatively recognizes backslash escapes, bracket-quoted
identifiers and `#` comments across drivers; use ordinary `query().bind()` for
dialect-specific constructs such as PostgreSQL `?`/`#` operators or array subscripts
containing captures.

### Explicit bindings

Select the backend explicitly so SQLx's native value and row types remain available:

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

Use `db::named_for::<Sqlite>("reporting")` for a specific connection, or `Postgres` / `MySql` for other drivers. These helpers work inside requests, console commands and `Application::scope`. Outside application context, use `app.resolve::<DatabaseManager>().await` and call `connection_for` or `named_for` on the manager for a typed handle.

Handlers and other injectable callbacks can request `Inject<laravel::db::DatabaseManager>` and call `database.named_for::<Postgres>("reporting")` or `database.connection_for::<Postgres>()`. The manager is registered automatically with database support. These typed lookups return driver-specific connection handles.

Values are parameter bindings, not SQL interpolation. SQLite and MySQL use `?`; PostgreSQL uses `$1`, `$2`, etc. SQL is not translated between dialects, and identifiers cannot be bound as values.

SQLx 0.9 accepts SQL literals directly. Dynamically constructed SQL must be explicitly wrapped in `sqlx::AssertSqlSafe(...)` after auditing it for injection vulnerabilities; Omega preserves that boundary rather than automatically bypassing it.

Prepared queries retain SQLx's native statement caching. Keep parameter types stable
for the same SQL text on a connection, particularly on PostgreSQL: reusing a cached
statement with different parameter encoding types can produce a server error. Nullable
bindings preserve their type rather than substituting an untyped NULL.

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

`select` returns native rows; `select_one` returns an optional row. `update` and `delete` return affected row counts. `insert`, `statement` and `unprepared` return the native SQLx query result. For PostgreSQL generated IDs, use `INSERT ... RETURNING id` with `insert_returning_id()`, or `insert_returning()` for multiple returned columns.

### Scalars, streaming and multiple results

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

`scalar` reads the first row and requires exactly one column. No row returns `None`; SQL NULL requires an optional decoding type and returns `Some(None)`. A cursor begins on first poll, pins its lease until completion/drop, and restores its creating application context and tracing span while polled. Transaction cursors borrow their transaction. Cursors never replay after a lost connection, including before the first row.

`each` consumes that same row stream and awaits a callback for each row, sequentially, without collecting the complete result. The callback returns `laravel::Result<()>`, so ordinary `Ok(())` suffices. An empty result invokes no callbacks; the first query or callback error stops iteration. Completion, error and cancellation release the cursor's lease. The connection remains checked out while callbacks await, so avoid slow external work when pool capacity matters. Transaction queries support `each` too; they keep using the transaction's owned connection. Use `cursor` directly when you need an early `break` or stream transformations. No `futures_util` import is needed for `each`; row decoding still uses `laravel::db::sqlx::Row`.

Result sets retain every native completion group, including empty sets, affected-only groups and MySQL procedure trailing OK metadata. Use `unprepared_result_sets` for unbound batches where the driver supports them. Both are **read** operations: force the writer and explicitly mark modification state for side-effecting calls. SQLx and each server determine which statements permit multiple result sets.

### Metadata, errors and escaping

`connection.driver_name()` and `configuration()` inspect the handle without connecting; `server_version().await` acquires the writer. Errors carry `QueryInfo` context with connection, SQL template and binding metadata while remaining matchable with `error.is::<sqlx::Error>()`. `db::is_unique_violation(&error)` and `db::is_lost_connection(&error)` inspect native codes, not message substrings.

Prefer bindings. When SQL cannot accept a parameter, `connection.escape(value)` returns a driver-specific `SqlStr` without acquisition. It supports null, booleans, numbers, Unicode text and binary bytes; rejects text NUL and nonfinite floats; and escapes values, **not identifiers**. MySQL text uses a UTF-8 hex expression independent of SQL modes; PostgreSQL explicitly escapes backslashes independent of `standard_conforming_strings`.

## Query diagnostics

```rust
manager.listen(|query| {
    tracing::debug!(connection = %query.connection, sql = %query.sql, elapsed = ?query.elapsed);
});
manager.before_executing(|query| {
    // Return an error to prevent acquisition and execution.
    Ok(())
});
```

Hooks can be installed on the manager or a logical connection. They are synchronous, execute outside framework locks, and can reenter framework APIs. Listeners observe successful managed queries with per-query execution time excluding acquisition; cursor timing ends at its first row or empty completion. Omega does not retain query history or accumulate query durations. Applications and developer tooling can collect observations through listeners or forward them to `tracing`.

Bindings disclose their Rust type but redact values by default. `.bind_visible(value)` explicitly opts into a Debug representation. SQL templates are never automatically interpolated with binding values. Literal SQL and backend error messages can independently contain secrets; account for this in application logging/reporting.

## Lost-connection recovery

```rust
let count = connection.query("SELECT COUNT(*) FROM users")
    .retry_on_lost_connection().scalar::<i64>().await?;
```

The opt-in replays a complete query **once** after a classified connection loss, retiring its logical connection's pools and reacquiring lazily. Only use this for idempotent operations: even a SELECT can invoke side-effecting functions. Arguments are cloned only when requested. Transactions and cursors never replay queries; ambiguous commit outcomes are never retried. Root `BEGIN` may reconnect and retry once before the body executes. This deliberately differs from Laravel Classic's unrestricted lost-connection query replay, which can duplicate writes whose result was lost.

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

For an ad-hoc definition without registering a name, use `manager.connect_for::<Sqlite>(ConnectionConfig::new(...))`. Retain that handle to reuse its pools.

| Lifecycle operation | Contract |
| --- | --- |
| `add_connection(name, config)` | Replace the definition for future lookups. Old handles keep their identity, config and pools. |
| `manager.disconnect(name)` / `connection.disconnect()` | Retire both pools immediately. All clones of that logical handle acquire fresh pools lazily next time. Existing checked-out transactions may finish; native pool clones are closed. |
| `manager.reconnect(name)` | Refresh both pools lazily on the existing identity; errors for an undefined name. |
| `manager.purge(name)` | Retain the definition but give future lookups a new identity and fresh pools. Old handles and transactions stay valid. |
| `manager.remove_connection(name)` | Remove the definition from future lookups. Old handles and transactions stay valid. |
| `connection.close().await` | Retire both pools without initializing them and wait for checked-out connections. All clones remain closed until disconnect/reconnect refreshes them. |
| `manager.shutdown().await` | Permanently close all initialized pools owned by this manager and wait for checked-out connections. No handle can reopen them, including after disconnect/reconnect. Unused definitions stay unopened. |

Disconnect/reconnect preserve scope-local modification and forced-read state; replacement/purge start a new identity with fresh state. These lifecycle methods affect shared application pools, so do not use them as per-request cleanup. Do not await `close` while holding a transaction or lease from the same connection: it waits for you to release it.

Application serving closes database pools after requests and admitted background work
finish, within the existing shutdown grace period. At the deadline, unfinished work is
cut off and pools stop accepting acquisitions, with up to one additional second to
finish closing. `Application::run` also closes initialized pools when a console command
ends, after its background work finishes or is cut off at the same deadline; nested and
test command invocations do not shut down the reusable application.

Shutdown includes reader and writer pools, ad-hoc connections, removed or replaced
definitions and native pool clones. Initialized pools remain tracked until retired and
drained or the manager's lifecycle ends, even if their logical handles are dropped.
There is no automatic tenant-pool eviction. Use disconnect/close to retire pools you
no longer need rather than generating unbounded one-off connection definitions.

If you own the server/runtime, call `manager.shutdown()` after draining your work and
bound the wait with your deadline. Closure begins when called, even if the returned
future is dropped; checked-out transactions can still finish. SQLx cannot revoke a
native lease held by your code, so release leases before awaiting shutdown. A raw
connection detached from a pool is caller-owned and must be closed separately.

`manager.set_default_connection(name)` changes the application-wide default. For request-specific tenancy, select an explicit name or use a scoped override instead; do not change the global default per request:

```rust
db::using_connection("tenant_42", async {
    let tenant = db::connection_for::<Sqlite>()?;
    tenant.query("SELECT 1").select().await?;
    Ok::<_, laravel::Error>(())
}).await?;
```

`manager.using_connection(name, future)` works without global application context too. Nested, canceled, panicked and concurrently joined overrides restore/isolate automatically. Captured contexts and framework-spawned tasks inherit; raw Tokio tasks do not. `default_connection`, sorted `connection_names`, `configuration(name)`, `supported_drivers` and `available_drivers` provide management/introspection without acquisition. Supported drivers are the framework's built-ins; available drivers reflect Cargo features. There is no automatic tenant-pool eviction in this pass.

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

The boxed future allows the closure to borrow the transaction across awaits and works in `Send` HTTP handlers. The closure can return a value. `transaction` makes one attempt; use `transaction_with_attempts` to opt into retries.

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

Explicit `rollback().await` awaits rollback on a usable connection; dropping an unfinished transaction or canceling a closure queues rollback through SQLx. If a prior lifecycle interruption or lost connection has made the outcome uncertain, explicit rollback instead discards the transaction without dispatching callbacks or confirming server-side rollback. A confirmed server rollback, such as an InnoDB deadlock, still permits rollback callbacks. Inner commit releases a savepoint; only outer commit makes data durable. Rolling back a transaction or savepoint does not clear the scope's sticky modification state.

`transaction.level()` returns its physical nesting level. `manager.before_starting_transaction` and the connection equivalent install synchronous guards receiving the connection name and current level before each begin/savepoint.

If `BEGIN`, savepoint creation, commit or rollback is interrupted, the server may have accepted it before the driver recorded its depth. Omega discards a canceled root lifecycle command's physical connection. A canceled or failed savepoint lifecycle command invalidates the whole parent transaction: further managed queries, savepoints and commit fail, callbacks are discarded, and the root lease is closed rather than reused. Discard that transaction and start a new operation instead of continuing after a timeout.

**Participating queries must use `transaction.query(...)`.** Queries through `connection.query(...)` run on a separate pooled connection, not the active transaction; reads still route to the writer while a transaction is active in their scope. With a pool limit of one, those separate queries wait for the transaction's lease and can time out. There are no ambient or cross-connection transactions, and unrelated concurrent tasks cannot accidentally join a transaction.

### Retrying concurrency failures

```rust
connection.transaction_with_attempts(3, |tx| Box::pin(async move {
    tx.query("UPDATE accounts SET balance = balance + 1 WHERE id = ?")
        .bind(42_i64).update().await?;
    Ok(())
})).await?;
```

The number counts **total attempts**, including the first, and must be positive. The closure is `FnMut`: each attempt produces a new future. Owned captured values used by every attempt must be cloned inside that factory, before `Box::pin`. Only the outermost callback context may opt into more than one attempt; retry the whole operation rather than an inner savepoint. Independent concurrent root transactions may each retry.

Retries cover PostgreSQL serialization failures/deadlocks (`40001`, `40P01`), MySQL/MariaDB deadlocks and lock wait timeouts (`1213`, `1205`), and SQLite's `BUSY` and `LOCKED` families, including extended codes surfaced by the driver. SQLx can wait internally on SQLite unlock-notify instead of surfacing a lock error. Constraint failures, ordinary application errors and lost connections are not concurrency retries. Root begin may reconnect once on connection loss; other begin failures return directly. There is no retry backoff.

Each failed attempt rolls back or discards an invalidated lease, discards its callbacks, and begins a new transaction. Commit-time concurrency failures may also retry the closure; a confirmed commit with a callback failure never does. InnoDB deadlocks invalidate the entire physical transaction, including its savepoints: Omega preserves the original deadlock, skips stale savepoint rollback commands and discards that lease. Further Omega queries and commit reject an invalidated transaction, even if application code caught the original query error.

PostgreSQL statement errors abort the current transaction scope. Even if application code catches the error, Omega rejects further queries, savepoints and commit instead of treating PostgreSQL's implicit rollback at `COMMIT` as success. Roll back the failed scope; rolling back a failed savepoint leaves the outer transaction usable.

Keep non-database side effects out of a retryable body, or make them idempotent. Register follow-up work with `after_commit`. Do not catch a database deadlock and continue the body. Database-managed implicit commits, such as MySQL DDL, break transaction guarantees; run schema changes outside these transactions.

### After-commit work from business logic

`db::after_commit` uses the task's active **callback context**, not a process-wide transaction stack. Deep business logic can register work without receiving a transaction:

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

With no active callback context, the closure executes immediately and is awaited. Transaction helpers install the context automatically. Manual transactions do not silently become ambient: use `tx.after_commit(...)` directly, or `tx.scope` around business logic that calls the global helper:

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

Use `savepoint.scope(...)` similarly for global registrations belonging to a savepoint. Callbacks registered directly on a savepoint belong to it without a scope. Successful children wait for their outermost callback ancestor; rollback of any ancestor discards that branch, including already-released grandchildren. Successful sibling branches remain intact. Child callbacks run before their parent's, with FIFO order within each frame, matching Laravel Classic's sequential nesting behavior.

Callbacks run after confirmed SQL commit and after releasing the writer lease and active routing guard. They keep the registering application context, but not its transaction context: a callback can reenter `db::after_commit`, start a new transaction or resolve services. Callbacks are owned, `Send` and `'static`; capture values rather than borrowing request or transaction state. The first callback error stops the drain and returns `AfterCommitError`; committed data remains committed. A callback panic also unwinds after commit. Cancellation after commit can skip remaining callbacks. Do not retry database work to recover deferred work.

`task::spawn`, `task::spawn_blocking` and explicitly captured `Context` scopes inherit the callback frame. Raw `tokio::spawn` does not. **Await transaction-dependent spawned work before returning from the transaction.** A released inherited frame forwards new registrations to its pending parent. After final commit, registrations run immediately; an aborted frame rejects them. A child transaction still pending when its parent finishes loses its callbacks; committing that child later reports `AfterCommitError` after its own SQL commit. An independent connection inside a callback scope is not a distributed transaction: its data may commit before the parent and cannot be undone by the parent's rollback.

To hold an event's listeners until commit, mark the event type with [`#[after_commit]`](events.md#dispatching-events-after-commit), or individual listeners with `#[listener(after_commit)]`, instead of wrapping each dispatch in `after_commit`.

After-commit callbacks are in-memory coordination, not durable delivery. Use a future transactional outbox/queue for reliable delivery across process failure.

### After-rollback work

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

Global registration uses the same owned callback context as `after_commit`, and is a no-op without an active transaction. Direct `tx.after_rollback(callback)?` registration is synchronous. Awaited rollback drains deepest children first and FIFO within each frame. Savepoint release retains rollback callbacks until the callback ancestor finishes; partial rollback runs only that branch. Successful root commit discards them. Failed retry attempts await rollback callbacks; failed-attempt commit callbacks are discarded.

Known commit SQL failures roll back and drain rollback work before returning the error. Attempting to commit a known-aborted PostgreSQL scope also awaits rollback and its callbacks. A deferred rollback failure returns `AfterRollbackError`, distinct from the original SQL failure and never a reason to retry database work. Lost/unknown commit outcomes, dropped transactions and cancellation discard callbacks: async work cannot safely be awaited from Rust Drop. After-rollback is not a durable compensation mechanism or proof that a separately committed connection was undone.

### Live-driver regression tests

Opt-in tests exercise PostgreSQL commit failures, savepoint recovery and interrupted lifecycle acknowledgment, lost-connection policies, driver/session/literal behavior, MariaDB stored-procedure result groups and a real InnoDB deadlock. Set `OMEGA_TEST_POSTGRES_URL` and `OMEGA_TEST_MYSQL_URL` to **dedicated disposable databases**, then run:

```sh
cargo test --all-features --test integration database -- --include-ignored
```

These tests create and replace `omega_*` tables, functions and procedures. Cancellation tests use a local protocol proxy and require a PostgreSQL endpoint accepting non-TLS TCP connections. Never point these tests at application or production databases. Ordinary database tests require no external server.

## Native SQLx access

`connection.pool().await?` returns a cheap clone of the writer `Pool<DB>`; `read_pool().await?` returns the pool selected by the current scope's read policy. Both remain physically lazy. Native queries use `&pool`, and `connection.acquire().await?` checks out a writer connection. Transactions expose their native physical connection through `&mut *transaction`.

Native access supports SQLx's `query_as`, streaming, `raw_sql` and backend-specific operations, but bypasses Omega's modification tracking, diagnostics, replay policy and acquisition failover. Call `set_record_modification_state(true)` after a native write when sticky routing is needed.

Native queries also bypass transaction failure tracking. Propagate their errors out of the transaction helper; do not swallow native database errors and continue. SQL transaction-control statements, including through `query`, and native `Connection::begin` on `&mut *tx` bypass Omega's callback ownership: use Omega transactions/savepoints whenever after-commit behavior is required.

Compile-time query macros are not required; applications choosing them must enable SQLx's macros feature and manage their schema/offline metadata themselves. Migration execution is not yet integrated. Application-owned pools participate in framework shutdown as described above; independently created SQLx pools remain your responsibility.
