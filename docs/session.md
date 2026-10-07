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

Sessions keep a user's data across requests, such as a shopping cart or a message after a redirect. Laravel Omega can keep the data in an encrypted cookie, files, Redis or a store of your own.

Sessions are started by the `StartSession` middleware, which the `web` [middleware group](middleware.md#middleware-groups) includes, so every route in your web route file has one. API routes are stateless, and have none.

<a name="configuration"></a>
### Configuration

Your application's session configuration is the `session` section of its [configuration](configuration.md). The `driver` option defines where session data will be stored for each request:

- `cookie`, the default, keeps sessions in an encrypted cookie, so they need no storage;
- `file` keeps sessions in `storage/framework/sessions`;
- `array` keeps sessions in memory, and is primarily used during testing;
- `redis` keeps sessions in [Redis or Valkey](redis.md), shared by every server. It needs Laravel Omega's `redis` feature.

Sessions last for `SESSION_LIFETIME` minutes of inactivity, 120 by default. Cookie sessions are always encrypted. `SESSION_ENCRYPT=true` also encrypts the data stored by other drivers.

The `redis` driver uses the `default` [connection](redis.md#configuration), or the one `SESSION_CONNECTION` names. A session is kept at `{app}-session:{id}`, where `{app}` is your app's name as a slug, such as `my-app-session:{id}`. The prefix follows `APP_NAME` and can't be set on its own. Sessions don't go through the cache, so `CACHE_PREFIX` doesn't apply, and flushing the cache leaves them unless they share its database. Each write sets the key to expire after the session's lifetime, so Redis removes abandoned sessions itself and the `lottery` doesn't apply.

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

If none of the built-in drivers fit your needs, such as when you'd like to keep sessions in another service, implement the `SessionStore` trait. Here's the shape of a store over a key-value service:

```rust
use std::time::Duration;

use laravel::session::SessionStore;

pub struct KeyValueStore {
    // A connection pool...
}

impl SessionStore for KeyValueStore {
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

Then, tell `StartSession` to use your store:

```rust
use laravel::session::StartSession;

.with_middleware(|middleware, _| {
    middleware.replace(StartSession::with_store(KeyValueStore::new()));
})
```

Laravel Omega's own stores, including `FileStore` and `ArrayStore`, are built on the same trait.
