# Cache

- [Introduction](#introduction)
- [Configuration](#configuration)
    - [Drivers](#drivers)
    - [The Database Cache Table](#the-database-cache-table)
- [Using the Cache](#using-the-cache)
    - [Retrieving Items](#retrieving-items)
    - [Storing Items](#storing-items)
    - [Counters](#counters)
    - [Retrieve and Store](#retrieve-and-store)
    - [Removing Items](#removing-items)
- [Values and Expiration](#values-and-expiration)
- [Stores of Your Own](#stores-of-your-own)
- [Clearing the Cache](#clearing-the-cache)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

Some work is too slow or expensive to repeat for every request: a report that takes seconds to compute, or an API response you're rate-limited on. The cache keeps the result, so later requests can read it quickly.

Laravel Omega's cache has any number of named **stores**. Each uses a driver, such as `memory` or `database`, and the `laravel::cache` helpers use the default one:

```rust
use std::time::Duration;

use laravel::cache;

let user: Option<User> = cache::get("user:42").await?;

cache::put("user:42", &user, Duration::from_secs(300)).await?;
```

<a name="configuration"></a>
## Configuration

`config.cache` names the default store, the key prefix, and the store definitions. Without a config file of your own, it reads these variables:

| Field | Variable | Default |
| --- | --- | --- |
| `default` | `CACHE_STORE` | `memory` |
| `prefix` | `CACHE_PREFIX` | the app's name, as `my_app_cache_` |
| `stores["database"]` connection | `DB_CACHE_CONNECTION` | the default database connection |
| `stores["database"]` table | `DB_CACHE_TABLE` | `cache` |

The default configuration defines a `memory`, a `database` and a `null` store. Like [database connections](database.md#configuration), a store's name is yours to choose, and several stores can use the same driver with different settings. Define them in a config file, such as `src/config/cache.rs`:

```rust
use laravel::config::Env;
use laravel::config::cache::{Cache, DatabaseStore, StoreConfig};

pub fn config(env: &Env) -> Cache {
    let mut cache = Cache::from_env(env);

    cache.add_store("memory", StoreConfig::Memory);
    cache.add_store("database", DatabaseStore::from_env(env));
    cache.add_store("null", StoreConfig::Null);

    cache.add_store("reports", DatabaseStore::new().connection("reporting").table("report_cache"));

    cache
}
```

`DatabaseStore::new()` uses the default database connection and the `cache` table; `connection` and `table` change them. `DatabaseStore::from_env(env)` does the same with `DB_CACHE_CONNECTION` and `DB_CACHE_TABLE`, when they're set. `add_store` replaces any store with the same name.

Assign it in `src/config/mod.rs` with `config.cache = cache::config(env)`. The prefix applies to every store; it keeps applications that share a store from reading each other's keys. A store's name is not part of its keys, so two stores sharing a table share their values.

Stores are created when they're first used, and they open their backend, such as a database connection, only when a value is read or written. A cache database that's unreachable never stops the application from booting, or a command like `route:list` from running.

<a name="drivers"></a>
### Drivers

| Driver | Keeps values |
| --- | --- |
| `memory` | In the application's memory, for as long as the application runs. Each application has its own, so tests never share values, and processes don't share them either. Expired values are removed as they're read, and swept as values are written. |
| `database` | In a table, through a [database connection](database.md). Every process and server using the table shares it. |
| `null` | Nowhere: every read misses, `add` stores nothing and `remember` always runs its callback. Use it to turn caching off with `cache.default = String::from("null")` in your config file: `CACHE_STORE=null` means the variable isn't set, as `null` does for every variable. |

The `memory` store is the default because it needs no setup. An application server is one long-running process, so it caches across requests; use the `database` store when several processes or servers should share values.

<a name="the-database-cache-table"></a>
### The Database Cache Table

The `database` driver needs a table, which Laravel Omega doesn't create for you. Create it with the schema for your database, using your table name if you changed `DB_CACHE_TABLE`:

```sql
-- SQLite and PostgreSQL
CREATE TABLE cache (
    "key" VARCHAR(255) NOT NULL PRIMARY KEY,
    "value" TEXT NOT NULL,
    expiration BIGINT NULL
);
CREATE INDEX cache_expiration_index ON cache (expiration);
```

```sql
-- MySQL and MariaDB
CREATE TABLE cache (
    `key` VARCHAR(255) NOT NULL PRIMARY KEY,
    `value` MEDIUMTEXT NOT NULL,
    expiration BIGINT NULL,
    INDEX cache_expiration_index (expiration)
);
```

Keys include the prefix, and must fit the `key` column. `value` holds JSON. `expiration` is a Unix timestamp in seconds, or `NULL` for values stored [forever](#storing-items). The table name may be qualified by its schema, such as `cache.entries`; it may contain only letters, digits and underscores.

The connection is looked up for every operation, so a scoped default from [`db::using_connection`](database.md#laziness-and-dynamic-connections) applies to a store without a `connection` of its own. Cache queries never join a transaction you have open, and reads may use a [read replica](database.md#read-and-write-connections) unless the store's connection is sticky; `add` and counters read from the writer.

<a name="using-the-cache"></a>
## Using the Cache

The helpers in `laravel::cache` use the default store. `cache::store` picks one by name and returns a `Repository`, which has the same methods:

```rust
use laravel::cache;

let reports = cache::store("reports")?;
let report: Option<Report> = reports.get("monthly").await?;
```

Looking a store up is cheap and does no I/O; an unknown name is an error. Handlers, commands and services can take the `CacheManager` instead, with `Inject<CacheManager>`:

```rust
use laravel::cache::CacheManager;
use laravel::container::Inject;

async fn dashboard(cache: Inject<CacheManager>) -> laravel::Result<String> {
    let visits = cache.default_store()?.increment("visits", 1).await?;

    Ok(format!("{} visits", visits.unwrap_or_default()))
}
```

Like `laravel::config()`, the helpers need the application's [context](context.md): use them in handlers, commands, scheduled tasks and `Application::scope`.

<a name="retrieving-items"></a>
### Retrieving Items

`get` returns `None` for a missing or expired key. The type you ask for is what the value is read as:

```rust
let user: Option<User> = cache::get("user:42").await?;

if cache::has("user:42").await? {
    // ...
}
```

`pull` gets a value and removes it.

<a name="storing-items"></a>
### Storing Items

`put` stores any value Serde can serialize, for a `Duration`. `forever` stores a value until it's removed:

```rust
use std::time::Duration;

cache::put("user:42", &user, Duration::from_secs(300)).await?;
cache::forever("settings", &settings).await?;
```

`add` stores a value only when the key doesn't have one, and returns whether it did. Checking and storing are one atomic operation in every driver, so when several requests try at once, exactly one succeeds:

```rust
if cache::add("report:monthly:started", true, Duration::from_secs(600)).await? {
    // This request generates the report...
}
```

<a name="counters"></a>
### Counters

`increment` and `decrement` change an integer atomically and return the new value. They keep the value's expiry. A missing or expired key returns `None` and stays missing, so `add` a starting value first:

```rust
cache::add("visits", 0, Duration::from_secs(3600)).await?;

let visits = cache::increment("visits", 1).await?;
```

Incrementing a value that isn't an integer, or past `i64`'s range, is an error.

<a name="retrieve-and-store"></a>
### Retrieve and Store

`remember` returns the cached value, or runs its callback and caches what it returns. The callback returns a `laravel::Result`, so `?` works inside it, and an error is returned without caching anything:

```rust
let users: Vec<User> = cache::remember("users", Duration::from_secs(60), || async {
    find_active_users().await
}).await?;
```

`remember_forever` caches the value until it's removed. When several requests miss at once, each runs the callback; use `add` as a claim when the work must happen once.

<a name="removing-items"></a>
### Removing Items

`forget` removes a key and returns whether it had a value. `flush` removes every value in the store:

```rust
cache::forget("user:42").await?;

cache::flush().await?;
```

> [!WARNING]
> Flushing isn't limited to the prefix: flushing a `database` store empties its whole table, including other applications' keys when they share it.

<a name="values-and-expiration"></a>
## Values and Expiration

Values are stored as JSON, so anything that implements `Serialize` can be cached, and read back as any type that implements `Deserialize`. A value that can't be read as the type you ask for is an error, not a miss: after you change a cached struct, flush the cache or change its keys when you deploy. `None` is cached like any other value, so `remember` doesn't run again for a callback that returned `None`.

Expiration follows the application's clock, so [time travel](testing.md#time-travel) in tests expires values without waiting. A zero `Duration` stores nothing: `put` removes the key, and `add` returns `false`. The `database` driver stores expiration in whole seconds, rounding a partial second up.

<a name="stores-of-your-own"></a>
## Stores of Your Own

A store is any type implementing `laravel::cache::Store`: six async methods that keep encoded values by key. The `Repository` handles serialization, prefixes and zero TTLs, so a store only keeps strings. Register an instance under a name, from a provider's `boot` or a `booted` callback:

```rust
use laravel::Application;
use laravel::cache::CacheManager;

Application::configure().booted(|app| {
    app.resolve::<CacheManager>().add_store("redis", RedisStore::new());
});
```

`MemoryStore` and `NullStore` are public too, if you want another instance of either.

<a name="clearing-the-cache"></a>
## Clearing the Cache

The `cache:clear` command flushes the default store, or a store by name:

```shell
cargo run -- cache:clear
cargo run -- cache:clear reports
```

The `memory` store lives in the application's process, so clearing it from a command clears only the command's own, empty store.

<a name="testing"></a>
## Testing

The skeleton's test factory uses `CACHE_STORE=memory`, and every application test gets a fresh application, so tests start with an empty cache and never see each other's values. Use the cache in tests as you would in the application, inside its context:

```rust
use laravel::Application;
use laravel::testing::MakesHttpRequests;

#[laravel::test]
async fn reports_are_cached(app: Application) -> laravel::Result<()> {
    app.get("/reports/monthly").await.assert_ok();

    assert!(laravel::cache::has("report:monthly").await?);
    Ok(())
}
```

Locks, tags, `many` and `put_many`, `flexible`, cache events, and Redis, file and Memcached stores aren't available yet.
