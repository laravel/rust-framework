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

For a Unix socket, use a URL such as `unix:///run/redis.sock`. Its database comes from a `db` query, as in `unix:///run/redis.sock?db=2`, which also wins for both connections. Without one, `REDIS_DB` and `REDIS_CACHE_DB` apply. A password can be a `pass` query. A `REDIS_URL` that isn't a valid Redis URL stops the application from starting, as other [invalid values](configuration.md#invalid-values) do.

The cache keeps values on the `cache` connection and locks on `default`, so [flushing the cache](cache.md#removing-items) leaves locks, unless the URL puts both in one database. Sessions use `default`. `REDIS_CACHE_CONNECTION`, `REDIS_CACHE_LOCK_CONNECTION` and `SESSION_CONNECTION` choose other connections.

<a name="connections"></a>
### Connections

To add a connection, such as one on another database, add it to `config.redis.connections` in a config file:

```rust
let mut reports = config.redis.connections["default"].clone();
reports.database = 2;
config.redis.connections.insert("reports".to_owned(), reports);
```

Passwords are redacted when the configuration is printed with `{:?}`, including a password in a URL or its `pass` query.

<a name="tls"></a>
### TLS

A `rediss://` URL connects with TLS. The server's certificate is checked against your operating system's trusted certificates. To trust a private certificate authority, such as a managed Redis's, point `SSL_CERT_FILE` at its PEM file, or `SSL_CERT_DIR` at a directory of them. Those certificates replace the system's, rather than adding to them:

```shell
SSL_CERT_FILE=/etc/ssl/redis-ca.pem REDIS_URL=rediss://redis.internal:6380 cargo run
```

TLS uses [rustls](https://docs.rs/rustls) with its `aws-lc-rs` crypto provider, the one Laravel Omega's default features already build. Laravel Omega doesn't install a provider: rustls uses `aws-lc-rs` when it's the only one compiled in, or the process default when your application installs one. If your application compiles in another provider too, such as `ring`, rustls can't choose, so install one with `CryptoProvider::install_default` before the first TLS connection.

Building `aws-lc-rs` compiles C code. Without Inertia, the `redis` feature is what brings it in. On macOS and Linux a C compiler is enough: Xcode's command line tools, or `gcc` or `clang`. CMake is only needed for unusual targets and builds.

<a name="running-commands"></a>
## Running Commands

`laravel::redis::connection` returns a connection by name. Run commands with redis-rs's `AsyncCommands`, which includes its stream, geospatial and ACL commands, or build any command with `cmd`:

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

Nothing connects when the application starts, so it boots, and serves routes that don't need Redis, while Redis is down. Each connection opens on its first command, and commands that need it at the same moment share one attempt. Once open, a connection that drops reconnects on its own.

A connection attempt that fails to reach the server isn't kept, so the next command tries again. A failure from the server itself, such as a wrong password or a database it doesn't have, is kept until the application restarts.

The timeouts are fixed, rather than configured:

- a connection attempt is tried 4 times, waiting up to 2 seconds each, with pauses of about 150, 390 and 610 milliseconds between them;
- a command waits up to 5 seconds for its response.

So a refused connection fails in about 1.2 seconds, and a host that never answers in about 9.

When an open connection is reset in the middle of a read, the cache and session stores try the read once more: getting values, a lock's owner, the rate limiter's count and a session. A timeout or a refused connection isn't tried again, since connecting already made 4 tries. Writes and scripts are never tried again, because they may already have run: a repeated rate-limiter hit would count twice.
