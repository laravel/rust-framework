# Cache

- [Introduction](#introduction)
- [Configuration](#configuration)
    - [Redis](#redis)
- [Retrieving Items](#retrieving-items)
- [Storing Items](#storing-items)
- [Remembering Values](#remembering-values)
- [Stale While Revalidate](#stale-while-revalidate)
- [Removing Items](#removing-items)
- [Other Stores](#other-stores)
- [Atomic Locks](#atomic-locks)
- [Stores of Your Own](#stores-of-your-own)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

Some work is expensive to repeat: a count over a large table, a response from another service, a rendered fragment. The cache keeps the result for a while, so the next request can read it back.

Laravel Omega keeps values as JSON in the store `CACHE_STORE` names. Anything that implements `Serialize` can be stored, and you read it back as the type you ask for. The `laravel::cache` helpers use the default store:

```rust
use laravel::time::ToSpan;

let users = laravel::cache::remember("users.count", 10.minutes(), || async {
    count_users().await
})
.await?;
```

The helpers find your application through the [context](context.md) when their futures are awaited, so they work in handlers, middleware and `Application::scope`. Awaited with no application running, they panic.

<a name="configuration"></a>
## Configuration

The cache configuration is the `cache` section. `CACHE_STORE` chooses the store:

- `file`, the default, keeps each value in a file under `storage/framework/cache/data`;
- `array` keeps values in memory, and loses them when the process exits. Each application has its own, and expired values are swept now and then so memory doesn't grow while it runs. It is the store to use in tests, and it's fine for a single process, but each process has its own copy;
- `null` keeps nothing. Every read misses, which turns the cache off. Locks are always acquired;
- `redis` keeps values in [Redis or Valkey](#redis), shared by every process and server that uses it. It needs the `redis` feature.

`CACHE_STORE=null` reads as unset, as other `null` environment values do, so it does not select the null store. The default, `file`, is used instead. Select the null store in a config file:

```rust
use laravel::config::cache::Driver;

config.cache.store = Driver::Null;
```

The file store's directory is `config.cache.path`. It is not read from the environment. A relative path is resolved from the application's [base path](configuration.md#the-base-path). An absolute path is used as given.

Every process using the directory, such as several servers on one host or a console command beside the server, shares the cache: each change takes an OS file lock on the directory's `.lock` file, so they take turns. Keep the directory on a local disk, or a filesystem with working file locks: an NFS mount without locking would let processes race.

The file store removes an expired value when it's next read, and sweeps expired files in the background now and then, so values that are never read again, such as the rate limiter's counts for clients that don't come back, don't pile up on disk. The sweep runs after a number of changes that grows with the directory, so its cost per change stays constant, and it removes each file with the directory locked, after checking again that it's still expired. For a busy site, or several servers, [Redis](#redis) is the better store.

Database, Memcached and DynamoDB stores are not here yet. Until then, you may [write a store of your own](#stores-of-your-own).

<a name="redis"></a>
### Redis

The `redis` store needs Laravel Omega's `redis` feature, and uses the connections described in [Redis](redis.md). Values live on the `cache` connection, in database 1 by default. Locks live on the `default` connection, in database 0:

| Field | Variable | Default |
| --- | --- | --- |
| `prefix` | `CACHE_PREFIX` | your app's name as a slug, plus `-cache-`, such as `my-app-cache-` |
| `redis.connection` | `REDIS_CACHE_CONNECTION` | `cache` |
| `redis.lock_connection` | `REDIS_CACHE_LOCK_CONNECTION` | `default` |

A value is kept at `{prefix}{key}`, so `users.count` is `my-app-cache-users.count`. A lock is kept at `{prefix}lock:{name}`, so a lock never overwrites a value of the same name. Values are JSON, so you can read them with `redis-cli`.

`flush` runs `FLUSHDB` on the cache connection: it removes everything in that database, including other applications' keys and keys without your prefix. Give the cache a database of its own. Locks survive a flush because they're on another connection. If both connections use the same database, such as when the URL's path selects one, or both connections name the same database, a flush removes locks too, and Redis sessions on that database.

The time to live is kept to the millisecond, rounded up, so it never becomes zero. One longer than about 146 million years is kept with no expiry, as is a rate limiter window that long. Redis expires keys on its own clock: see [Testing](#testing).

<a name="retrieving-items"></a>
## Retrieving Items

`get` deserializes the value at a key into the type you ask for. It returns `None` when the key is missing or expired. A value that is not that type is an error, not `None`:

```rust
let greeting: Option<String> = laravel::cache::get("greeting").await?;
let visits: Option<u64> = laravel::cache::get("visits").await?;
```

`many` reads several keys in order, with `None` for each that is missing or expired. Every value is the same type:

```rust
let values: Vec<Option<u64>> = laravel::cache::many(&["visits", "sign-ins"]).await?;
```

`has` is true when a key has a value, and `missing` is the opposite. Neither checks the value's type:

```rust
if laravel::cache::has("visits").await? {
    // ...
}
```

`pull` returns the value and forgets the key. The value is removed before it's decoded, so a value that isn't the type you ask for is gone, and `pull` returns the error. In Redis, `pull` is one atomic `GETDEL`, so when callers pull a key at once, only one receives the value. The other stores read and then forget the key, so callers racing on them can both receive it:

```rust
let greeting: Option<String> = laravel::cache::pull("greeting").await?;
```

<a name="storing-items"></a>
## Storing Items

`put` keeps a value for a time. The time is a `Duration`, a span such as `10.minutes()`, or the moment it expires. Spans and moments are measured from [`laravel::now()`](time.md), so they follow [time travel](testing.md#time-travel) and the application's timezone. A time with nothing left forgets the key instead of storing it. `put` returns whether the value was kept:

```rust
use std::time::Duration;

use laravel::time::ToSpan;

laravel::cache::put("greeting", "Hello", Duration::from_secs(60)).await?;
laravel::cache::put("visits", &1, 10.minutes()).await?;
laravel::cache::put("report", &report, laravel::now().checked_add(1.day())?).await?;
```

`put_many` keeps several values for the same time. The values share one type:

```rust
laravel::cache::put_many([("a", 1), ("b", 2)], 10.minutes()).await?;
```

`add` keeps a value only when the key is missing or expired, and does it atomically, so processes racing to add the same key agree on one. It returns whether this call kept the value. A time with nothing left keeps nothing and returns `false`:

```rust
let kept = laravel::cache::add("lockout", &true, 1.minute()).await?;
```

`forever` keeps a value until something forgets it:

```rust
laravel::cache::forever("settings", &settings).await?;
```

`increment` adds to the integer at a key and returns the result. The amount is an explicit `by`. A missing key starts at zero and is then kept until it is forgotten. A key that already has a value keeps its expiry. The value must be an integer. `decrement` subtracts:

```rust
let visits = laravel::cache::increment("visits", 1).await?;
let visits = laravel::cache::decrement("visits", 1).await?;
```

`touch` gives an existing value a new time to live, and returns whether there was one. A time with nothing left forgets the key:

```rust
laravel::cache::touch("visits", 10.minutes()).await?;
```

<a name="remembering-values"></a>
## Remembering Values

`remember` returns the value at a key or, when it is missing, calls your closure, stores what it returns, and gives you that. The closure returns a `Result`.

Requests that miss the same key at the same moment, such as a burst just after it expires, share one computation: the first runs the closure, and the rest wait for it and read what it stored. If it fails, or the store keeps nothing, each runs its own closure. This happens within one process. Several processes or servers can still compute the same value at once; for a value that's expensive everywhere, use [`flexible`](#stale-while-revalidate), or take a [lock](#atomic-locks) around the work:

```rust
let users = laravel::cache::remember("users.count", 10.minutes(), || async {
    count_users().await
})
.await?;
```

A cached value that isn't the type you ask for, such as one cached before you added a field to the struct, is treated as missing: `remember` computes it again, replaces it and logs a warning, so a deploy that changes a cached type doesn't fail requests until the old values expire. `get` still returns the error, and `flexible` behaves like `remember`.

`remember_forever` is the same, kept until the key is forgotten:

```rust
let settings = laravel::cache::remember_forever("settings", || async {
    load_settings().await
})
.await?;
```

<a name="stale-while-revalidate"></a>
## Stale While Revalidate

`flexible` serves a cached value and refreshes it in the background once it is stale, which is PHP Laravel's `Cache::flexible`. You give two durations, both from when the value was computed: how long it's fresh, and how long it's kept, which must be the longer.

While the value is fresh, it is returned as it is. After `fresh`, until `stale`, the stale value is returned and the closure refreshes it in the background. One process at a time runs that refresh. After `stale`, or when there is no value, the closure runs before the value is returned, as with `remember`.

The closure and the value must be safe to send to another task, because the refresh may run in the background. It runs in the current context, so it can use the application's helpers. An error from a background refresh is [reported](errors.md). It is not returned to the caller, who already received the stale value:

```rust
use std::time::Duration;

let users = laravel::cache::flexible(
    "users.count",
    (Duration::from_secs(5), Duration::from_secs(10)),
    || async { count_users().await },
)
.await?;
```

<a name="removing-items"></a>
## Removing Items

`forget` removes one key and returns whether there was a value. `flush` removes every value in the store, including values other parts of the application keep there. Locks aren't values, so a held lock stays held. [In Redis](#redis), `flush` clears the whole cache database:

```rust
laravel::cache::forget("visits").await?;
laravel::cache::flush().await?;
```

From the command line, `cargo run -- cache:clear [store]` flushes a store and `cargo run -- cache:forget <key> [store]` forgets a key: see [Clearing the Cache](console.md#clearing-the-cache).

<a name="other-stores"></a>
## Other Stores

`store` returns another store's cache, with the same methods as the helpers. The argument is a `Driver`, not a string:

```rust
use laravel::config::cache::Driver;

laravel::cache::store(Driver::Array).forever("draft", &draft).await?;
```

`Cache::new` wraps a store you built yourself. Clones share the store:

```rust
use laravel::cache::{Cache, FileStore};

let cache = Cache::new(FileStore::new("/var/cache/reports"));
cache.put("greeting", "Hello", 10.minutes()).await?;
```

<a name="atomic-locks"></a>
## Atomic Locks

A lock lets processes that share a store take turns, for work that must not run twice at once. `lock` names the lock and how long it's held if it's never released, or `None` for a lock that's held until it's released. Each lock has an owner, a random token, so only the owner that acquired it can release it.

`acquire` returns a guard, or `None` when another owner holds the lock. Dropping the guard releases the lock, so an early return or a `?` can't leave it held:

```rust
use std::time::Duration;

if let Some(guard) = laravel::cache::lock("reports", Duration::from_secs(10)).acquire().await? {
    // This owner holds the lock until `guard` is dropped.
    guard.release().await?;
}
```

A dropped guard releases the lock in a background task, and a failure there is [reported](errors.md). Awaiting `release` instead tells you whether it worked.

`run` acquires the lock, runs the closure, and releases the lock when the closure finishes, including when it returns an error. It returns `None` when another owner holds the lock, and the closure doesn't run:

```rust
let processed = laravel::cache::lock("processing", Duration::from_secs(10))
    .run(|| async {
        // ...
        Ok(())
    })
    .await?;
```

`block` waits for the lock, trying every 250 milliseconds, for up to the duration you give, and returns a guard. The wait uses the system clock, so time travel doesn't shorten it. If the lock isn't acquired in time, the error is a `LockTimeout`:

```rust
use laravel::cache::LockTimeout;

let guard = match laravel::cache::lock("reports", Duration::from_secs(10)).block(Duration::from_secs(5)).await {
    Ok(guard) => guard,
    Err(error) if error.is::<LockTimeout>() => {
        // Someone else still holds it.
        return Ok(());
    }
    Err(error) => return Err(error),
};
```

`refresh` restarts the lock's time to live, while this owner holds it. To hand a held lock to another task or process, such as a queued job, `keep` it: the guard stops releasing it, and you pass on its owner. `restore_lock` rebuilds the lock from the owner, so the other side can release it. A restored lock has no time to live of its own, so its `refresh` makes the lock permanent until it's released. Refreshing a lock with no time to live returns `true` while this owner holds it:

```rust
let owner = guard.keep().owner().to_owned();

// Elsewhere, with the same store:
laravel::cache::restore_lock("reports", &owner).release().await?;
```

On a `Lock`, `is_owned` reports whether this owner holds it, and `force_release` releases it whoever holds it.

The array store's locks are atomic in the process. The file store's are atomic for every process using its directory, through an OS file lock. The Redis store's are atomic for every process using the server: each is one command or Lua script. A store of your own must make its lock methods atomic if processes share it.

<a name="stores-of-your-own"></a>
## Stores of Your Own

Implement `Store` and pass it to `Cache::new`. Values arrive already serialized, as JSON, so an integer is its digits and the store can increment it in place. Expiring values always have a time to live above zero. The cache forgets a value put with none left before the store sees it.

`add`, `increment`, `hit`, and the lock methods must be atomic. Processes that share the store race on them. A store such as Redis does each in one command. `many` and `put_many` have defaults that call `get` and `put` once per key. `pull` defaults to `get` and then `forget`. `decrement` defaults to `increment` by the negative amount. The `Store` trait's documentation shows each method against the Redis command it maps to.

<a name="testing"></a>
## Testing

The skeleton's test factory sets `CACHE_STORE=array`, so tests keep values in memory and do not share them with other applications. Set that store yourself when a test builds an application:

```rust
use laravel::config::Env;
use laravel::time::ToSpan;

let app = Application::configure()
    .with_env(Env::from_iter([("CACHE_STORE", "array")]))
    .create();

app.scope(laravel::cache::put("greeting", "Hello", 10.minutes())).await.unwrap();
app.travel(11.minutes());

let greeting: Option<String> = app.scope(laravel::cache::get("greeting")).await.unwrap();
assert!(greeting.is_none());
```

Time travel moves the clock the array and file stores use, so a TTL expires without waiting. The same clock moves the rate limiter's windows. `block` is the exception: it waits on the system clock.

The Redis store is another exception. Redis expires keys on the server's clock, which `travel` and `freeze_time` don't move, and the rate limiter's remaining time comes from the server too. To test expiry against Redis, use real times to live and wait them out. A check that the value is still there needs at least a second of life left: a burst of TLS handshakes can stall the server long enough to expire a shorter key. Then wait past that time, with a margin:

```rust
use std::time::Duration;

app.scope(laravel::cache::put("greeting", "Hello", Duration::from_secs(1))).await.unwrap();
tokio::time::sleep(Duration::from_millis(1500)).await;

assert!(app.scope(laravel::cache::missing("greeting")).await.unwrap());
```
