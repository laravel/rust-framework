# Session

- [Introduction](#introduction)
    - [Configuration](#configuration)
- [Interacting With the Session](#interacting-with-the-session)
    - [Retrieving Data](#retrieving-data)
    - [Storing Data](#storing-data)
    - [Flash Data](#flash-data)
    - [Deleting Data](#deleting-data)
    - [Regenerating the Session ID](#regenerating-the-session-id)
- [Session Stores of Your Own](#session-stores-of-your-own)

<a name="introduction"></a>
## Introduction

Sessions keep a user's data across requests, such as a shopping cart or a message after a redirect. Laravel Omega can keep the data in an encrypted cookie, files or a store of your own.

Sessions are started by the `StartSession` middleware, which the `web` [middleware group](middleware.md#middleware-groups) includes, so every route in your web route file has one. API routes are stateless, and have none.

<a name="configuration"></a>
### Configuration

Your application's session configuration is the `session` section of its [configuration](configuration.md). The `driver` option defines where session data will be stored for each request:

- `cookie`, the default, keeps sessions in an encrypted cookie, so they need no storage;
- `file` keeps sessions in `storage/framework/sessions`;
- `memory` keeps sessions in memory, and is primarily used during testing.

Sessions last for `SESSION_LIFETIME` minutes of inactivity, 120 by default. Cookie sessions are always encrypted: a request whose session cookie is excepted from [`EncryptCookies`](cookies.md#excluding-cookies-from-encryption) fails rather than trust a cookie the browser could write. `SESSION_ENCRYPT=true` also encrypts the data stored by other drivers.

Browsers ignore cookies larger than 4 KB, and encryption makes a cookie session's cookie almost twice the size of its data, so the `cookie` driver suits small sessions. Laravel Omega logs a warning when a session's cookie gets close to the limit; when you see it, switch to another driver.

> [!NOTE]
> A database session driver will arrive with Laravel Omega's database layer. Until then, you may [write a store of your own](#session-stores-of-your-own).

<a name="interacting-with-the-session"></a>
## Interacting With the Session

Like PHP Laravel's `$request->session()`, the session is reached through the request, in handlers and middleware alike:

```rust
use laravel::Request;

pub async fn show(request: Request) -> laravel::Result<String> {
    let name: Option<String> = request.session()?.get("name");

    Ok(format!("Hello, {}", name.as_deref().unwrap_or("stranger")))
}
```

The `web` group starts a session by default; other routes need `StartSession` to have one. `session()` returns a `Result` because the middleware may not have run, such as on a default `api` route or in global middleware before the `web` group. Without a session, it returns a server error explaining what is missing. To check for a session instead, use `request.session().is_ok()`.

`StartSession` saves changes after the handler returns, before the response body is sent. Make session changes before returning a streamed response; changes made while it streams won't be saved.

<a name="retrieving-data"></a>
### Retrieving Data

The `get` method deserializes a value into the type you ask for, and returns `None` when it isn't there. Keys use "dot" notation to reach into nested data:

```rust
let name: Option<String> = session.get("name");
let theme: Option<String> = session.get("settings.theme");
let cart: Vec<u64> = session.get("cart.items").unwrap_or_default();
```

To determine if an item is present in the session, use `has`, which is `false` for `null` values, or `exists`, which is `true` even then:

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
### Storing Data

To store data in the session, use `put`. Any `Serialize` value can be stored:

```rust
session.put("name", "Taylor");
session.put("cart.items", vec![1, 2, 3]);
```

<a name="flash-data"></a>
### Flash Data

Use `flash` for data needed on the next request only, such as a short-lived status message:

```rust
session.flash("status", "Task was successful!");

Ok(Redirect::back())
```

Or, flash it as part of the redirect, with [`with`](responses.md#redirecting-with-flashed-session-data):

```rust
Ok(Redirect::back().with("status", "Task was successful!"))
```

If you need to persist your flash data for several requests, you may use the `reflash` method, which keeps all of the flash data for an additional request. If you only need to keep specific flash data, use `keep`:

```rust
session.reflash();
session.keep(&["status", "error"]);
```

To store flash data for the current request only, use `now`:

```rust
session.now("status", "Task was successful!");
```

<a name="deleting-data"></a>
### Deleting Data

The `forget` method removes a piece of data from the session. To remove all data from the session, use `flush`:

```rust
session.forget("name");
session.flush();
```

<a name="regenerating-the-session-id"></a>
### Regenerating the Session ID

Regenerate the session ID when a user logs in to prevent session fixation:

```rust
session.regenerate()?;
```

When a user logs out, use `invalidate`, which removes all data from the session and gives it a new ID:

```rust
session.invalidate()?;
```

The session also holds the user's [CSRF token](csrf.md), available as `session.token()`. Both methods give the session a new token, and `regenerate_token` replaces just the token.

Until it's regenerated or invalidated, a session keeps its ID, `session.id()`, from one request to the next, whichever driver keeps it.

<a name="session-stores-of-your-own"></a>
## Session Stores of Your Own

If none of the built-in drivers fit your needs, such as when you'd like to keep sessions in Redis, implement the `laravel::session::SessionStore` trait. It is the storage contract, analogous to Laravel Classic's `SessionHandlerInterface`:

| Method | Contract |
| --- | --- |
| `read(id, lifetime)` | Return the opaque stored payload as `Some(String)`, or `None` for a missing or expired session. Storage failures return an error. |
| `write(id, payload, lifetime)` | Persist the payload and refresh its lifetime. Storage failures return an error. |
| `destroy(id)` | Remove the session. An already-missing session succeeds. |
| `collect_garbage(lifetime)` | Optionally remove expired sessions. The default does nothing; failures are logged without failing the request. |

The first three methods are required. All methods are asynchronous. Stores must be `Send + Sync + 'static` because they are shared across concurrent requests. Laravel Omega handles serialization, optional encryption, cookies, IDs and flash data; return payloads unchanged. Session IDs are 40 ASCII letters and digits, so they're safe to use in keys and file names. There are no `open` or `close` methods: construction belongs to the container and cleanup follows Rust ownership.

### Example: Cloudflare Workers KV

The following example sketches a package using a **hypothetical** `cloudflare_kv::Client`. This is not an existing SDK API or a production-ready driver. Assume the client is `Send + Sync`, supports async `get`, `put` with a TTL, and idempotent `delete`, and returns errors that convert into `laravel::Error`. A real package would adapt its chosen SDK's authentication, namespace bindings, expiration limits and error types.

> [!WARNING]
> [Workers KV is eventually consistent](https://developers.cloudflare.com/kv/concepts/how-kv-works/#consistency): writes and deletes are not guaranteed to be immediately visible, even at the location making them. It is not suitable when sessions require immediate read-after-write consistency or immediate invalidation, such as security-sensitive logout flows. This example illustrates the extension API, not a recommendation to use KV for authentication sessions.

Start with the package's configuration and storage implementation:

```rust
use std::sync::Arc;
use std::time::Duration;

use cloudflare_kv::Client as KvClient;
use laravel::config::{Config, Env};
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;
use laravel::session::SessionStore;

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

    async fn write(&self, id: &str, payload: String, lifetime: Duration) -> laravel::Result<()> {
        self.client.put(&format!("{}{id}", self.prefix), payload, lifetime).await?;
        Ok(())
    }

    async fn destroy(&self, id: &str) -> laravel::Result<()> {
        self.client.delete(&format!("{}{id}", self.prefix)).await?;
        Ok(())
    }
}
```

The hypothetical client expires keys using the lifetime passed to `put`, so `read` relies on expiration and this store uses the default no-op `collect_garbage`. Stores without automatic expiration must check age in `read` and implement garbage collection, which Laravel Omega runs according to the session's `lottery` setting.

Register the client and store as ordinary singletons. The store factory resolves the client; the named driver factory resolves the store:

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

Add the provider and, if needed, override its typed configuration:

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

Select the driver through the environment:

```dotenv
SESSION_DRIVER=cloudflare-kv
KV_SESSION_NAMESPACE=sessions
```

The named factory receives `laravel::container::Resolver`, the same resolver used by singleton factories. It can access final configuration through `app.config()` and resolve services asynchronously. `Arc<S>` implements `SessionStore` whenever `S` does, so the factory returns the existing singleton without copying or rebuilding it. Only the selected named factory runs, once during application boot, before provider `boot` hooks. An unregistered name fails `.try_create()`; a factory error or missing service fails `.boot()`. Serving and test requests boot automatically. All registered singletons still build during boot, as usual; register services conditionally if an unused driver's dependencies should not be built.

Names are case-insensitive. Later registrations replace earlier ones, including built-in drivers; the application's `with_sessions` callbacks run after every provider's `register`. To select a custom driver in Rust rather than the environment, use `Driver::Custom("cloudflare-kv".to_owned())` or `"cloudflare-kv".parse::<Driver>()?`. `Driver` is cloneable, but not `Copy`, because it owns custom names.

You can also tell `StartSession` to use a store directly, overriding the selected store:

```rust
use laravel::session::StartSession;

.with_middleware(|middleware, _| {
    middleware.replace(StartSession::with_store(laravel::session::MemoryStore::default()));
})
```

This overrides request storage, but does not remove the selected backend's container binding or skip its boot-time construction. Laravel Omega's own stores, `FileStore` and `MemoryStore`, are built on the same trait.
