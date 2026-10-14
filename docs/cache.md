# Cache

- [Introduction](#introduction)
- [Configuration](#configuration)
    - [Drivers](#drivers)
    - [Failing Over](#failing-over)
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

Some of the work your application does is slow or expensive to repeat on every request, like a report that takes a few seconds to compute or an API you're rate-limited on. Thankfully, you can cache the result and serve it quickly on later requests.

Laravel Omega's cache has any number of named **stores**, each using a driver such as `memory` or `database`. The `laravel::cache` helpers use the default store:

```rust
use laravel::cache;
use laravel::time::ToSpan;

let user: Option<User> = cache::get("user:42").await?;

cache::put("user:42", &user, 5.minutes()).await?;
```

<a name="configuration"></a>
## Configuration

The cache's configuration names the default store, the key prefix, and the stores themselves. These environment variables set it up:

| Field | Variable | Default |
| --- | --- | --- |
| `default` | `CACHE_STORE` | `memory` |
| `prefix` | `CACHE_PREFIX` | the app's name, as `my_app_cache_` |
| `stores["database"]` connection | `DB_CACHE_CONNECTION` | the default database connection |
| `stores["database"]` table | `DB_CACHE_TABLE` | `cache` |
| `stores["database"]` lock connection | `DB_CACHE_LOCK_CONNECTION` | the store's connection |
| `stores["database"]` lock table | `DB_CACHE_LOCK_TABLE` | `cache_locks` |

Out of the box, there are `memory`, `database`, `null` and `failover` stores. As with [database connections](database.md#configuration), store names are yours to choose, and several stores may use the same driver with different settings. The skeleton defines its stores in `src/config/cache.rs`, which you're free to extend:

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

`DatabaseStore::new()` uses the default database connection with the `cache` and `cache_locks` tables. The `connection`, `table`, `lock_connection` and `lock_table` methods change them, while `DatabaseStore::from_env` reads the `DB_CACHE_*` variables above. `add_store` replaces any store with the same name.

The prefix applies to every store, so applications sharing a store don't read each other's keys. A store's name isn't part of its keys, so two stores sharing a table share their values.

> [!NOTE]
> The default store must exist once the application boots. A `CACHE_STORE` that names no store, such as PHP Laravel's `array` or `file`, stops the application before it serves a request or runs a command. Stores are created on first use, and no store connects to its backend until a value is read or written, so an unreachable cache server never stops the application from booting.

<a name="drivers"></a>
### Drivers

| Driver | Keeps values |
| --- | --- |
| `memory` | In the application's memory, for as long as it runs. Each application and process has its own, so tests never share values. |
| `database` | In a table, through a [database connection](database.md). Every process and server using the table shares it. |
| `failover` | In the first of several other stores that works. See [Failing Over](#failing-over). |
| `null` | Nowhere. Every read misses, `add` stores nothing and `remember` always runs its callback. |

The `memory` store is the default because it needs no setup, and since an application server is one long-running process, it caches across requests. Reach for the `database` store when several processes or servers should share values.

To turn caching off, set `cache.default = String::from("null")` in your config file. `CACHE_STORE=null` won't work, since `null` counts as an unset value for every environment variable.

<a name="failing-over"></a>
### Failing Over

A `failover` store tries other stores by name, in order. When an operation fails on the first store, perhaps because its database is down, it runs on the next, so your cache keeps working through an outage:

```rust
cache.add_store("failover", StoreConfig::failover(["database", "memory"]));
```

```dotenv
CACHE_STORE=failover
```

Every operation starts with the first store again, so it's used as soon as it recovers. When every store fails, the last store's error is returned. The first time a store starts failing, it's logged as a warning and announced with a `CacheFailedOver` [event](#events).

Values and locks aren't copied between stores. Anything written to the fallback during an outage is invisible once the first store is back, so either fail over to a store all your servers share, or accept that each server caches and locks on its own during an outage.

A failover store may only list configured stores, and it may not lead back to itself. Either mistake stops the application from starting.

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

Keys include the prefix and must fit the `key` column. The table name may be qualified by its schema, such as `cache.entries`, and may contain only letters, digits and underscores.

A store without a `connection` of its own uses the default connection at the time of each operation, so a scoped default from [`db::using_connection`](database.md#laziness-and-dynamic-connections) applies to it. Cache queries never join a transaction you have open. Reads may use a [read replica](database.md#read-and-write-connections) unless the connection is sticky, though `add` and counters always read from the writer.

<a name="pruning-expired-entries"></a>
### Pruning Expired Entries

Expired values are removed when they're read, but a key that's never read again would linger in the table. So the `database` store prunes expired values and locks for you in a [background task](tasks.md), and there's nothing to schedule. At most once an hour, after a write, one process takes a [lock](#atomic-locks) and deletes expired rows in batches, so requests never wait for it and only one server prunes at a time. A large backlog is cleared over several hours, and a failed prune is logged as a warning and tried again later.

You may change the interval, or turn pruning off, on the store's configuration:

```rust
use laravel::time::ToSpan;

cache.add_store("database", DatabaseStore::from_env(env).prune_every(15.minutes()));
cache.add_store("reports", DatabaseStore::new().table("report_cache").without_pruning());
```

The `cache:prune` command deletes every expired value and lock from a store at once. Use it to clear a backlog, or [schedule](scheduling.md) it for stores without automatic pruning:

```shell
cargo run -- cache:prune
cargo run -- cache:prune reports
```

<a name="using-the-cache"></a>
## Using the Cache

The helpers in `laravel::cache` use the default store. To use another, `cache::store` returns a `Repository` for it by name, with the same methods:

```rust
use laravel::cache;

let reports = cache::store("reports")?;
let report: Option<Report> = reports.get("monthly").await?;
```

Looking up a store is cheap, and an unknown name is an error. Handlers, commands and services may also inject the `CacheManager`:

```rust
use laravel::cache::CacheManager;
use laravel::container::Inject;

async fn dashboard(cache: Inject<CacheManager>) -> laravel::Result<String> {
    let visits = cache.default_store()?.increment("visits", 1).await?;

    Ok(format!("{} visits", visits.unwrap_or_default()))
}
```

Like `laravel::config()`, the helpers need the application's [context](context.md), so use them in handlers, commands, scheduled tasks and `Application::scope`. So do the stores and locks they return: take one into another task with [`laravel::task::spawn`](tasks.md#spawned-tasks) rather than `tokio::spawn`.

<a name="retrieving-items"></a>
### Retrieving Items

`get` returns `None` for a missing or expired key, and reads the value as whichever type you ask for. `has` tells you whether a key has a value:

```rust
let user: Option<User> = cache::get("user:42").await?;

if cache::has("user:42").await? {
    // ...
}
```

`pull` retrieves a value and removes it. `many` retrieves several values at once, in the order of their keys, with `None` for each missing one:

```rust
let users: Vec<Option<User>> = cache::many(["user:1", "user:2"]).await?;
```

<a name="storing-items"></a>
### Storing Items

`put` stores any value Serde can serialize, for a lifetime such as `5.minutes()` (with `laravel::time::ToSpan` in scope) or a `std::time::Duration`. Every value has a lifetime, so give one that rarely changes a long one:

```rust
use laravel::time::ToSpan;

cache::put("user:42", &user, 5.minutes()).await?;
cache::put("settings", &settings, 1.day()).await?;
```

`put_many` stores several values with the same lifetime:

```rust
cache::put_many([("user:1", &taylor), ("user:2", &abigail)], 5.minutes()).await?;
```

`touch` gives an unexpired value a new lifetime without rewriting it, and returns whether the key had a value:

```rust
cache::touch("report:monthly", 30.minutes()).await?;
```

`add` stores a value only if the key doesn't already have one, and returns whether it did. The check and the write are atomic in every driver, so when several requests race, exactly one wins:

```rust
if cache::add("report:monthly:started", true, 10.minutes()).await? {
    // This request generates the report...
}
```

<a name="counters"></a>
### Counters

`increment_or_add` adds to a counter, or creates it with that amount and lifetime when it's missing or expired, in one atomic step. It returns the new value:

```rust
let hits = cache::increment_or_add("hits:203.0.113.7", 1, 1.minute()).await?;
```

The lifetime only applies when the counter is created, so a "hits this minute" counter starts its minute at the first hit. A negative amount counts down, and [`touch`](#storing-items) gives an existing counter a new lifetime.

`increment` and `decrement` only change a counter that exists, keeping its expiry. They return `None` for a missing or expired key:

```rust
let visits: Option<i64> = cache::increment("visits", 1).await?;
```

Incrementing a value that isn't an integer, or going past `i64`'s range, is an error.

<a name="retrieve-and-store"></a>
### Retrieve and Store

Sometimes you want to retrieve an item, or compute and store it when it's missing. `remember` does exactly that. Its callback returns a `laravel::Result`, so you may use `?` inside it, and an error is returned without caching anything:

```rust
let users: Vec<User> = cache::remember("users", 1.minute(), || async {
    find_active_users().await
}).await?;
```

When several requests miss at once, each runs the callback. Use a [lock](#atomic-locks) if the work must happen only once.

<a name="stale-while-revalidate"></a>
### Stale While Revalidate

With `remember`, the unlucky request that finds the value expired has to wait for it to be recomputed. `flexible` avoids that by serving a slightly stale value while it's refreshed in the background. It takes how long the value is fresh, and how long it may be served stale:

```rust
let stats: Stats = cache::flexible("stats", 5.seconds(), 10.seconds(), || async {
    compute_stats().await
}).await?;
```

For the first five seconds, the cached value is returned as is. Between five and ten seconds, the stale value is returned immediately while a [background task](tasks.md) recomputes it, holding a [lock](#atomic-locks) so only one process does. After ten seconds the value has expired, and the callback runs before returning, just like `remember`.

Since the callback may run after the response is sent, it must own what it uses, so move or clone values into it as you would with `tokio::spawn`. Background failures are reported rather than returned.

<a name="removing-items"></a>
### Removing Items

`forget` removes a key and returns whether it had a value. `flush` removes every value in the store:

```rust
cache::forget("user:42").await?;

cache::flush().await?;
```

> [!WARNING]
> Flushing ignores the cache prefix. Flushing a `database` store empties its whole table, including other applications' keys if they share it.

<a name="memoizing-reads"></a>
### Memoizing Reads

A request may read the same key several times, perhaps from a handler and again from a view. `cache::memo()` returns the default store, remembering what it reads for the rest of the request, so only the first read reaches the store:

```rust
let cache = cache::memo()?;

let settings: Option<Settings> = cache.get("settings").await?; // Reads the store...
let settings: Option<Settings> = cache.get("settings").await?; // Doesn't...
```

For another store, use `cache::store("database")?.memo()`. Misses are remembered too. Writing or flushing through any repository for the store forgets the remembered values, so a request always reads its own writes, but a value another process writes isn't seen until the next request.

Each request, command and `Application::scope` remembers its own values, while work spawned with `laravel::task` shares its caller's.

<a name="atomic-locks"></a>
## Atomic Locks

Locks let you make sure only one process does something at a time. The `database` store's locks are shared by every process and server using it. The `memory` store's locks only cover one application, and the `null` store's locks always succeed, so they exclude nothing.

<a name="managing-locks"></a>
### Managing Locks

`cache::lock` takes a name and how long the lock is held once acquired. `acquire` tries to take it and returns whether it did:

```rust
use laravel::cache;
use laravel::time::ToSpan;

let lock = cache::lock("reports", 10.seconds())?;

if lock.acquire().await? {
    // Lock acquired for 10 seconds...

    lock.release().await?;
}
```

`get` acquires the lock, runs a callback, and releases the lock afterwards, even if the callback fails. If someone else holds the lock, it returns `None` without running the callback:

```rust
let sent = cache::lock("invoices", 2.minutes())?
    .get(|| async { send_invoices().await })
    .await?;
```

`block` waits for the lock, trying every 250 milliseconds unless you set `between_attempts`. If the lock isn't free in time, it fails with a `LockTimeout` error:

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

Call `get` on the wait to run a callback while holding the lock:

```rust
let report = cache::lock("reports", 10.seconds())?
    .block(5.seconds())
    .get(|| async { generate_report().await })
    .await?;
```

A `LockTimeout` returned from a handler becomes a `423 Locked` response with the message "This resource is busy. Please try again." Like other client errors, it isn't reported. To inspect it, `error.downcast_ref::<LockTimeout>()` gives you its `name()` and `wait()`.

Only a lock's owner may `release` it, and an owner can't acquire its own held lock again. `is_locked` tells you whether anyone holds the lock, and `is_owned` whether you do. Named stores have locks too: `cache::store("database")?.lock("reports", ttl)`.

> [!WARNING]
> Dropping a `Lock`, or panicking while holding one, doesn't release it. The lock is only freed when its duration runs out, so choose a duration longer than the work it protects, or [refresh](#refreshing-locks) it as you go. A zero duration is an error.

<a name="managing-locks-across-processes"></a>
### Managing Locks Across Processes

Sometimes you'll acquire a lock in one place and release it in another, such as a request that starts work a background task finishes. Pass the lock's `owner` token along and restore the lock with it:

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

To release a lock regardless of who holds it, use `force_release`:

```rust
cache::lock("processing", 2.minutes())?.force_release().await?;
```

<a name="refreshing-locks"></a>
### Refreshing Locks

Rather than holding one long lock, you may take a short one and extend it as long-running work makes progress. `refresh` extends the lock by its original duration from now, and `refresh_for` by another duration. Both return `false` if the lock has expired or someone else holds it:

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

Lock names include the cache prefix, and locks never join a database transaction you have open.

<a name="values-and-expiration"></a>
## Values and Expiration

Values are stored as JSON, so you may cache anything that implements `Serialize` and read it back as anything that implements `Deserialize`. A value that can't be read as the type you ask for is an error, not a miss, so when you change a cached struct, flush the cache or change its keys as you deploy. `None` is cached like any other value, so `remember` won't run again for a callback that returned `None`.

Anywhere the cache takes a lifetime, including locks, you may pass a Jiff span like `30.seconds()` or `1.day()`, or a `Duration`. Calendar units count from `laravel::now()` in UTC, and expiration follows the application's clock, so [time travel](testing.md#time-travel) in tests expires values without waiting. A zero lifetime stores nothing: `put` removes the key, and `add` returns `false`. The `database` driver rounds lifetimes up to whole seconds.

<a name="events"></a>
## Events

The cache dispatches [events](events.md) as values are read, written and removed, which is handy for logging, metrics and debugging tools:

| Event | Dispatched when |
| --- | --- |
| `CacheHit` | A key read with `get`, `has`, `many`, `pull`, `remember` or `flexible` has a value |
| `CacheMissed` | A key read the same ways is missing or expired |
| `KeyWritten` | `put`, `put_many`, `remember` or `flexible` stores a value, or `add` adds one |
| `KeyForgotten` | `forget` or `pull` removes a key, or a zero lifetime does |
| `CacheFlushed` | `flush` empties a store |
| `CacheFailedOver` | A [failover store](#failing-over)'s store starts failing, with its name and the error |

The events live in `laravel::cache::events`. Each carries the store's name, the key without the cache prefix, and how long the store took. `CacheHit` and `KeyWritten` also carry the stored JSON value, and `KeyWritten` its lifetime:

```rust
use laravel::cache::events::CacheMissed;
use laravel::event::{Event, listener};

#[listener]
async fn log_miss(event: Event<CacheMissed>) {
    tracing::info!(store = %event.store, key = %event.key, duration = ?event.duration, "cache miss");
}
```

Counters, `touch`, locks, values a [memo](#memoizing-reads) already remembered, and the keys `flexible` keeps for itself don't dispatch events. Listeners run before the cache operation returns, so a listener's error becomes the operation's error, after the store has already changed. Events are only built when something is listening.

<a name="custom-drivers"></a>
## Custom Drivers

A store is any type implementing `laravel::cache::Store`, whose six async methods keep encoded string values by key. The `Repository` takes care of serialization, prefixes, lifetimes, events and memoization. Methods like `increment_or_add`, `touch`, `many` and `put_many` have default implementations built on the required ones, which a store may override with a single atomic step, and `prune` does nothing unless overridden. Locks are optional: implement `acquire_lock`, `release_lock`, `force_release_lock`, `refresh_lock` and `lock_owner` to support them, otherwise locking the store is an error.

Drivers are registered by name, just like [session drivers](session.md#session-stores-of-your-own). A package typically registers its store as a singleton, reading settings from its own config section, and the driver's factory resolves it:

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

The application then adds the provider, defines a store using the driver, and selects it as usual:

```rust
use laravel::config::cache::{Cache, StoreConfig};

cache.add_store("redis", StoreConfig::custom("redis"));
```

```dotenv
CACHE_STORE=redis
```

The factory receives the same `laravel::container::Resolver` singleton factories do. `Arc<S>` implements `Store` whenever `S` does, so the factory can return the shared singleton. A driver's factory runs on its store's first cache operation, once per store, in a context of its own, just like a service's factory. If it fails or panics, that operation returns the error, and the next operation calls the factory again, so a store whose backend was briefly unreachable recovers on its own. An operation that stops waiting doesn't cancel the factory for the others, and a factory that needs a service whose own factory uses the store fails with a "depends on itself" error rather than waiting forever.

Driver names are case-insensitive, and later registrations replace earlier ones, including the built-in drivers. The application's `with_cache` callbacks run after every provider's `register`:

```rust
Application::configure().with_cache(|cache, _| {
    cache.extend("redis", |_app, _definition| async { Ok(MemoryStore::default()) });
});
```

A store whose driver isn't registered stops `.try_create()`.

<a name="several-stores-one-driver"></a>
### Several Stores, One Driver

Unlike sessions, an application may have several stores using one driver, such as two Redis stores on different connections. Give each store its own settings, of a type the driver defines:

```rust
#[derive(Debug)]
pub struct RedisStoreSettings {
    pub connection: String,
}

cache.add_store("redis", StoreConfig::custom("redis").settings(RedisStoreSettings { connection: "cache".into() }));
cache.add_store("reports", StoreConfig::custom("redis").settings(RedisStoreSettings { connection: "reports".into() }));
```

The factory is called once for each store. Its second argument is a `StoreDefinition`, with the store's `name()`, its `config()`, and `settings::<T>()`, which returns the settings the store was given:

```rust
app.cache().extend("redis", |app, definition| async move {
    let settings = definition.settings::<RedisStoreSettings>()?;

    Ok(RedisStore::new(app.resolve::<RedisConnections>().await?, &settings.connection))
});
```

`settings` fails, failing the store's first operation, if the store was given no settings or settings of another type.

`MemoryStore` and `NullStore` are public too. To add a single store instance under a name without registering a driver, such as in a test, call `CacheManager::add_store` from a `booted` callback.

<a name="clearing-the-cache"></a>
## Clearing the Cache

The `cache:clear` command flushes the default store, or a store by name:

```shell
cargo run -- cache:clear
cargo run -- cache:clear reports
```

> [!NOTE]
> The `memory` store lives inside each process, so clearing it from a command only clears the command's own, empty store.

<a name="testing"></a>
## Testing

The skeleton's tests use the `memory` store, and every test gets a fresh application, so each test starts with an empty cache. Use the cache in tests just as you would in your application:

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
