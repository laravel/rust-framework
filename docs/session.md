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
- `array` keeps sessions in memory, and is primarily used during testing.

Sessions last for `SESSION_LIFETIME` minutes of inactivity, 120 by default. Cookie sessions are always encrypted. `SESSION_ENCRYPT=true` also encrypts the data stored by other drivers.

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

<a name="session-stores-of-your-own"></a>
## Session Stores of Your Own

If none of the built-in drivers fit your needs, such as when you'd like to keep sessions in Redis, implement the `laravel::session::SessionStore` trait. It is the storage contract, analogous to Laravel Classic's `SessionHandlerInterface`:

| Method | Contract |
| --- | --- |
| `read(id, lifetime)` | Return the opaque stored payload as `Some(String)`, or `None` for a missing or expired session. Storage failures return an error. |
| `write(id, payload, lifetime)` | Persist the payload and refresh its lifetime. Storage failures return an error. |
| `destroy(id)` | Remove the session. An already-missing session succeeds. |
| `collect_garbage(lifetime)` | Optionally remove expired sessions. The default does nothing; failures are logged without failing the request. |

The first three methods are required. All methods are asynchronous. Stores must be `Send + Sync + 'static` because they are shared across concurrent requests. Omega handles serialization, optional encryption, cookies, IDs and flash data; return payloads unchanged. There are no `open` or `close` methods: construction belongs to the container and cleanup follows Rust ownership.

A Redis implementation would have this shape (the Redis operations below are a sketch, not a supplied driver):

```rust
use std::time::Duration;

use laravel::session::SessionStore;

pub struct RedisStore {
    // A connection pool...
}

impl SessionStore for RedisStore {
    async fn read(&self, id: &str, lifetime: Duration) -> laravel::Result<Option<String>> {
        // GET session:{id}
    }

    async fn write(&self, id: &str, payload: String, lifetime: Duration) -> laravel::Result<()> {
        // SET session:{id} payload EX lifetime
    }

    async fn destroy(&self, id: &str) -> laravel::Result<()> {
        // DEL session:{id}
    }
}
```

Stores that expire data themselves, like Redis, don't need to clean up expired sessions. Stores that don't, like files, also implement `collect_garbage`, which Laravel Omega calls now and then, as the session's `lottery` setting decides.

Register your `RedisStore` as a normal singleton using `with_services` or a provider's `register` hook. It can resolve the application's Redis client or pool just like any other service. Then register a named factory that resolves the store, and select it with `SESSION_DRIVER=redis`:

```rust
.with_sessions(|sessions, _| {
    sessions.extend("redis", |app| async move {
        app.resolve::<RedisStore>().await
    });
})
```

The factory receives `laravel::container::Resolver`, the same resolver used by singleton factories. It can access final configuration through `app.config()` and resolve services asynchronously. `Arc<S>` implements `SessionStore` whenever `S` does, so the factory can return the existing singleton without copying or rebuilding it. Only the selected named factory runs, once during application boot, before provider `boot` hooks. An unregistered name fails `.try_create()`; a factory error or missing service fails `.boot()`. Serving and test requests boot automatically. All registered singletons still build during boot, as usual; register services conditionally if an unused driver's dependencies should not be built.

Here is a complete package registration example using Omega's `FileStore`, so no Redis library or undefined constructor is needed. A Redis package follows the same pattern with its own config and `SessionStore` implementation:

```rust
use std::path::PathBuf;

use laravel::config::{Config, Env};
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;
use laravel::session::{Drivers, FileStore};

#[derive(Clone)]
pub struct PackageSessionConfig {
    pub directory: PathBuf,
}

pub struct PackageSessionProvider;

impl ServiceProvider for PackageSessionProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.set(PackageSessionConfig {
            directory: env.get::<String>("PACKAGE_SESSION_PATH")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("storage/framework/package-sessions")),
        });
    }

    fn register(&self, app: &mut Registrar) {
        app.singleton(|app| async move {
            let config = app.config();
            let directory = &config.section::<PackageSessionConfig>().directory;

            Ok(FileStore::new(config.app.base_path.join(directory)))
        });
    }

    fn sessions(&self, sessions: &mut Drivers, _: &Config) {
        sessions.extend("package-files", |app| async move {
            app.resolve::<FileStore>().await
        });
    }
}

let app = laravel::Application::configure()
    .with_providers(|providers| {
        providers.add(PackageSessionProvider);
    })
    .with_config(|config, _| {
        config.session.driver = "package-files".parse().unwrap();
        config.section_mut::<PackageSessionConfig>().directory = "storage/custom-sessions".into();
    })
    .create();
```

Names are case-insensitive. Later registrations replace earlier ones, including built-in drivers; the application's `with_sessions` callbacks run after every provider's `sessions` hook. To select a custom driver in Rust rather than the environment, use `Driver::Custom("redis".to_owned())` or `"redis".parse::<Driver>()?`. `Driver` is cloneable, but no longer `Copy` because it owns custom names.

You can also tell `StartSession` to use a store directly, overriding the selected store:

```rust
use laravel::session::StartSession;

.with_middleware(|middleware, _| {
    middleware.replace(StartSession::with_store(laravel::session::ArrayStore::default()));
})
```

This overrides request storage, but does not remove the selected backend's container binding or skip its boot-time construction. Laravel Omega's own stores, `FileStore` and `ArrayStore`, are built on the same trait.
