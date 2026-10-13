# Cache

- [Introduction](#introduction)
- [Configuration](#configuration)
    - [Drivers](#drivers)
    - [The Database Cache Table](#the-database-cache-table)
    - [Pruning Expired Entries](#pruning-expired-entries)
- [Using the Cache](#using-the-cache)
    - [Retrieving Items](#retrieving-items)
    - [Storing Items](#storing-items)
    - [Counters](#counters)
    - [Retrieve and Store](#retrieve-and-store)
    - [Stale While Revalidate](#stale-while-revalidate)
    - [Removing Items](#removing-items)
    - [Memoizing Reads](#memoizing-reads)
- [Atomic Locks](#atomic-locks)
    - [Managing Locks](#managing-locks)
    - [Managing Locks Across Processes](#managing-locks-across-processes)
    - [Refreshing Locks](#refreshing-locks)
    - [The Database Lock Table](#the-database-lock-table)
- [Values and Expiration](#values-and-expiration)
- [Events](#events)
- [Custom Drivers](#custom-drivers)
    - [Several Stores, One Driver](#several-stores-one-driver)
- [Clearing the Cache](#clearing-the-cache)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

Some work is too slow or expensive to repeat for every request: a report that takes seconds to compute, or an API response you're rate-limited on. The cache keeps the result, so later requests can read it quickly.

Laravel Omega's cache has any number of named **stores**. Each uses a driver, such as `memory` or `database`, and the `laravel::cache` helpers use the default one:

```rust
use laravel::cache;
use laravel::time::ToSpan;

let user: Option<User> = cache::get("user:42").await?;

cache::put("user:42", &user, 5.minutes()).await?;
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
| `stores["database"]` lock connection | `DB_CACHE_LOCK_CONNECTION` | the store's connection |
| `stores["database"]` lock table | `DB_CACHE_LOCK_TABLE` | `cache_locks` |

The default configuration defines a `memory`, a `database`, a `null` and a `failover` store. The default store must be defined once the application boots, in configuration or by a `booted` callback's `CacheManager::add_store`: a `CACHE_STORE` that names no store, such as PHP Laravel's `array` or `file`, stops the application before it serves a request or runs a command. Like [database connections](database.md#configuration), a store's name is yours to choose, and several stores can use the same driver with different settings. Define them in a config file, such as `src/config/cache.rs`:

```rust
use laravel::config::Env;
use laravel::config::cache::{Cache, DatabaseStore, StoreConfig};

pub fn config(env: &Env) -> Cache {
    let mut cache = Cache::from_env(env);

    cache.add_store("memory", StoreConfig::Memory);
    cache.add_store("database", DatabaseStore::from_env(env));
    cache.add_store("null", StoreConfig::Null);
    cache.add_store("failover", StoreConfig::failover(["database", "memory"]));

    cache.add_store("reports", DatabaseStore::new().connection("reporting").table("report_cache"));

    cache
}
```

`DatabaseStore::new()` uses the default database connection, the `cache` table, and the `cache_locks` table for [locks](#atomic-locks); `connection`, `table`, `lock_connection` and `lock_table` change them, and `prune_every` and `without_pruning` change how often [expired entries are pruned](#pruning-expired-entries). `DatabaseStore::from_env(env)` does the same with the `DB_CACHE_*` variables above, when they're set. `add_store` replaces any store with the same name.

Assign it in `src/config/mod.rs` with `config.cache = cache::config(env)`. The prefix applies to every store; it keeps applications that share a store from reading each other's keys. A store's name is not part of its keys, so two stores sharing a table share their values.

Stores are created when they're first used, and they open their backend, such as a database connection, only when a value is read or written. A cache database that's unreachable never stops the application from booting, or a command like `route:list` from running.

<a name="drivers"></a>
### Drivers

| Driver | Keeps values |
| --- | --- |
| `memory` | In the application's memory, for as long as the application runs. Each application has its own, so tests never share values, and processes don't share them either. Expired values are removed as they're read, and swept as values are written. |
| `database` | In a table, through a [database connection](database.md). Every process and server using the table shares it. |
| `failover` | In the first of several other stores that works. See [Failing Over](#failing-over). |
| `null` | Nowhere: every read misses, `add` stores nothing and `remember` always runs its callback. Use it to turn caching off with `cache.default = String::from("null")` in your config file: `CACHE_STORE=null` means the variable isn't set, as `null` does for every variable. |

The `memory` store is the default because it needs no setup. An application server is one long-running process, so it caches across requests; use the `database` store when several processes or servers should share values.

<a name="failing-over"></a>
### Failing Over

A `failover` store uses other stores, by name, in order. Each operation runs on the first store, and when that fails, such as when its database is down, on the next, so the cache keeps working through an outage:

```rust
cache.add_store("failover", StoreConfig::failover(["database", "memory"]));
```

```dotenv
CACHE_STORE=failover
```

Every operation tries the stores afresh, so the first store is used again as soon as it works. When every store fails, the last store's error is returned. A store that starts failing is logged as a warning and announced with a `CacheFailedOver` [event](#events), once, until it works again. The stores keep their own settings, and the failover store's keys carry the cache prefix once.

Values aren't copied between the stores. During an outage, values are written to the next store, and once the first store works again, they're read from it as they were before the outage. Locks behave the same way: a lock taken in the next store during an outage isn't seen once the first store is back. Fail over to a store all your servers share, or accept that each server may cache and lock independently while the first store is down.

A failover store's stores must be configured stores, and it mustn't lead back to itself, directly or through another failover store. Either mistake stops the application from starting.

<a name="the-database-cache-table"></a>
### The Database Cache Table

The `database` driver needs a table, which Laravel Omega doesn't create for you. Create it with the schema for your database, using your table name if you changed `DB_CACHE_TABLE`:

```sql
-- SQLite and PostgreSQL
CREATE TABLE cache (
    "key" VARCHAR(255) NOT NULL PRIMARY KEY,
    "value" TEXT NOT NULL,
    expiration BIGINT NOT NULL
);
CREATE INDEX cache_expiration_index ON cache (expiration);
```

```sql
-- MySQL and MariaDB
CREATE TABLE cache (
    `key` VARCHAR(255) NOT NULL PRIMARY KEY,
    `value` MEDIUMTEXT NOT NULL,
    expiration BIGINT NOT NULL,
    INDEX cache_expiration_index (expiration)
);
```

Keys include the prefix, and must fit the `key` column. `value` holds JSON. `expiration` is a Unix timestamp in seconds. The table name may be qualified by its schema, such as `cache.entries`; it may contain only letters, digits and underscores.

The connection is looked up for every operation, so a scoped default from [`db::using_connection`](database.md#laziness-and-dynamic-connections) applies to a store without a `connection` of its own. Cache queries never join a transaction you have open, and reads may use a [read replica](database.md#read-and-write-connections) unless the store's connection is sticky; `add` and counters read from the writer.

<a name="pruning-expired-entries"></a>
### Pruning Expired Entries

Expired values are removed when they're read, but a key that's never read again would stay in the table. So the `database` store prunes its tables in the background, deleting expired values and locks. There's nothing to schedule:

- After a write, at most once an hour in each process, a [background task](tasks.md) checks whether a prune is due, so requests never wait for it.
- The task takes a [lock](#atomic-locks) for the hour and never releases it, so only one process prunes each hour, however many servers share the tables. The others try the lock, find it taken, and stop.
- It deletes in batches of 1,000 rows, up to 10 batches per table, using the `expiration` index. A large backlog is cleared over several hours, without long-running deletes.
- A failed prune is logged as a warning and tried again an hour later.

Change the interval, or turn pruning off, on the store's configuration:

```rust
use laravel::time::ToSpan;

cache.add_store("database", DatabaseStore::from_env(env).prune_every(15.minutes()));
cache.add_store("reports", DatabaseStore::new().table("report_cache").without_pruning());
```

The `cache:prune` command deletes every expired value and lock from a store at once, in batches. Use it to clear a backlog, or schedule it for stores without automatic pruning:

```shell
cargo run -- cache:prune
cargo run -- cache:prune reports
```

The `memory` store removes expired values as it goes, and has nothing to prune.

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

`pull` gets a value and removes it. `many` gets several values at once, in the order of their keys, with `None` for each one that's missing; the `database` driver reads them in one query:

```rust
let users: Vec<Option<User>> = cache::many(["user:1", "user:2"]).await?;
```

<a name="storing-items"></a>
### Storing Items

`put` stores any value Serde can serialize, for a lifetime such as `5.minutes()`, with `laravel::time::ToSpan` in scope, or a `std::time::Duration`. Every value has a lifetime; for one that rarely changes, give it a long one:

```rust
use laravel::time::ToSpan;

cache::put("user:42", &user, 5.minutes()).await?;
cache::put("settings", &settings, 1.day()).await?;
```

`touch` gives a value that hasn't expired a new lifetime from now, without rewriting it, and says whether the key had a value. A zero lifetime removes the key:

```rust
cache::touch("report:monthly", 30.minutes()).await?;
```

`put_many` stores several values for the same lifetime, in one query with the `database` driver:

```rust
cache::put_many([("user:1", &taylor), ("user:2", &abigail)], 5.minutes()).await?;
```

`add` stores a value only when the key doesn't have one, and returns whether it did. Checking and storing are one atomic operation in every driver, so when several requests try at once, exactly one succeeds:

```rust
if cache::add("report:monthly:started", true, 10.minutes()).await? {
    // This request generates the report...
}
```

<a name="counters"></a>
### Counters

`increment_or_add` counts in one atomic step: it adds to the counter, or, when the key is missing or expired, [adds](#storing-items) it with that amount for the given lifetime. It returns the new value:

```rust
let hits = cache::increment_or_add("hits:203.0.113.7", 1, 1.minute()).await?;
```

The lifetime only applies when the counter is added; incrementing keeps the counter's expiry, so a counter for "hits this minute" starts its minute at the first hit. Concurrent first hits are all counted. A negative amount counts down. Use [`touch`](#storing-items) to give an existing counter a new lifetime.

`increment` and `decrement` only change a counter that exists, keeping its expiry. They return the new value, or `None` for a missing or expired key, which stays missing:

```rust
let visits: Option<i64> = cache::increment("visits", 1).await?;
```

Incrementing a value that isn't an integer, or past `i64`'s range, is an error.

<a name="retrieve-and-store"></a>
### Retrieve and Store

`remember` returns the cached value, or runs its callback and caches what it returns. The callback returns a `laravel::Result`, so `?` works inside it, and an error is returned without caching anything:

```rust
let users: Vec<User> = cache::remember("users", 1.minute(), || async {
    find_active_users().await
}).await?;
```

When several requests miss at once, each runs the callback; use a [lock](#atomic-locks) when the work must happen once.

<a name="stale-while-revalidate"></a>
### Stale While Revalidate

When a value is slow to compute, the request that finds it expired waits for it. `flexible` avoids that by serving a stale value while it's recomputed. It takes how long the value is fresh, and how long it can be served stale:

```rust
let stats: Stats = cache::flexible("stats", 5.seconds(), 10.seconds(), || async {
    compute_stats().await
}).await?;
```

For the first five seconds after it's computed, the value is returned as is. Between five and ten seconds, the stale value is returned at once, and a [background task](tasks.md) recomputes and stores it, holding a [lock](#atomic-locks) so only one process does. After ten seconds the value has expired, and the callback runs before returning, as with `remember`.

The callback may run after the response is sent, so it must own what it uses: move or clone values into it, as with `tokio::spawn`. Background failures are reported, not returned. The store needs to support locks; every built-in store does.

<a name="removing-items"></a>
### Removing Items

`forget` removes a key and returns whether it had a value. `flush` removes every value in the store:

```rust
cache::forget("user:42").await?;

cache::flush().await?;
```

> [!WARNING]
> Flushing isn't limited to the prefix: flushing a `database` store empties its whole table, including other applications' keys when they share it.

<a name="memoizing-reads"></a>
### Memoizing Reads

A request may read the same key several times, such as from a handler and a view. `cache::memo()` returns the default store, remembering the values it reads for the rest of the request, so only the first read goes to the store:

```rust
let cache = cache::memo()?;

let settings: Option<Settings> = cache.get("settings").await?; // Reads the store...
let settings: Option<Settings> = cache.get("settings").await?; // Doesn't...
```

For another store, use `cache::store("database")?.memo()`. Misses are remembered too. Writing a key, through any repository for the store, memoized or not, forgets what was remembered for it, and flushing forgets everything, so a request always reads its own writes. A value written by another process during the request isn't seen until the next request.

Each request, command and `Application::scope` remembers its own values; work spawned with `laravel::task` shares its caller's. Outside the application, nothing is remembered. Values read from the store dispatch [events](#events) as usual; remembered values don't dispatch them again.

<a name="atomic-locks"></a>
## Atomic Locks

Locks make sure only one process does something at a time, across every process and server sharing the store. The `database` store's locks are shared that way; the `memory` store's are shared within one application, and the `null` store's always succeed, so they exclude nothing.

<a name="managing-locks"></a>
### Managing Locks

`cache::lock` takes a name and how long the lock is held once it's taken. Getting a lock does no I/O; `acquire` tries to take it, and says whether it did:

```rust
use laravel::cache;
use laravel::time::ToSpan;

let lock = cache::lock("reports", 10.seconds())?;

if lock.acquire().await? {
    // Lock acquired for 10 seconds...

    lock.release().await?;
}
```

`get` takes the lock, runs a callback, and releases the lock when the callback finishes, even when it fails. It returns `None`, without running the callback, when someone else holds the lock:

```rust
let sent = cache::lock("invoices", 2.minutes())?
    .get(|| async { send_invoices().await })
    .await?;
```

`block` waits for the lock, trying again every 250 milliseconds, or as often as `between_attempts` says. When the lock isn't free in time, it fails with a `LockTimeout` error:

```rust
use laravel::cache::LockTimeout;

let lock = cache::lock("reports", 10.seconds())?;

match lock.block(5.seconds()).await {
    Ok(()) => {
        // Lock acquired after waiting a maximum of 5 seconds...
        lock.release().await?;
    }
    Err(error) if error.is::<LockTimeout>() => {
        // Unable to acquire the lock...
    }
    Err(error) => return Err(error),
}
```

Call `get` on the wait to run a callback holding the lock, released when it finishes:

```rust
let report = cache::lock("reports", 10.seconds())?
    .block(5.seconds())
    .get(|| async { generate_report().await })
    .await?;
```

A `LockTimeout` that a handler returns with `?` becomes a `423 Locked` response. Like other client errors, it isn't reported, and its message, "This resource is busy. Please try again.", is shown to the user, so it doesn't name the lock. Code that matches the error can read the lock's `name()` and how long it waited, `wait()`, with `error.downcast_ref::<LockTimeout>()`.

A lock isn't taken again by its own owner while it's held, and only its owner can `release` it. `is_locked` says whether anyone holds it, and `is_owned` whether this owner does. Named stores have locks too: `cache::store("database")?.lock("reports", ttl)`.

> [!WARNING]
> A lock isn't released when its `Lock` is dropped, or when the task holding it panics: only its duration frees it then. Choose a duration longer than the work it protects, or [refresh](#refreshing-locks) it as the work goes on. A duration of zero is an error rather than a lock held forever.

<a name="managing-locks-across-processes"></a>
### Managing Locks Across Processes

Sometimes a lock is taken in one place and released in another, such as a request that starts work a background task finishes. Pass the lock's `owner` token along, and restore the lock with it:

```rust
let lock = cache::lock("processing", 2.minutes())?;

if lock.acquire().await? {
    let owner = lock.owner().to_owned();

    laravel::task::background(async move {
        process_podcast().await?;
        cache::restore_lock("processing", &owner)?.release().await?;
        Ok(())
    })?;
}
```

`force_release` releases a lock whoever holds it:

```rust
cache::lock("processing", 2.minutes())?.force_release().await?;
```

<a name="refreshing-locks"></a>
### Refreshing Locks

`refresh` extends a lock its owner still holds to its duration from now, and `refresh_for` to another duration. Both return `false` when the lock has expired or someone else holds it. Rather than one long lock, take a short one and refresh it as long-running work makes progress:

```rust
let lock = cache::lock("generate-reports", 1.minute())?;

if lock.acquire().await? {
    for report in reports {
        report.generate().await?;

        // Extend the lock for another 60 seconds...
        lock.refresh().await?;
    }

    lock.release().await?;
}
```

A restored lock has no duration of its own, so refresh it with `refresh_for`.

<a name="the-database-lock-table"></a>
### The Database Lock Table

The `database` store keeps locks in their own table, which flushing the cache leaves alone. Create it alongside the [cache table](#the-database-cache-table), using your table name if you changed `DB_CACHE_LOCK_TABLE`:

```sql
-- SQLite and PostgreSQL
CREATE TABLE cache_locks (
    "key" VARCHAR(255) NOT NULL PRIMARY KEY,
    owner VARCHAR(255) NOT NULL,
    expiration BIGINT NOT NULL
);
CREATE INDEX cache_locks_expiration_index ON cache_locks (expiration);
```

```sql
-- MySQL and MariaDB
CREATE TABLE cache_locks (
    `key` VARCHAR(255) NOT NULL PRIMARY KEY,
    owner VARCHAR(255) NOT NULL,
    expiration BIGINT NOT NULL,
    INDEX cache_locks_expiration_index (expiration)
);
```

Lock names include the cache prefix. An expired lock's row stays until someone takes the lock again, or the store [prunes](#pruning-expired-entries) it. Locks never join a database transaction you have open.

<a name="values-and-expiration"></a>
## Values and Expiration

Values are stored as JSON, so anything that implements `Serialize` can be cached, and read back as any type that implements `Deserialize`. A value that can't be read as the type you ask for is an error, not a miss: after you change a cached struct, flush the cache or change its keys when you deploy. `None` is cached like any other value, so `remember` doesn't run again for a callback that returned `None`.

Expiration follows the application's clock, so [time travel](testing.md#time-travel) in tests expires values without waiting. Lifetimes are Jiff spans like `30.seconds()` or `1.day()`, or `Duration`s, anywhere the cache takes one, including locks; calendar units count from `laravel::now()` in UTC. A zero lifetime stores nothing: `put` removes the key, and `add` returns `false`. The `database` driver stores expiration in whole seconds, rounding a partial second up.

<a name="events"></a>
## Events

The cache dispatches [events](events.md) as values are read, written and removed, for logging, metrics and debugging tools:

| Event | Dispatched when |
| --- | --- |
| `CacheHit` | A key read with `get`, `has`, `many`, `pull`, `remember` or `flexible` has a value |
| `CacheMissed` | A key read the same ways is missing or expired |
| `KeyWritten` | `put`, `put_many`, `remember` or `flexible` stores a value, or `add` adds one |
| `KeyForgotten` | `forget` or `pull` removes a key, or a zero lifetime does |
| `CacheFlushed` | `flush` empties a store |
| `CacheFailedOver` | A [failover store](#failing-over)'s store starts failing, with its name and the error |

They're in `laravel::cache::events`. Each carries the store's name, the key as you wrote it, without the cache prefix, and how long the store took. `CacheHit` and `KeyWritten` also carry the value as the JSON the store keeps, and `KeyWritten` its lifetime:

```rust
use laravel::cache::events::CacheMissed;
use laravel::event::{Event, listener};

#[listener]
async fn log_miss(event: Event<CacheMissed>) {
    tracing::info!(store = %event.store, key = %event.key, duration = ?event.duration, "cache miss");
}
```

For `many` and `put_many`, each key's event carries the whole batch's duration. Counters, `touch`, locks and the keys `flexible` keeps for itself don't dispatch events.

Events are built only when a listener or an [event fake](events.md#testing-events) would receive them, so the cache costs nothing extra without one. They're dispatched and awaited before the cache operation returns, so a listener's error becomes the operation's error, after the store has changed. Outside the application's context, such as a `Repository` used in a plain test, no events are dispatched.

<a name="custom-drivers"></a>
## Custom Drivers

A store is any type implementing `laravel::cache::Store`: six async methods that keep encoded values by key. The `Repository` handles serialization, prefixes, lifetimes, events and memoization, so a store only keeps strings. `increment_or_add`, `touch`, `many` and `put_many` combine the required methods unless the store overrides them with one step, and `prune` does nothing unless the store has expired entries to delete. Locks are optional: implement `acquire_lock`, `release_lock`, `force_release_lock`, `refresh_lock` and `lock_owner` to support them, or locks on the store fail with an error.

Drivers are registered by name, as [session drivers](session.md#session-stores-of-your-own) are. A package registers its store as an ordinary singleton, reading its settings from a config section of its own, and the named driver's factory resolves the store:

```rust
use laravel::config::{Config, Env};
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;

pub struct RedisCacheConfig {
    pub connection: String,
}

pub struct RedisCacheProvider;

impl ServiceProvider for RedisCacheProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.set(RedisCacheConfig {
            connection: env.get("REDIS_CACHE_CONNECTION").unwrap_or_else(|| "cache".to_owned()),
        });
    }

    fn register(&self, app: &mut Registrar) {
        app.singleton(|app| async move {
            let connection = &app.config().section::<RedisCacheConfig>().connection;
            Ok(RedisStore::new(app.resolve::<RedisConnections>().await?, connection))
        });

        app.cache().extend("redis", |app, _definition| async move {
            app.resolve::<RedisStore>().await
        });
    }
}
```

The application adds the provider, defines a store using the driver, and selects it as usual:

```rust
use laravel::config::cache::{Cache, StoreConfig};

cache.add_store("redis", StoreConfig::custom("redis"));
```

```dotenv
CACHE_STORE=redis
```

The factory receives `laravel::container::Resolver`, the same resolver singleton factories receive, with the final configuration and asynchronous service resolution. `Arc<S>` implements `Store` whenever `S` does, so the factory returns the singleton without rebuilding it. Factories run once per store during application boot, so a store shouldn't connect to its backend until it's first used.

Driver names are case-insensitive. Later registrations replace earlier ones, including the built-in `memory`, `database`, `null` and `failover` drivers, and the application's `with_cache` callbacks run after every provider's `register`:

```rust
Application::configure().with_cache(|cache, _| {
    cache.extend("redis", |_app, _definition| async { Ok(MemoryStore::default()) });
});
```

A store whose driver isn't registered stops `.try_create()`; a factory error stops `.boot()`. Serving and test requests boot automatically.

<a name="several-stores-one-driver"></a>
### Several Stores, One Driver

Unlike sessions, an application can have several stores using one driver, such as two Redis stores on different connections. A single singleton can't be both, so give each store its own settings, of the driver's own type:

```rust
#[derive(Debug)]
pub struct RedisStoreSettings {
    pub connection: String,
}

cache.add_store("redis", StoreConfig::custom("redis").settings(RedisStoreSettings { connection: "cache".into() }));
cache.add_store("reports", StoreConfig::custom("redis").settings(RedisStoreSettings { connection: "reports".into() }));
```

The factory's second argument, its `definition`, describes the store to create rather than being the store: a `StoreDefinition` with the store's `name()`, its `config()`, and `settings::<T>()`, which returns the settings it was given. The factory builds the store from it. Each store gets its own call:

```rust
app.cache().extend("redis", |app, definition| async move {
    let settings = definition.settings::<RedisStoreSettings>()?;

    Ok(RedisStore::new(app.resolve::<RedisConnections>().await?, &settings.connection))
});
```

`settings` fails, stopping boot, when the store was given no settings or settings of another type, naming the store and both types.

`MemoryStore` and `NullStore` are public too. To add one instance under a name without a driver, such as in a test, use `CacheManager::add_store` from a `booted` callback.

<a name="clearing-the-cache"></a>
## Clearing the Cache

The `cache:clear` command flushes the default store, or a store by name, and `cache:forget` removes one key from either:

```shell
cargo run -- cache:clear
cargo run -- cache:clear reports

cargo run -- cache:forget user:42
cargo run -- cache:forget monthly reports
```

The `memory` store lives in the application's process, so clearing it from a command, or forgetting a key, changes only the command's own, empty store.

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

Tags, `funnel`, `without_overlapping`, and Redis, file and Memcached stores aren't available yet.
