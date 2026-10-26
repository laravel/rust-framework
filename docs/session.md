# Session

- [Introduction](#introduction)
    - [Configuration](#configuration)
    - [The database session table](#the-database-session-table)
    - [Redis sessions](#redis-sessions)
- [Interacting with the session](#interacting-with-the-session)
    - [Retrieving data](#retrieving-data)
    - [Storing data](#storing-data)
    - [Flash data](#flash-data)
    - [Deleting data](#deleting-data)
    - [Regenerating the session ID](#regenerating-the-session-id)
- [Session stores of your own](#session-stores-of-your-own)
    - [Example: Cloudflare Workers KV](#example-cloudflare-workers-kv)

<a name="introduction"></a>
## Introduction

HTTP is stateless, so sessions remember things about a user across requests, such as the contents of a shopping cart or a status message after a redirect. Laravel Omega can keep session data in an encrypted cookie, in files, in your database, in Redis, or in a store of your own.

The `StartSession` middleware starts sessions. The `web` [middleware group](middleware.md#middleware-groups) includes it, so every route in your web route file has a session. API routes are stateless and have none.

<a name="configuration"></a>
### Configuration

Your application's session configuration is the `session` section of its [configuration](configuration.md). The `driver` option sets where Laravel Omega stores session data:

- `cookie`, the default, keeps sessions in an encrypted cookie, so they need no storage.
- `file` keeps sessions in `storage/framework/sessions`.
- `database` keeps sessions in a table, through your [database](database.md) connection.
- `redis` keeps sessions in [Redis](redis.md). See [Redis sessions](#redis-sessions).
- `memory` keeps sessions in memory and is mainly for testing.

Sessions expire after `SESSION_LIFETIME` minutes of inactivity, 120 by default. Cookie sessions are always encrypted, and `SESSION_ENCRYPT=true` encrypts the data stored by the other drivers too. If you [exclude the session cookie from encryption](cookies.md#excluding-cookies-from-encryption), requests fail instead of trusting a cookie the browser could have written.

Browsers ignore cookies larger than 4 KB, and encryption makes a session cookie almost twice the size of its data, so the `cookie` driver suits small sessions. Laravel Omega logs a warning when the cookie gets close to the limit. When you see it, switch to another driver.

<a name="the-database-session-table"></a>
### The database session table

The `database` driver needs a table, which Laravel Omega doesn't create for you. Create it with the schema for your database:

```sql
-- SQLite and PostgreSQL
CREATE TABLE sessions (
    id VARCHAR(255) NOT NULL PRIMARY KEY,
    user_id BIGINT NULL,
    ip_address VARCHAR(45) NULL,
    user_agent TEXT NULL,
    payload TEXT NOT NULL,
    last_activity BIGINT NOT NULL
);
CREATE INDEX sessions_user_id_index ON sessions (user_id);
CREATE INDEX sessions_last_activity_index ON sessions (last_activity);
```

```sql
-- MySQL and MariaDB
CREATE TABLE sessions (
    id VARCHAR(255) NOT NULL PRIMARY KEY,
    user_id BIGINT NULL,
    ip_address VARCHAR(45) NULL,
    user_agent TEXT NULL,
    payload MEDIUMTEXT NOT NULL,
    last_activity BIGINT NOT NULL,
    INDEX sessions_user_id_index (user_id),
    INDEX sessions_last_activity_index (last_activity)
);
```

Every request with a session writes its row, so each row describes the session as of its latest request:

| Column | Holds |
| --- | --- |
| `id` | The session ID. |
| `user_id` | The ID of the user logged in through the default [session guard](authentication.md#registering-a-guard), or `NULL` for a guest. If your users have UUIDs, make it a `UUID` or `CHAR(36)` column instead. |
| `ip_address` | The client's IP address, as `request.ip()` reports it, through a [trusted proxy](middleware.md#trusting-proxies) when there is one. |
| `user_agent` | The client's `User-Agent` header, up to its first 500 characters. |
| `payload` | The session's data as JSON, encrypted when `SESSION_ENCRYPT=true`. |
| `last_activity` | The Unix timestamp of the latest request. |

Together, these let you show users where they're signed in. The indexes speed up finding a user's sessions and deleting expired ones. IP addresses and user agents are personal data, and `SESSION_ENCRYPT` encrypts only the payload, so protect the table as you would any other personal data.

`SESSION_CONNECTION` names the [database connection](database.md#configuration) to use and falls back to the default connection. `SESSION_TABLE` names the table, `sessions` by default. The table name may be qualified by its schema, such as `app.sessions`, and may contain only letters, digits, and underscores. Any other name stops the application from starting. Laravel Omega always reads sessions from the writer, never a [read replica](database.md#read-and-write-connections), so a request sees what the previous one stored, and session queries never join a transaction you have open.

A request updates its session's row only if the row existed when the request read the session. If another request deletes the row in the meantime, such as by logging out, the row stays deleted. The next request with the old session cookie starts a new session.

When a user changes their password with [`update_password`](authentication.md#changing-a-password), Laravel Omega deletes the rows of the user's other sessions. The table then lists only the sessions that can still log the user in.

Laravel Omega treats a session that has been idle longer than `SESSION_LIFETIME` as missing. Its row stays in the table until cleanup. On 2 in 100 requests, the `lottery` setting's default, the request first deletes every expired session and then runs as usual.

<a name="redis-sessions"></a>
### Redis sessions

The `redis` driver needs the `redis` Cargo feature. With the feature on, select the driver:

```dotenv
SESSION_DRIVER=redis
```

Laravel Omega keeps each session under one key: the [cache prefix](cache.md#configuration) followed by the session ID. `SESSION_CONNECTION` names the [Redis connection](redis.md#configuration) and falls back to the default connection. Unless `REDIS_URL` names a database, the default connection uses a different database from the `cache` connection, so `cache:clear` doesn't sign anyone out.

Every request with a session writes its key again, with a lifetime of `SESSION_LIFETIME`. Redis deletes a session once it has been idle for longer than that, so the driver has no expired sessions to clean up.

<a name="interacting-with-the-session"></a>
## Interacting with the session

Take the session as a handler argument. `Session` is in `laravel::prelude`:

```rust
use laravel::session::Session;

pub async fn show(session: Session) -> String {
    let name: Option<String> = session.get("name");

    format!("Hello, {}", name.as_deref().unwrap_or("stranger"))
}
```

The session works beside other arguments, including `Valid<T>`, which reads the body:

```rust
pub async fn store(session: Session, Valid(login): Valid<Login>) -> laravel::Result<Redirect> {
    session.regenerate()?;
    session.put("email", login.email);

    Ok(Redirect::route(dashboard, ()))
}
```

On a route without a session, such as an `api` route, the request fails with a server error that explains what's missing. Route middleware may take the session as an argument too. Global middleware can't, because they run before the `web` group starts the session. Where there may be no session, call `request.session()`, which returns a `Result`. To check for a session, use `request.session().is_ok()`.

> [!NOTE]
> Laravel Omega saves the session after your handler returns and before it sends the response body. If you return a streamed response, make your session changes first, because Laravel Omega doesn't save changes made while the response streams.

<a name="retrieving-data"></a>
### Retrieving data

The `get` method deserializes a value into the type you ask for, and returns `None` when the key isn't there. Keys may use "dot" notation to reach into nested data:

```rust
let name: Option<String> = session.get("name");
let theme: Option<String> = session.get("settings.theme");
let cart: Vec<u64> = session.get("cart.items").unwrap_or_default();
```

To check whether an item is in the session, use `has`. It returns `false` for `null` values, while `exists` returns `true` even then:

```rust
if session.has("users") {
    // ...
}
```

To retrieve an item and delete it in a single statement, use `pull`:

```rust
let value: Option<String> = session.pull("key");
```

You may also retrieve all of the session's data with `all`.

<a name="storing-data"></a>
### Storing data

To store data in the session, use `put`. It accepts any `Serialize` value:

```rust
session.put("name", "Taylor");
session.put("cart.items", vec![1, 2, 3]);
```

<a name="flash-data"></a>
### Flash data

Sometimes you need data only for the next request, such as a status message after a form submission. Use `flash` for that:

```rust
session.flash("status", "Task was successful!");

Ok(Redirect::back())
```

You can also flash it as part of the redirect with [`with`](responses.md#redirecting-with-flashed-session-data):

```rust
Ok(Redirect::back().with("status", "Task was successful!"))
```

To keep flash data around for one more request, use `reflash`, or `keep` for specific keys:

```rust
session.reflash();
session.keep(&["status", "error"]);
```

To store flash data for the current request only, use `now`:

```rust
session.now("status", "Task was successful!");
```

<a name="deleting-data"></a>
### Deleting data

The `forget` method removes a piece of data from the session. To remove all data from the session, use `flush`:

```rust
session.forget("name");
session.flush();
```

<a name="regenerating-the-session-id"></a>
### Regenerating the session ID

Regenerate the session ID when a user logs in to prevent session fixation:

```rust
session.regenerate()?;
```

The session keeps its data under the new ID. When the response is sent, Laravel Omega destroys the data stored under the old ID, so a cookie that holds the old ID starts an empty session.

When a user logs out, use `invalidate`, which removes all of the session's data and gives it a new ID:

```rust
session.invalidate()?;
```

The session also holds the user's [CSRF token](csrf.md), available as `session.token()`. `regenerate` and `invalidate` both give the session a new token, and `regenerate_token` replaces only the token.

Until it's regenerated or invalidated, a session keeps its ID, `session.id()`, from one request to the next, whichever driver stores it.

<a name="session-stores-of-your-own"></a>
## Session stores of your own

To keep sessions somewhere the built-in drivers don't cover, such as Memcached, implement the `laravel::session::SessionStore` trait:

| Method | Contract |
| --- | --- |
| `read(id, lifetime)` | Return the opaque stored payload as `Some(String)`, or `None` for a missing or expired session. Storage failures return an error. |
| `write(id, payload, lifetime, identity, write)` | Persist the payload and refresh its lifetime. `identity` has the client's `ip_address()` and `user_agent()`, for stores that keep them. `write` is `Write::Existing` when `read` found the session at the start of the request, and `Write::New` otherwise. Storage failures return an error. |
| `destroy(id)` | Remove the session. Destroying a session that's already missing succeeds. |
| `destroy_others(user_id, except)` | Optionally remove the user's sessions other than `except`, after a password change. `user_id` matches what `identity.user_id()` returned when `write` stored the session. The default does nothing. Laravel Omega logs failures without failing the request. |
| `collect_garbage(lifetime)` | Optionally remove expired sessions. The default does nothing. Laravel Omega logs failures without failing the request. |

A request can still be running when another request destroys its session, such as a logout in another tab. When the slower request writes, it stores the destroyed session again unless the store prevents it. If your store can write a key only when the key already exists, use that write for `Write::Existing`. For `Write::New`, create the session or overwrite an expired copy. The `database` driver works this way. The `file`, `memory`, and `redis` drivers always overwrite.

The first three methods are required, and all of them are asynchronous. Stores are shared across requests, so they must be `Send + Sync + 'static`. Laravel Omega handles serialization, encryption, cookies, IDs, and flash data, so your store only saves payloads and returns them unchanged. Session IDs are 40 ASCII letters and digits, so they're safe to use in keys and file names.

<a name="example-cloudflare-workers-kv"></a>
### Example: Cloudflare Workers KV

Let's sketch a package that stores sessions with a hypothetical `cloudflare_kv::Client`, which supports async `get`, `put` with a TTL, and `delete`, and returns errors that convert into `laravel::Error`. A real package would adapt this to its SDK.

> [!WARNING]
> [Workers KV is eventually consistent](https://developers.cloudflare.com/kv/concepts/how-kv-works/#consistency), so writes and deletes may not be visible right away. Eventual consistency makes Workers KV a poor fit for sessions that you must invalidate immediately, such as on logout. This example shows the extension API, not a recommendation.

Start with the package's configuration and store:

```rust
use std::sync::Arc;
use std::time::Duration;

use cloudflare_kv::Client as KvClient;
use laravel::config::{Config, Env};
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;
use laravel::session::{Identity, SessionStore, Write};

#[derive(Clone)]
pub struct KvSessionConfig {
    pub namespace: String,
    pub prefix: String,
}

pub struct KvSessionStore {
    client: Arc<KvClient>,
    prefix: String,
}

impl SessionStore for KvSessionStore {
    async fn read(&self, id: &str, _lifetime: Duration) -> laravel::Result<Option<String>> {
        Ok(self.client.get(&format!("{}{id}", self.prefix)).await?)
    }

    async fn write(
        &self,
        id: &str,
        payload: String,
        lifetime: Duration,
        _identity: &Identity,
        _write: Write,
    ) -> laravel::Result<()> {
        self.client.put(&format!("{}{id}", self.prefix), payload, lifetime).await?;
        Ok(())
    }

    async fn destroy(&self, id: &str) -> laravel::Result<()> {
        self.client.delete(&format!("{}{id}", self.prefix)).await?;
        Ok(())
    }
}
```

The client expires keys using the lifetime passed to `put`, so this store doesn't need `collect_garbage`. A store without automatic expiration should check a session's age in `read` and implement `collect_garbage`, which Laravel Omega runs according to the session's `lottery` setting.

Next, register the client and store as singletons, and register a named driver that resolves the store:

```rust
pub struct KvSessionProvider;

impl ServiceProvider for KvSessionProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.set(KvSessionConfig {
            namespace: env.get("KV_SESSION_NAMESPACE").unwrap_or_else(|| "sessions".to_owned()),
            prefix: env.get("KV_SESSION_PREFIX").unwrap_or_else(|| "session:".to_owned()),
        });
    }

    fn register(&self, app: &mut Registrar) {
        app.singleton(|app| async move {
            let config = app.config().section::<KvSessionConfig>();
            Ok(KvClient::new(&config.namespace)?)
        });

        app.singleton(|app| async move {
            let client = app.resolve::<KvClient>().await?;
            let config = app.config().section::<KvSessionConfig>();

            Ok(KvSessionStore { client, prefix: config.prefix.clone() })
        });

        app.sessions().extend("cloudflare-kv", |app| async move {
            app.resolve::<KvSessionStore>().await
        });
    }
}
```

Add the provider to your application, overriding its configuration if you need to:

```rust
laravel::Application::configure()
    .with_providers(|providers| {
        providers.add(KvSessionProvider);
    })
    .with_config(|config, _| {
        config.section_mut::<KvSessionConfig>().prefix = "my-app:session:".to_owned();
    })
    .create();
```

Then select the driver in your environment:

```dotenv
SESSION_DRIVER=cloudflare-kv
KV_SESSION_NAMESPACE=sessions
```

The driver factory receives the same resolver as singleton factories, so it can read the final configuration with `app.config()` and resolve services. `Arc<S>` implements `SessionStore` whenever `S` does, so the factory can return the resolved singleton. Only the selected driver's factory runs, and only the first time a request uses the session. An unregistered driver name fails `.try_create()`. A failing factory fails that request with a server error, and Laravel Omega runs the factory again for the next request.

Driver names are case-insensitive, and a later registration replaces an earlier one, including the built-in drivers. Your application's `with_sessions` callbacks run after every provider's `register`. To select a custom driver in Rust instead of the environment, use `Driver::Custom("cloudflare-kv".to_owned())` or `"cloudflare-kv".parse::<Driver>()?`.

Laravel Omega's own `FileStore` and `MemoryStore` implement the same trait.
