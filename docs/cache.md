# Cache

- [Introduction](#introduction)
- [Configuration](#configuration)
    - [Drivers](#drivers)
    - [Failing over](#failing-over)
    - [The database cache table](#the-database-cache-table)
    - [Pruning expired entries](#pruning-expired-entries)
    - [The Redis store](#the-redis-store)
- [Using the cache](#using-the-cache)
    - [Retrieving items](#retrieving-items)
    - [Storing items](#storing-items)
    - [Counters](#counters)
    - [Retrieve and store](#retrieve-and-store)
    - [Stale while revalidate](#stale-while-revalidate)
    - [Removing items](#removing-items)
    - [Memoizing reads](#memoizing-reads)
- [Atomic locks](#atomic-locks)
    - [Managing locks](#managing-locks)
    - [Managing locks across processes](#managing-locks-across-processes)
    - [Refreshing locks](#refreshing-locks)
    - [The database lock table](#the-database-lock-table)
- [Values and expiration](#values-and-expiration)
- [Custom drivers](#custom-drivers)
    - [Several stores, one driver](#several-stores-one-driver)
- [Clearing the cache](#clearing-the-cache)
- [Testing](#testing)
- [Events](#events)

<a name="introduction"></a>
## Introduction

Some of the work your application does is slow or expensive to repeat on every request, like a report that takes a few seconds to compute or an API that limits how often you call it. You can cache the result and serve it from the cache on later requests.

Laravel Omega's cache has any number of named stores, and each store uses a driver such as `memory` or `database`. The `laravel::cache` helpers use the default store:

```rust
use laravel::cache;
use laravel::time::ToSpan;

let user: Option<User> = cache::get("user:42").await?;

cache::put("user:42", &user, 5.minutes()).await?;
```

<a name="configuration"></a>
## Configuration

The cache's configuration names the default store, the key prefix, and the stores themselves. You set it with these environment variables:

| Field | Variable | Default |
| --- | --- | --- |
| `default` | `CACHE_STORE` | `memory` |
| `prefix` | `CACHE_PREFIX` | the app's name, as `my_app_cache_` |
| `stores["database"]` connection | `DB_CACHE_CONNECTION` | the default database connection |
| `stores["database"]` table | `DB_CACHE_TABLE` | `cache` |
| `stores["database"]` lock connection | `DB_CACHE_LOCK_CONNECTION` | the store's connection |
| `stores["database"]` lock table | `DB_CACHE_LOCK_TABLE` | `cache_locks` |
| `stores["redis"]` connection | `REDIS_CACHE_CONNECTION` | `cache` |
| `stores["redis"]` lock connection | `REDIS_CACHE_LOCK_CONNECTION` | `default` |

Laravel Omega defines `memory`, `database`, `redis`, `null`, and `failover` stores by default. As with [database connections](database.md#configuration), you choose the store names, and several stores can use the same driver with different settings. The skeleton defines its stores in `src/config/cache.rs`, where you can add your own:

```rust
use laravel::config::Env;
use laravel::config::cache::{Cache, DatabaseStore, RedisStore, StoreConfig};

pub fn config(env: &Env) -> Cache {
    let mut cache = Cache::from_env(env);

    cache.add_store("memory", StoreConfig::Memory);
    cache.add_store("database", DatabaseStore::from_env(env));
    cache.add_store("redis", RedisStore::from_env(env));
    cache.add_store("null", StoreConfig::Null);
    cache.add_store("failover", StoreConfig::failover(["database", "memory"]));

    cache.add_store("reports", DatabaseStore::new().connection("reporting").table("report_cache"));

    cache
}
```

`DatabaseStore::new()` uses the default database connection with the `cache` and `cache_locks` tables. The `connection`, `table`, `lock_connection`, and `lock_table` methods change these settings, and `DatabaseStore::from_env` reads them from the `DB_CACHE_*` variables above. `add_store` replaces any store with the same name.

The prefix applies to every store, so applications that share a store don't read each other's keys. A store's name isn't part of its keys, so two stores that use the same table share their values.

> [!NOTE]
> The default store must exist once the application boots. If `CACHE_STORE` names a store that doesn't exist, the application stops before it serves a request or runs a command. Laravel Omega creates each store on first use, and no store connects to its backend until you read or write a value, so an unreachable cache server never stops the application from booting.

<a name="drivers"></a>
### Drivers

| Driver | Keeps values |
| --- | --- |
| `memory` | In the application's memory, for as long as it runs. Each application and process has its own memory store, so tests never share values. |
| `database` | In a table, through a [database connection](database.md). Every process and server that uses the table shares the values. |
| `redis` | In Redis, through a [Redis connection](redis.md). Every process and server that uses the connection shares the values. See [The Redis store](#the-redis-store). |
| `failover` | In the first of several other stores that works. See [Failing over](#failing-over). |
| `null` | Nowhere. Every read misses, `add` stores nothing, and `remember` always runs its callback. |

The `memory` store is the default because it needs no setup. An application server is one long-running process, so the `memory` store caches across requests. Use the `database` or `redis` store when several processes or servers need to share values.

To turn caching off, set `cache.default = String::from("null")` in your config file. `CACHE_STORE=null` doesn't work, because `null` counts as an unset value for every environment variable.

<a name="failing-over"></a>
### Failing over

A `failover` store tries other stores by name, in order. When an operation fails on the first store, for example because its database is down, the operation runs on the next store, so your cache keeps working through an outage:

```rust
cache.add_store("failover", StoreConfig::failover(["database", "memory"]));
```

```dotenv
CACHE_STORE=failover
```

Every operation starts with the first store again, so the failover store uses the first store as soon as it recovers. When every store fails, the operation returns the last store's error. After a fallback succeeds, Laravel Omega logs a warning and schedules a best-effort background `CacheFailedOver` [event](#events) for each newly failing store. Operations do not wait for these listeners, so a slow observer does not delay access to an acquired lock.

Laravel Omega doesn't copy values and locks between stores. Anything written to the fallback during an outage is invisible once the first store is back. So either fail over to a store that all your servers share, or accept that each server caches and locks on its own during an outage.

A failover store can list only configured stores, and it can't lead back to itself. Either mistake stops the application from starting.

<a name="the-database-cache-table"></a>
### The database cache table

The `database` driver needs a table, and Laravel Omega doesn't create it for you. Create the table with the schema for your database. If you changed `DB_CACHE_TABLE`, use your table name:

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

Keys include the prefix and must fit the `key` column. You can qualify the table name with its schema, such as `cache.entries`. The name can contain only letters, digits, and underscores.

A store without its own `connection` uses whichever connection is the default at the time of each operation, so a scoped default from [`db::using_connection`](database.md#laziness-and-dynamic-connections) applies to it. Cache queries never join a transaction you have open. Reads can use a [read replica](database.md#read-and-write-connections) unless the connection is sticky, but `add` and counters always read from the writer.

<a name="pruning-expired-entries"></a>
### Pruning expired entries

The `database` store removes an expired value when it reads it, but a key that's never read again would stay in the table. So the store prunes expired values and locks for you in a [background task](tasks.md), and you don't need to schedule anything. At most once an hour, after a write, one process takes a [lock](#atomic-locks) and deletes expired rows in batches. Requests never wait for the prune, and only one server prunes at a time. The store clears a large backlog over several hours. If a prune fails, the store logs a warning and tries again later.

You can change the interval, or turn pruning off, in the store's configuration:

```rust
use laravel::time::ToSpan;

cache.add_store("database", DatabaseStore::from_env(env).prune_every(15.minutes()));
cache.add_store("reports", DatabaseStore::new().table("report_cache").without_pruning());
```

The `cache:prune` command deletes every expired value and lock from a store at once. Use it to clear a backlog, or [schedule](scheduling.md) it for stores that don't prune automatically:

```shell
cargo run -- cache:prune
cargo run -- cache:prune reports
```

<a name="the-redis-store"></a>
### The Redis store

The `redis` store keeps values on the `cache` [Redis connection](redis.md#configuration) and locks on the `default` connection. It needs the `redis` Cargo feature. With the feature on, select the store:

```dotenv
CACHE_STORE=redis
```

`REDIS_CACHE_CONNECTION` and `REDIS_CACHE_LOCK_CONNECTION` name other connections. In a config file, `RedisStore::new()` uses the default connections, and its `connection` and `lock_connection` methods change them:

```rust
cache.add_store("reports", RedisStore::new().connection("reports"));
```

Keys include the cache prefix. Redis deletes expired values itself, so the store has nothing to prune.

Flushing the store runs Redis's `FLUSHDB`, which deletes every key in the connection's database, whoever wrote it. For that reason, the `cache` connection has a database of its own. Locks live on the `default` connection, so flushing the cache keeps them. If the `cache` and `default` connections share a database, as they do when `REDIS_URL` names one, flushing the cache also deletes your application's Redis data and releases every lock.

Without the `redis` feature, every operation on the store fails, so a [failover store](#failing-over) moves on to its next store.

<a name="using-the-cache"></a>
## Using the cache

The helpers in `laravel::cache` use the default store. To use another store, pass its name to `cache::store`, which returns a `Repository` with the same methods:

```rust
use laravel::cache;

let reports = cache::store("reports")?;
let report: Option<Report> = reports.get("monthly").await?;
```

`cache::store` doesn't connect to the store's backend, and an unknown name is an error. Handlers, commands, and services can also inject the `CacheManager`:

```rust
use laravel::cache::CacheManager;
use laravel::container::Inject;

async fn dashboard(cache: Inject<CacheManager>) -> laravel::Result<String> {
    let visits = cache.default_store()?.increment("visits", 1).await?;

    Ok(format!("{} visits", visits.unwrap_or_default()))
}
```

Like `laravel::config()`, the helpers need the application's [context](context.md), so use them in handlers, commands, scheduled tasks, and `Application::scope`. The stores and locks they return need the context too. To use one in another task, start the task with [`laravel::task::spawn`](tasks.md#spawned-tasks) instead of `tokio::spawn`.

<a name="retrieving-items"></a>
### Retrieving items

`get` returns `None` for a missing or expired key, and reads the value as the type you ask for. `has` returns whether a key has a value:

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
### Storing items

`put` stores any value Serde can serialize, for a lifetime such as `5.minutes()` or a `std::time::Duration`. The `5.minutes()` form needs `laravel::time::ToSpan` in scope. Every value has a lifetime, so give a value that rarely changes a long one:

```rust
use laravel::time::ToSpan;

cache::put("user:42", &user, 5.minutes()).await?;
cache::put("settings", &settings, 1.day()).await?;
```

`put_many` stores several values with the same lifetime:

```rust
cache::put_many([("user:1", &taylor), ("user:2", &abigail)], 5.minutes()).await?;
```

`touch` gives an unexpired value a new lifetime without rewriting the value, and returns whether the key had a value:

```rust
cache::touch("report:monthly", 30.minutes()).await?;
```

`add` stores a value only if the key doesn't already have one, and returns whether it stored the value. Every driver checks and writes in one atomic step, so when several requests race, exactly one wins:

```rust
if cache::add("report:monthly:started", true, 10.minutes()).await? {
    // This request generates the report...
}
```

<a name="counters"></a>
### Counters

`increment_or_add` adds to a counter in one atomic step. If the counter is missing or expired, it creates the counter with that amount and lifetime. It returns the new value:

```rust
let hits = cache::increment_or_add("hits:203.0.113.7", 1, 1.minute()).await?;
```

The lifetime applies only when `increment_or_add` creates the counter, so a "hits this minute" counter starts its minute at the first hit. A negative amount counts down, and [`touch`](#storing-items) gives an existing counter a new lifetime.

`increment` and `decrement` change only a counter that exists, and they keep its expiry. They return `None` for a missing or expired key:

```rust
let visits: Option<i64> = cache::increment("visits", 1).await?;
```

Incrementing a value that isn't an integer is an error, and so is going past the range of `i64`.

<a name="retrieve-and-store"></a>
### Retrieve and store

Often you want to retrieve an item, or compute and store it when it's missing. `remember` does both. Its callback returns a `laravel::Result`, so you can use `?` inside it. If the callback returns an error, `remember` returns the error and caches nothing:

```rust
let users: Vec<User> = cache::remember("users", 1.minute(), || async {
    find_active_users().await
}).await?;
```

When several requests miss at the same time, each request runs the callback. If the work must happen only once, use a [lock](#atomic-locks).

<a name="stale-while-revalidate"></a>
### Stale while revalidate

With `remember`, the request that finds the value expired has to wait while the callback recomputes it. `flexible` avoids that wait. It serves a slightly stale value and refreshes it in the background. It takes how long the value stays fresh, and how long it can serve the value stale:

```rust
let stats: Stats = cache::flexible("stats", 5.seconds(), 10.seconds(), || async {
    compute_stats().await
}).await?;
```

For the first five seconds, `flexible` returns the cached value as is. Between five and ten seconds, it returns the stale value right away while a [background task](tasks.md) recomputes it. The task holds a [lock](#atomic-locks), so only one process recomputes the value. After ten seconds the value has expired, and the callback runs before `flexible` returns, as with `remember`.

The callback can run after the response is sent, so it must own what it uses. Move or clone values into it as you would with `tokio::spawn`. Laravel Omega reports background failures instead of returning them.

<a name="removing-items"></a>
### Removing items

`forget` removes a key and returns whether it had a value. `flush` removes every value in the store:

```rust
cache::forget("user:42").await?;

cache::flush().await?;
```

> [!WARNING]
> Flushing ignores the cache prefix. Flushing a `database` store empties its whole table, including other applications' keys if they share the table.

<a name="memoizing-reads"></a>
### Memoizing reads

A request can read the same key several times, for example from a handler and again from a view. `cache::memo()` returns the default store and remembers what it reads for the rest of the request, so only the first read reaches the store:

```rust
let cache = cache::memo()?;

let settings: Option<Settings> = cache.get("settings").await?; // Reads the store...
let settings: Option<Settings> = cache.get("settings").await?; // Doesn't...
```

For another store, use `cache::store("database")?.memo()`. The memo remembers misses too. A write or flush through any repository for the store makes the memo forget its values, so a request always reads its own writes. A value that another process writes shows up only on the next request.

Each request, command, and `Application::scope` remembers its own values, and work spawned with `laravel::task` shares the values of its caller.

<a name="atomic-locks"></a>
## Atomic locks

A lock makes sure that only one process does something at a time. Every process and server that uses a `database` or `redis` store shares its locks. The `memory` store's locks cover only one application. The `null` store's locks always succeed, so they exclude nothing.

<a name="managing-locks"></a>
### Managing locks

`cache::lock` takes a name and how long to hold the lock once acquired. `acquire` tries to take the lock and returns whether it succeeded:

```rust
use laravel::cache;
use laravel::time::ToSpan;

let lock = cache::lock("reports", 10.seconds())?;

if lock.acquire().await? {
    // Lock acquired for 10 seconds...

    lock.release().await?;
}
```

`get` acquires the lock, runs a callback, and releases the lock afterwards, even if the callback fails. If someone else holds the lock, `get` returns `None` without running the callback:

```rust
let sent = cache::lock("invoices", 2.minutes())?
    .get(|| async { send_invoices().await })
    .await?;
```

`block` waits for the lock and tries every 250 milliseconds, unless you set `between_attempts`. If the lock isn't free in time, `block` fails with a `LockTimeout` error:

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

A `LockTimeout` returned from a handler becomes a `423 Locked` response with the message "This resource is busy. Please try again." Like other client errors, Laravel Omega doesn't report it. To inspect the error, call `error.downcast_ref::<LockTimeout>()`, which gives you its `name()` and `wait()`.

Only a lock's owner can `release` it, and an owner can't acquire a lock it already holds. `is_locked` returns whether anyone holds the lock, and `is_owned` returns whether you do. Named stores have locks too, such as `cache::store("database")?.lock("reports", ttl)`.

> [!WARNING]
> Dropping a `Lock`, or panicking while you hold one, doesn't release it. The lock is freed only when its duration runs out, so choose a duration longer than the work it protects, or [refresh](#refreshing-locks) the lock as you go. A zero duration is an error.

<a name="managing-locks-across-processes"></a>
### Managing locks across processes

Sometimes you acquire a lock in one place and release it in another, such as a request that starts work that a background task finishes. Pass the lock's `owner` token along and restore the lock with it:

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
### Refreshing locks

Instead of holding one long lock, you can take a short one and extend it as long-running work makes progress. `refresh` extends the lock by its original duration from now, and `refresh_for` extends it by a duration you pass. Both return `false` if the lock has expired or someone else holds it:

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
### The database lock table

The `database` store keeps locks in their own table, and flushing the cache leaves that table alone. Create the lock table alongside the [cache table](#the-database-cache-table). If you changed `DB_CACHE_LOCK_TABLE`, use your table name:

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
## Values and expiration

The cache stores values as JSON, so you can cache anything that implements `Serialize` and read it back as anything that implements `Deserialize`. A value that can't be read as the type you ask for is an error, not a miss. So when you change a cached struct, flush the cache or change its keys as you deploy. The cache stores `None` like any other value, so `remember` doesn't run again for a callback that returned `None`.

Anywhere the cache takes a lifetime, including locks, you can pass a Jiff span like `30.seconds()` or `1.day()`, or a `Duration`. Calendar units count from `laravel::now()` in UTC. Expiration follows the application's clock, so [time travel](testing.md#time-travel) in tests expires values without waiting. The `redis` store is the exception. Redis expires its values on its own clock, so time travel doesn't affect them. A zero lifetime stores nothing. `put` removes the key, and `add` returns `false`. The `database` driver rounds lifetimes up to whole seconds, and the `redis` driver drops partial milliseconds.

<a name="custom-drivers"></a>
## Custom drivers

A store is any type that implements `laravel::cache::Store`. Its six async methods keep encoded string values by key. The `Repository` handles serialization, prefixes, lifetimes, events, and memoization. Methods like `increment_or_add`, `touch`, `many`, and `put_many` have default implementations built on the required methods, and a store can override them with a single atomic step. `prune` does nothing unless the store overrides it. Locks are optional. To support them, implement `acquire_lock`, `release_lock`, `force_release_lock`, `refresh_lock`, and `lock_owner`. Without them, locking the store is an error.

You register drivers by name, as with [session drivers](session.md#session-stores-of-your-own). A package usually registers its store as a singleton that reads settings from the package's own config section, and the driver's factory resolves that singleton:

```rust
use laravel::config::{Config, Env};
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;

pub struct MemcachedConfig {
    pub server: String,
}

pub struct MemcachedProvider;

impl ServiceProvider for MemcachedProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.set(MemcachedConfig {
            server: env.get("MEMCACHED_SERVER").unwrap_or_else(|| "127.0.0.1:11211".to_owned()),
        });
    }

    fn register(&self, app: &mut Registrar) {
        app.singleton(|app| async move {
            let server = &app.config().section::<MemcachedConfig>().server;
            Ok(MemcachedStore::connect(server).await?)
        });

        app.cache().extend("memcached", |app, _definition| async move {
            app.resolve::<MemcachedStore>().await
        });
    }
}
```

The application then adds the provider, defines a store using the driver, and selects it as usual:

```rust
use laravel::config::cache::{Cache, StoreConfig};

cache.add_store("memcached", StoreConfig::custom("memcached"));
```

```dotenv
CACHE_STORE=memcached
```

The factory receives the same `laravel::container::Resolver` that singleton factories receive. `Arc<S>` implements `Store` whenever `S` does, so the factory can return the shared singleton. A driver's factory runs on its store's first cache operation, once per store, in its own context, like a service's factory. If the factory fails or panics, that operation returns the error, and the next operation calls the factory again. A store whose backend was briefly unreachable recovers without your help. An operation that stops waiting doesn't cancel the factory for other operations. If the factory needs a service whose own factory uses the store, the driver's factory fails with a "depends on itself" error instead of waiting forever.

Driver names are case-insensitive. Later registrations replace earlier ones, including the built-in drivers. The application's `with_cache` callbacks run after every provider's `register`:

```rust
Application::configure().with_cache(|cache, _| {
    cache.extend("memcached", |_app, _definition| async { Ok(MemoryStore::default()) });
});
```

If a store's driver isn't registered, `.try_create()` fails.

<a name="several-stores-one-driver"></a>
### Several stores, one driver

Unlike sessions, an application can have several stores that use one driver, such as two Memcached stores on different servers. Give each store its own settings, of a type that the driver defines:

```rust
#[derive(Debug)]
pub struct MemcachedSettings {
    pub server: String,
}

cache.add_store("memcached", StoreConfig::custom("memcached").settings(MemcachedSettings { server: "10.0.0.1:11211".into() }));
cache.add_store("reports", StoreConfig::custom("memcached").settings(MemcachedSettings { server: "10.0.0.2:11211".into() }));
```

Laravel Omega calls the factory once for each store. Its second argument is a `StoreDefinition`, with the store's `name()`, its `config()`, and `settings::<T>()`, which returns the store's settings:

```rust
app.cache().extend("memcached", |_app, definition| async move {
    let settings = definition.settings::<MemcachedSettings>()?;

    Ok(MemcachedStore::connect(&settings.server).await?)
});
```

If the store has no settings, or settings of another type, `settings` fails, and so does the store's first operation.

`MemoryStore` and `NullStore` are public too. To add a single store instance under a name without registering a driver, for example in a test, call `CacheManager::add_store` from a `booted` callback.

<a name="clearing-the-cache"></a>
## Clearing the cache

The `cache:clear` command flushes the default store, or a store by name:

```shell
cargo run -- cache:clear
cargo run -- cache:clear reports
```

> [!NOTE]
> The `memory` store lives inside each process, so clearing it from a command clears only the command's own empty store.

<a name="testing"></a>
## Testing

The skeleton's tests use the `memory` store, and every test gets a fresh application, so each test starts with an empty cache. Use the cache in tests the same way you use it in your application:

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

Tags, `funnel`, `without_overlapping`, and the file and Memcached stores aren't available yet.

<a name="events"></a>
## Events

The cache dispatches [events](events.md) from `laravel::cache::events` when it reads, writes, and removes values:

| Event | Dispatched when |
| --- | --- |
| `RetrievingKey` | Before reading a key with `get`, `has`, `pull`, or `remember` |
| `RetrievingManyKeys` | Before a batch read with `many` or `flexible`, including only application keys not already memoized |
| `CacheHit` | A key read with `get`, `has`, `many`, `pull`, `remember`, or `flexible` has a value |
| `CacheMissed` | A key read with one of those methods is missing or expired |
| `WritingKey` | Before a single write or conditional `add` attempt, including writes by `remember` and `flexible` |
| `WritingManyKeys` | Before `put_many` writes its batch |
| `KeyWritten` | `put`, `put_many`, `remember`, or `flexible` stores a value, or `add` adds one |
| `KeyWriteFailed` | A store returns `Err` from a write. Batch errors announce each attempted application key |
| `ForgettingKey` | Before a key is removed |
| `KeyForgotten` | `forget`, `pull`, or a zero lifetime removes a key |
| `KeyForgetFailed` | Removal returns `false`, because no unexpired value exists, or `Err` |
| `CacheFlushing` | Before `flush` clears a store |
| `CacheFlushed` | `flush` empties a store |
| `CacheFlushFailed` | A store returns `Err` from `flush` |
| `CacheFailedOver` | A [failover store](#failing-over) successfully uses a fallback after another store fails |

Events carry the store's name and, where applicable, application keys without the cache prefix. Write events carry encoded JSON values and the requested lifetime. Outcome events carry the store operation's duration. Each key in a batch carries the whole batch duration. Events dispatched before an operation have no duration.

Register listeners through `with_events`:

```rust
use laravel::Application;
use laravel::cache::events::CacheMissed;
use laravel::event::Event;

let app = Application::configure().with_events(|events, _| {
	events.listen(|event: Event<CacheMissed>| async move {
		tracing::info!(store = %event.store, key = %event.key, duration = ?event.duration, "Cache miss");
	});
}).create();
```

Counters, nonzero `touch`, locks, memoized reads, and the keys that `flexible` keeps for itself do not dispatch value lifecycle events. Zero lifetimes follow removal events, except `add`, which returns `false` without accessing the store.

An `add` rejected because the key exists emits `WritingKey` without `KeyWritten` or `KeyWriteFailed`. Rejection is not a storage failure. A failed batch may have partially written values. Its failure events describe attempted keys, not a rollback.

Value lifecycle listeners are awaited in registration order. Laravel Omega reports each listener error or unwinding panic and continues with later listeners, without preventing a cache operation or changing its result. Listener latency delays the caller, and cancellation can interrupt delivery. Store errors populate failure events with their messages. When removal returns `false`, `KeyForgetFailed.error` is `None`. Events are only constructed when observed by a listener or fake.

All cache notifications follow the [built-in event contract](events.md#built-in-events). They ignore event-level and listener-level after-commit deferral and observe operations even when the surrounding transaction later rolls back.

`CacheFailedOver` carries `failed_store`, `fallback_store`, and the error message. It fires with a warning only after a fallback returns `Ok`, including a cache miss or rejected conditional add. If every store fails, the operation returns the last error without a failover event.

Unlike value lifecycle events, `CacheFailedOver` listeners run in a best-effort [background task](tasks.md). The operation does not wait for listener completion, and listeners may run after it returns. Listener errors and unwinding panics are reported through the exception handler, and later listeners continue. If background work cannot be admitted, such as during shutdown, the event is skipped without changing the successful fallback result. Delivery is in-process, without durability or retries. Shutdown may cancel listeners at its deadline.

Repeated use of the same fallback does not repeat announcements. Successful operations publish which stores have been announced as failing before scheduling listeners. An all-store outage leaves that state unchanged. Failover listeners may use the same cache without recursively announcing the same outage. A skipped notification is not retried until recovery and a new failure make the store newly failing again.
