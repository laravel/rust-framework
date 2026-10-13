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
    - [Example: Cloudflare Workers KV](#example-cloudflare-workers-kv)

<a name="introduction"></a>
## Introduction

Since HTTP is stateless, sessions give you a way to remember things about a user across requests, such as the contents of a shopping cart or a status message after a redirect. Laravel Omega can keep session data in an encrypted cookie, in files, or in a store of your own.

Sessions are started by the `StartSession` middleware. The `web` [middleware group](middleware.md#middleware-groups) includes it, so every route in your web route file has a session. API routes are stateless and have none.

<a name="configuration"></a>
### Configuration

Your application's session configuration is the `session` section of its [configuration](configuration.md). The `driver` option defines where session data will be stored for each request:

- `cookie`, the default, keeps sessions in an encrypted cookie, so they need no storage;
- `file` keeps sessions in `storage/framework/sessions`;
- `memory` keeps sessions in memory, and is primarily used during testing.

Sessions expire after `SESSION_LIFETIME` minutes of inactivity, 120 by default. Cookie sessions are always encrypted, and `SESSION_ENCRYPT=true` encrypts the data stored by the other drivers too. If you [exclude the session cookie from encryption](cookies.md#excluding-cookies-from-encryption), requests fail rather than trust a cookie the browser could have written.

Browsers ignore cookies larger than 4 KB, and encryption makes a session cookie almost twice the size of its data, so the `cookie` driver suits small sessions. Laravel Omega logs a warning when the cookie gets close to the limit. When you see it, switch to another driver.

> [!NOTE]
> There's no database session driver yet. If you'd like to keep sessions in your [database](database.md), you may [write a store of your own](#session-stores-of-your-own).

<a name="interacting-with-the-session"></a>
## Interacting With the Session

As in PHP Laravel, you reach the session through the request, in handlers and middleware alike:

```rust
use laravel::Request;

pub async fn show(request: Request) -> laravel::Result<String> {
    let name: Option<String> = request.session()?.get("name");

    Ok(format!("Hello, {}", name.as_deref().unwrap_or("stranger")))
}
```

`session()` returns a `Result` because `StartSession` may not have run, such as on an `api` route or in global middleware that runs before the `web` group. In that case, `?` turns it into a server error explaining what's missing. To simply check whether there's a session, use `request.session().is_ok()`.

> [!NOTE]
> The session is saved after your handler returns, before the response body is sent. If you return a streamed response, make your session changes first. Changes made while it streams aren't saved.

<a name="retrieving-data"></a>
### Retrieving Data

The `get` method deserializes a value into the type you ask for, returning `None` when it isn't there. Keys may use "dot" notation to reach into nested data:

```rust
let name: Option<String> = session.get("name");
let theme: Option<String> = session.get("settings.theme");
let cart: Vec<u64> = session.get("cart.items").unwrap_or_default();
```

To determine if an item is present in the session, use `has`. It returns `false` for `null` values, while `exists` returns `true` even then:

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

To store data in the session, use `put`. Any `Serialize` value will do:

```rust
session.put("name", "Taylor");
session.put("cart.items", vec![1, 2, 3]);
```

<a name="flash-data"></a>
### Flash Data

Sometimes you only need data for the next request, such as a status message after a form submission. Use `flash` for that:

```rust
session.flash("status", "Task was successful!");

Ok(Redirect::back())
```

Or flash it as part of the redirect, with [`with`](responses.md#redirecting-with-flashed-session-data):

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

When a user logs out, use `invalidate`, which removes all of the session's data and gives it a new ID:

```rust
session.invalidate()?;
```

The session also holds the user's [CSRF token](csrf.md), available as `session.token()`. Both methods give the session a new token, and `regenerate_token` replaces only the token.

Until it's regenerated or invalidated, a session keeps its ID, `session.id()`, from one request to the next, whichever driver stores it.

<a name="session-stores-of-your-own"></a>
## Session Stores of Your Own

If none of the built-in drivers fit your needs, such as when you'd like to keep sessions in Redis, implement the `laravel::session::SessionStore` trait, Laravel Omega's version of Laravel Classic's `SessionHandlerInterface`:

| Method | Contract |
| --- | --- |
| `read(id, lifetime)` | Return the opaque stored payload as `Some(String)`, or `None` for a missing or expired session. Storage failures return an error. |
| `write(id, payload, lifetime)` | Persist the payload and refresh its lifetime. Storage failures return an error. |
| `destroy(id)` | Remove the session. An already-missing session succeeds. |
| `collect_garbage(lifetime)` | Optionally remove expired sessions. The default does nothing; failures are logged without failing the request. |

The first three methods are required, and all of them are asynchronous. Stores are shared across requests, so they must be `Send + Sync + 'static`. Laravel Omega takes care of serialization, encryption, cookies, IDs and flash data, so your store only saves and returns payloads unchanged. Session IDs are 40 ASCII letters and digits, so they're safe to use in keys and file names.

<a name="example-cloudflare-workers-kv"></a>
### Example: Cloudflare Workers KV

Let's sketch a package that stores sessions with a **hypothetical** `cloudflare_kv::Client`, which supports async `get`, `put` with a TTL, and `delete`, and returns errors that convert into `laravel::Error`. A real package would adapt this to its SDK.

> [!WARNING]
> [Workers KV is eventually consistent](https://developers.cloudflare.com/kv/concepts/how-kv-works/#consistency), so writes and deletes may not be visible right away. That makes it a poor fit for sessions that must be invalidated immediately, such as on logout. This example shows the extension API, not a recommendation.

Start with the package's configuration and store:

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

The driver factory receives the same resolver as singleton factories, so it can read the final configuration with `app.config()` and resolve services. `Arc<S>` implements `SessionStore` whenever `S` does, so returning the resolved singleton is all it takes. Only the selected driver's factory runs, the first time a request uses the session. An unregistered driver name fails `.try_create()`. A failing factory fails that request with a server error, and runs again for the next one.

Driver names are case-insensitive, and a later registration replaces an earlier one, including the built-in drivers. Your application's `with_sessions` callbacks run after every provider's `register`. To select a custom driver in Rust rather than the environment, use `Driver::Custom("cloudflare-kv".to_owned())` or `"cloudflare-kv".parse::<Driver>()?`.

You may also give `StartSession` a store directly, overriding the selected driver:

```rust
use laravel::session::StartSession;

.with_middleware(|middleware, _| {
    middleware.replace(StartSession::with_store(laravel::session::MemoryStore::default()));
})
```

The selected driver is then never built. Laravel Omega's own `FileStore` and `MemoryStore` implement the same trait.
