# Redis

- [Introduction](#introduction)
- [Configuration](#configuration)
    - [Clusters](#clusters)
- [Running commands](#running-commands)
    - [Choosing a connection](#choosing-a-connection)
    - [Other commands and return types](#other-commands-and-return-types)
- [Pipelines and transactions](#pipelines-and-transactions)
- [Lua scripts](#lua-scripts)
- [Blocking commands](#blocking-commands)
- [Pub / Sub](#pubsub)
- [Lost connections](#lost-connections)
- [Managing connections at runtime](#managing-connections-at-runtime)
- [Events](#events)

<a name="introduction"></a>
## Introduction

[Redis](https://redis.io) is an in-memory key-value store whose values can be strings, hashes, lists, sets, sorted sets, and streams. Laravel Omega gives you named Redis connections, configured like [database connections](database.md), on top of the [`redis`](https://docs.rs/redis) crate.

Redis support is the `redis` Cargo feature. It's off by default, so add it to your `Cargo.toml`:

```toml
[dependencies]
laravel-omega = { path = "../omega-framework", features = ["redis"] }
```

Without the feature, the `laravel::redis` module doesn't exist.

Laravel Omega re-exports the `redis` crate as `laravel::redis::client`, so you use the same version the framework does.

The [cache](cache.md#the-redis-store) and [sessions](session.md#redis-sessions) can keep their data in Redis too, with the `redis` cache store and session driver.

<a name="configuration"></a>
## Configuration

Your application's Redis settings live in `config.redis`. It defines two connections: `default`, which `redis::connection()` uses, and `cache`. By default, `cache` uses a separate database, so clearing the cache doesn't erase application data. Both read the same environment variables:

| Connection | URL | Database, when the URL doesn't name one |
| --- | --- | --- |
| `default` | `REDIS_URL`, or `redis://127.0.0.1:6379` | `REDIS_DB`, or 0 |
| `cache` | `REDIS_URL`, or `redis://127.0.0.1:6379` | `REDIS_CACHE_DB`, or 1 |

```ini
REDIS_URL=redis://127.0.0.1:6379
REDIS_DB=0
REDIS_CACHE_DB=1
```

The URL holds everything else: `redis://` connects over TCP, `rediss://` over TLS, and `redis+unix:///run/redis.sock` over a Unix socket. Put credentials in the URL, as in `rediss://app:secret@redis.internal:6380`. Percent-encode the characters that mean something in a URL, such as `@`, `:`, `/`, and `#`, so the password `p@ss` becomes `p%40ss`.

A database in the URL, such as the `2` in `redis://redis.internal:6379/2` or `redis+unix:///run/redis.sock?db=2`, applies to both connections, and Laravel Omega ignores `REDIS_DB` and `REDIS_CACHE_DB`. The cache then shares that database with your application's data. In a config file, a connection's `database` replaces the database in its URL.

To add a connection, write a config file:

```rust
// src/config/redis.rs
use laravel::config::Env;
use laravel::config::redis::{ConnectionConfig, Redis};

pub fn config(env: &Env) -> Redis {
    let mut redis = Redis::from_env(env);

    redis.add_connection("reports", ConnectionConfig::new("redis://reports.internal:6379").database(2));

    redis
}
```

Then assign it in `src/config/mod.rs` with `config.redis = redis::config(env);`. `add_connection` replaces any existing connection with the same name, and `redis.connections` is an ordinary map.

Each connection has two timeouts:

| Setting | Default | Meaning |
| --- | --- | --- |
| `connect_timeout` | 1 second | How long opening the connection may take |
| `response_timeout` | 5 seconds | How long a command may wait for its response. `None` waits indefinitely |

Debug output redacts each connection's URL, which may contain a password.

TLS connections use [rustls](https://github.com/rustls/rustls) with its `ring` crypto provider. The first Redis connection installs `ring` as the default provider for the whole process, unless your application installed one first. To use another provider, such as `aws-lc-rs`, install it in `main` before the application starts.

<a name="clusters"></a>
### Clusters

For a [Redis Cluster](https://redis.io/docs/latest/operate/oss_and_stack/management/scaling/), list some of its nodes. The client discovers the rest:

```rust
redis.add_connection("sessions", ConnectionConfig::cluster([
    "redis://10.0.0.1:6379",
    "redis://10.0.0.2:6379",
]));
```

A cluster only has database 0, so setting another database is an error. Commands that touch several keys, and transactions, must keep their keys in one hash slot. Use a hash tag, such as `{user:42}:name` and `{user:42}:email`, to place keys together. Cluster connections don't support [blocking commands](#blocking-commands) or [Pub / Sub](#pubsub) yet.

<a name="running-commands"></a>
## Running commands

Import the `Commands` trait, then call any Redis command as a method on a connection:

```rust
use laravel::redis::{self, Commands};

redis::connection()?.set("name", "Taylor").await?;

let name = redis::connection()?.get("name").await?;
let names = redis::connection()?.lrange("names", 5, 10).await?;
```

Each method returns a fixed Rust type: `get` returns `Option<String>`, `lrange` returns `Vec<String>`, `incr` returns `isize`, `exists` returns `bool`, and `hgetall` returns a `HashMap<String, String>`. A missing key is `None` or an empty collection, not an error. Commands that take a lifetime have their own methods, such as `set_ex(key, value, seconds)` and `expire(key, seconds)`.

Redis stores strings, so serialize structured values yourself, for example as JSON:

```rust
redis.set(key, serde_json::to_string(&settings)?).await?;

let settings: Option<Settings> = redis.get(key).await?.map(|json| serde_json::from_str(&json)).transpose()?;
```

<a name="choosing-a-connection"></a>
### Choosing a connection

`redis::connection()` returns the default connection, and `redis::named` returns one by name:

```rust
let visits = redis::named("cache")?.incr("visits", 1).await?;
```

Looking up a connection never opens it. Its first command does, and that's when connection errors surface. Every lookup of a name returns a handle to the same connection, which sends the commands of every request over one socket. Lookups are cheap, so look connections up where you use them. Connections you [replace at runtime](#managing-connections-at-runtime) then take effect.

Command methods take `&mut self`. A connection returned by a lookup satisfies that, and so does a `let mut` binding:

```rust
let mut redis = redis::named("reports")?;
redis.hset("report:42", "status", "done").await?;
redis.expire("report:42", 3600).await?;
```

Handlers and services can also inject `Inject<laravel::redis::RedisManager>` and call `redis.connection()` or `redis.named("cache")`. Code that holds the application, such as a `booted` hook, uses `app.resolve::<RedisManager>().await`.

<a name="other-commands-and-return-types"></a>
### Other commands and return types

The `Commands` methods cover Redis's commands with the most common return type. For another return type, such as bytes, call the method through `client::AsyncCommands`, which lets you choose:

```rust
use laravel::redis::client::{self, AsyncCommands};

let mut redis = redis::connection()?;
let avatar: Option<Vec<u8>> = AsyncCommands::get(&mut redis, "avatar:42").await?;
```

For a command that has no method, build it with `command`, add its arguments with `arg`, and await it:

```rust
let info: String = redis.command("CLIENT").arg("INFO").await?;
```

Like `pipeline`, `command` decodes the reply into the type you give it. Write `let () =` when you don't need the reply.

<a name="pipelines-and-transactions"></a>
## Pipelines and transactions

The `transaction` method runs commands in one transaction, with Redis's `MULTI` and `EXEC`, so no other client's command runs between them. Add the commands in the closure, and the method returns their results:

```rust
use laravel::redis;

let (user_visits, total_visits): (i64, i64) = redis::connection()?
    .transaction(|tx| {
        tx.incr("user_visits", 1).incr("total_visits", 1);
    })
    .await?;
```

Redis runs the commands only once it receives the whole transaction, so one command can't use another's result. Use a [Lua script](#lua-scripts) for that.

The `pipeline` method sends many commands in one round trip. Redis runs them in order, but other clients' commands may run between them. Mark a command with `ignore` to leave its result out:

```rust
let () = redis::connection()?
    .pipeline(|pipe| {
        for i in 0..1000 {
            pipe.set(format!("key:{i}"), i).ignore();
        }
    })
    .await?;
```

Both methods decode their results into the type you give them, such as a tuple with one element for each command that isn't ignored. Rust can't infer that type on its own, so write `let () =` when you don't need any results.

<a name="lua-scripts"></a>
## Lua scripts

A Lua script runs on the server as a single, atomic operation, and it can read values while it runs. Pass the script to `eval`, then add keys with `key` and other values with `arg`. The script reads them as `KEYS` and `ARGV`. This script increments a counter, and increments a second counter once the first passes five:

```rust
use laravel::redis;

let counter: i64 = redis::connection()?
    .eval(r#"
        local counter = redis.call("incr", KEYS[1])

        if counter > 5 then
            redis.call("incr", KEYS[2])
        end

        return counter
    "#)
    .key("first-counter")
    .key("second-counter")
    .await?;
```

Each call sends the script's SHA-1 hash, and sends the whole script only when the server hasn't cached it yet. See the [Redis documentation](https://redis.io/docs/latest/develop/programmability/eval-intro/) for more on scripting.

<a name="blocking-commands"></a>
## Blocking commands

Redis answers a connection's commands in order, and every lookup of a name shares one connection. A blocking command such as `BLPOP` would make every other command on that connection wait. A `WATCH` on the shared connection would also apply to other requests' transactions. Run these commands on a dedicated connection instead:

```rust
use laravel::redis::{self, Commands};

let mut worker = redis::connection()?.dedicated().await?;

let job = worker.blpop("queue:default", 5.0).await?; // Option<[String; 2]>
```

`dedicated` opens a new connection to the same server and database, without a response timeout. It closes when you drop it. It doesn't reconnect, so a `WATCH` can't be lost without an error. If it fails, open another one.

<a name="pubsub"></a>
## Pub / Sub

Redis can publish messages on named channels to every client that subscribes to them. Use `publish` on any connection to send a message:

```rust
use laravel::redis;

redis::connection()?.publish("orders", OrderShipped { id: 42 }).await?;
redis::connection()?.publish("news", "We're open").await?;
```

`publish` sends strings, numbers, booleans and fieldless enum variants as they are, so subscribers in any language read them as plain text. It sends structs, maps and collections as JSON. The message can be any type that implements Serde's `Serialize`. `publish` returns the number of subscribers that received the message.

Subscribing takes a connection of its own, so `subscribe` opens one and returns its messages as a stream. A subscriber runs until you stop it, so subscribe from a [console command](console.md):

```rust
use laravel::stream::StreamExt;
use laravel::redis;

let mut messages = redis::connection()?.subscribe("orders").await?;

while let Some(message) = messages.next().await {
    let order: OrderShipped = message.json()?;
}
```

Each `Message` has these methods:

| Method | Returns |
| --- | --- |
| `channel()` | The channel the message was published on |
| `pattern()` | The pattern it matched, for a pattern subscription, or `None` |
| `body()` | The message's bytes, as published |
| `text()` | The message as text |
| `json::<T>()` | The message deserialized from JSON |

Pass a slice, such as `&["orders", "refunds"]`, to subscribe to several channels. Dropping the stream unsubscribes and closes its connection. `psubscribe` subscribes to every channel that matches a pattern:

```rust
let mut messages = redis::connection()?.psubscribe("users.*").await?;
```

If a subscription loses its connection, it reconnects and subscribes to the same channels again. It tries for up to 30 seconds, waiting longer after each failed attempt, up to 5 seconds. If it can't reconnect in that time, the stream ends, and so does your `while let` loop. Each attempt logs a warning. Redis doesn't keep messages for subscribers, so any message published while the subscription reconnects is lost. For messages that must arrive, use a list or a stream instead.

<a name="lost-connections"></a>
## Lost connections

A connection is lost when its socket closes, such as when Redis restarts. It's also lost when the server answers `READONLY`, which a primary does after a failover demotes it to a replica. The command that was running fails. The next command opens a new connection, which looks up the host again and selects the same database, so it reaches the new primary. If Redis is unreachable, opening the connection tries three more times, waiting up to a second between attempts, before the command fails.

Commands that are safe to run twice run once more on the new connection instead of failing. Those are reads, such as `GET`, `MGET`, `EXISTS`, `HGETALL`, `LRANGE`, `SMEMBERS`, `ZRANGE`, and `TTL`. They're also the writes that store the same values again: `SET` without options, `MSET`, and `HMSET`. Laravel Omega never repeats any other write, pipeline, transaction, or script, because the first attempt may already have run.

<a name="managing-connections-at-runtime"></a>
## Managing connections at runtime

You can add or replace connections while the application runs, such as from a `booted` callback:

```rust
use laravel::Application;
use laravel::config::redis::ConnectionConfig;
use laravel::redis::RedisManager;

Application::configure().booted(|app| async move {
    app.resolve::<RedisManager>().await.add_connection(
        "reports",
        ConnectionConfig::new("redis://reports.internal:6379"),
    );

    Ok(())
});
```

Requests and commands can call `redis::manager().add_connection(...)`. Lookups after that use the new configuration. Connections you looked up before keep working with the old one, and it closes once you drop them. `manager.purge(name)` gives future lookups a new connection with the same configuration.

<a name="events"></a>
## Events

Redis connections dispatch [events](events.md) from `laravel::redis::events`:

| Event | Dispatched when |
| --- | --- |
| `CommandExecuted` | A command, pipeline, or transaction succeeds, after any safe internal replay |
| `CommandFailed` | An operation fails with a transport or server error |

`CommandExecuted` carries the connection name, command, binary parameters, and duration. `CommandFailed` carries that metadata in `operation` and the original Redis error. Errors converting a successful reply into your requested Rust type do not emit `CommandFailed`.

The dispatch timestamp and optional invocation ID are available through `event.metadata()`. This [metadata](events.md#event-metadata) is captured after the driver operation finishes, before background listeners run.

Register listeners through `with_events`:

```rust
use laravel::Application;
use laravel::event::Event;
use laravel::redis::events::CommandExecuted;

let app = Application::configure().with_events(|events, _| {
	events.listen(|event: Event<CommandExecuted>| async move {
		tracing::debug!(connection = %event.connection, command = %event.command, duration = ?event.duration);
	});
}).create();
```

Listeners use best-effort background delivery. Laravel Omega reports each listener error or unwinding panic and continues with later listeners, without changing command results. Events require an application context and a Tokio runtime. Delivery is not durable and stops accepting events during shutdown. No connection lock is held while listeners run. Use an event fake for deterministic assertions.

Redis notifications follow the [built-in event contract](events.md#built-in-events). They ignore event-level and listener-level after-commit deferral, even when the surrounding database transaction later rolls back.

A pipeline or transaction emits one event with `command` set to `PIPELINE`, not one event for each command. Its entire packed RESP payload is one binary parameter. A failed batch may have executed some commands.

Safe internal replay emits only one final event, with a duration that includes both attempts. Scripts may issue several driver operations, such as loading a missing script before retrying it. Each driver operation is observed. Dedicated raw driver connections and subscription sockets do not emit these events.

Parameters may contain passwords, keys, or application data. Redact them before logging. Parameter snapshots are only allocated when a listener or fake observes the event type.
