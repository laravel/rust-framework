# Redis

- [Introduction](#introduction)
- [Configuration](#configuration)
    - [Connections](#connections)
    - [TLS](#tls)
- [Running Commands](#running-commands)
- [Connecting and Failures](#connecting-and-failures)

<a name="introduction"></a>
## Introduction

[Redis](https://redis.io) and [Valkey](https://valkey.io) are key-value stores that many applications share between processes and servers. Laravel Omega uses them for the [cache](cache.md#redis), the [rate limiter](rate-limiting.md) and [sessions](session.md#configuration), and gives you the same connections for commands of your own.

Redis support is the optional `redis` feature. Turn it on in your application's `Cargo.toml`:

```toml
[dependencies]
laravel-omega = { path = "../laravel-omega", features = ["redis"] }
```

The client is [redis-rs](https://docs.rs/redis), which `laravel::redis` re-exports, so your application doesn't need its own dependency on it.

<a name="configuration"></a>
## Configuration

Redis connections are the `redis` section of your application's [configuration](configuration.md#the-built-in-sections). There are two, `default` and `cache`, which share an address and differ only in their database:

| Variable | Default |
| --- | --- |
| `REDIS_URL` | none |
| `REDIS_HOST` | `127.0.0.1` |
| `REDIS_PORT` | `6379` |
| `REDIS_USERNAME` | none |
| `REDIS_PASSWORD` | none |
| `REDIS_DB` | `0`, the `default` connection's database |
| `REDIS_CACHE_DB` | `1`, the `cache` connection's database |

When `REDIS_URL` is set, it gives the address instead of `REDIS_HOST` and `REDIS_PORT`, such as `redis://:secret@redis.internal:6379`. A username or password in the URL wins over `REDIS_USERNAME` and `REDIS_PASSWORD`. A database in the URL's path, such as `redis://redis.internal/2`, wins over `REDIS_DB` and `REDIS_CACHE_DB`, so both connections use it. Leave the path off to keep the cache in a database of its own.

The cache keeps values on the `cache` connection and locks on `default`, so [flushing the cache](cache.md#removing-items) leaves locks. Sessions use `default`. `REDIS_CACHE_CONNECTION`, `REDIS_CACHE_LOCK_CONNECTION` and `SESSION_CONNECTION` choose other connections.

<a name="connections"></a>
### Connections

To add a connection, such as one on another database, add it to `config.redis.connections` in a config file:

```rust
let mut reports = config.redis.connections["default"].clone();
reports.database = 2;
config.redis.connections.insert("reports".to_owned(), reports);
```

Passwords are redacted when the configuration is printed with `{:?}`, including a password in a URL.

<a name="tls"></a>
### TLS

A `rediss://` URL connects with TLS. The server's certificate is checked against your operating system's trusted certificates. To trust a private certificate authority, such as a managed Redis's, point `SSL_CERT_FILE` at its PEM file. The certificates in that file replace the system's, rather than adding to them:

```shell
SSL_CERT_FILE=/etc/ssl/redis-ca.pem REDIS_URL=rediss://redis.internal:6380 cargo run
```

TLS uses [rustls](https://docs.rs/rustls). Laravel Omega installs rustls's `ring` provider before the first TLS connection, unless your application already installed a provider of its own.

<a name="running-commands"></a>
## Running Commands

`laravel::redis::connection` returns a connection by name. Run commands with redis-rs's `AsyncCommands`, or build any command with `cmd`:

```rust
use laravel::redis::AsyncCommands;

let mut redis = laravel::redis::connection("default").await?;

let _: () = redis.set_ex("greeting", "Hello", 60).await?;
let greeting: Option<String> = redis.get("greeting").await?;

let size: u64 = laravel::redis::cmd("DBSIZE").query_async(&mut redis).await?;
```

The connection is a redis-rs `ConnectionManager`. Clones share one multiplexed connection, so clone it freely rather than keeping it in a service. Like the [cache helpers](cache.md#introduction), `connection` finds your application when its future is awaited. A name that isn't configured is an error.

Keys aren't prefixed: a command reads and writes exactly the key you give. `CACHE_PREFIX` applies only to the cache.

<a name="connecting-and-failures"></a>
## Connecting and Failures

Nothing connects when the application starts, so it boots, and serves routes that don't need Redis, while Redis is down. Each connection opens on its first command. Requests that need it at the same moment share one attempt, and a failed attempt isn't kept: the next command tries again. Once open, a connection that drops reconnects on its own.

The timeouts are fixed, rather than configured:

- a connection attempt waits up to 2 seconds, and is tried 3 more times, waiting up to 500 milliseconds between tries;
- a command waits up to 5 seconds for its response.

A refused connection fails in about two seconds. A host that never answers can take several connection timeouts.

When a connection drops, the cache and session stores try a read once more: getting values, a lock's owner and the rate limiter's count. Writes and scripts aren't tried again, because they may already have run: a repeated rate-limiter hit would count twice. A failed write is an error.
