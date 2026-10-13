# Service Container

- [Introduction](#introduction)
- [The Three Phases](#the-three-phases)
- [Registering Services](#registering-services)
    - [Instances](#instances)
    - [Singletons](#singletons)
    - [Depending on Other Services](#depending-on-other-services)
    - [Replacing a Service](#replacing-a-service)
    - [Trait Contracts](#trait-contracts)
    - [Choosing an Implementation](#choosing-an-implementation)
- [Configuring and Booting Services](#wiring-services-together)
- [Using Services](#using-services)
    - [In Handlers](#in-handlers)
    - [Anywhere Else](#anywhere-else)
    - [Outside the Application](#outside-the-application)
- [Services Are Shared](#services-are-shared)
    - [Changing a Service's State](#changing-a-services-state)
    - [Locks and `.await`](#locks-and-await)
    - [Services That Hold Other Services](#services-that-hold-other-services)
- [When Something Goes Wrong](#when-something-goes-wrong)

<a name="introduction"></a>
## Introduction

The service container is where your application keeps its services: the clients, connection pools and other long-lived values that the rest of your application shares. You register a service once, in `src/app.rs` or a package's [service provider](providers.md), and every handler that needs it can simply ask for it:

```rust
use laravel::container::Inject;

async fn checkout(stripe: Inject<Stripe>) -> laravel::Result<Redirect> {
    stripe.charge(2_000).await?;

    Ok(Redirect::back())
}
```

Services are identified by their type, so there are no string keys to keep in sync.

<a name="the-three-phases"></a>
## The Three Phases

PHP Laravel's container lets you resolve anything at any time. Laravel Omega's works in three phases instead. Each phase hands you a different type, so a step that's wrong for its phase simply doesn't compile:

1. **Register.** Providers declare services on a `Registrar`, then your application's `with_services` callbacks run. Configuration is already final. Nothing is built yet, so nothing can be used yet.
2. **Build.** When the application boots, every service is built once, in the order their dependencies need. A service's factory resolves what it needs from its `Resolver`.
3. **Boot.** Providers, then your application, receive a read-only `Container` of built services to validate them and initialize integrations.

Building every service up front is deliberate. Once the application has booted, every service is ready to use without waiting, and a factory that fails stops startup instead of failing some later request. Every console command boots the application too, even `help` and `route:list`.

<a name="registering-services"></a>
## Registering Services

Your application registers its services in `src/app.rs`, with `with_services`. Packages register theirs in a service provider's `register` method. Both receive a `Registrar`, so registering looks the same in either place.

<a name="instances"></a>
### Instances

If a service is ready to use right away, register the value itself with `instance`:

```rust
Application::configure()
    .with_services(|app| {
        app.instance(HttpClient::new());
    })
```

<a name="singletons"></a>
### Singletons

Most services take some work to build, such as connecting to a database. Register those with `singleton` and an async factory. The factory runs once, when the application boots, and can read the application's final configuration:

```rust
app.singleton(|app| async move {
    let url = &app.config().section::<DatabaseConfig>().url;

    Ok(Database::connect(url).await?)
});
```

The factory returns a `laravel::Result`, so you can use `?`. If it fails, or panics, the application stops booting and the error names the service.

> [!NOTE]
> Booting builds every service, even for a request or command that never uses it. For services that connect to something, prefer a client that connects on first use, such as sqlx's `PgPoolOptions::connect_lazy`. Then commands that never query never connect, and the application can start while the database is still coming up.

<a name="depending-on-other-services"></a>
### Depending on Other Services

A factory resolves the services it depends on with `resolve`. It receives an `Arc<T>`, a shared handle it can store without copying the service, even when the service isn't `Clone`. Services may be registered in any order, since resolving one that isn't built yet builds it first.

```rust
app.singleton(|app| async move {
    let database = app.resolve::<Database>().await?;

    Ok(Mailer::new(database))
});
```

<a name="replacing-a-service"></a>
### Replacing a Service

Registering the same type again replaces it. Your application's `with_services` runs after every provider's `register`, so your application can always swap a package's service for its own:

```rust
.with_services(|app| {
    app.instance(Mailer::fake());
})
```

<a name="trait-contracts"></a>
### Trait Contracts

When a service should be swappable for a different implementation, register it as a trait contract rather than a concrete struct. Consumers then ask for `Inject<dyn Trait>`:

```rust
use std::sync::Arc;
use laravel::prelude::*;

pub trait CacheStore: Send + Sync {
    fn get(&self, key: &str) -> Option<String>;
}

impl ServiceProvider for CacheProvider {
    fn register(&self, app: &mut Registrar) {
        app.singleton_as(|_| async {
            Ok(Arc::new(FileCache::new()) as Arc<dyn CacheStore>)
        });
    }
}

async fn greeting(cache: Inject<dyn CacheStore>) -> String {
    cache.get("greeting").unwrap_or_default()
}
```

`singleton_as` runs once during boot, just like `singleton`. Its factory returns an `Arc<T>` and registers it under `T`, so the service above is `dyn CacheStore`, not `Arc<dyn CacheStore>`.

Your application's `with_services` can then replace the binding with another implementation. If that implementation is a singleton of its own, return its shared handle rather than building it twice:

```rust
.with_services(|app| {
    app.singleton(|app| async move {
        Ok(RedisCache::connect(app.config()).await?)
    });
    app.singleton_as(|app| async move {
        Ok(app.resolve::<RedisCache>().await? as Arc<dyn CacheStore>)
    });
})
```

The package's original factory never runs, and `RedisCache` and `dyn CacheStore` now resolve to the same instance. Registering `RedisCache` alone would **not** replace the contract, since the container never binds the traits a struct implements on its own.

For a value that's ready right away, use `instance_as`:

```rust
app.instance_as(Arc::new(MemoryCache::new()) as Arc<dyn CacheStore>);
```

| Registration | Input or factory result | Container key |
| --- | --- | --- |
| `instance` | `T` | `T` |
| `singleton` | `Result<T>` | `T` |
| `instance_as` | `Arc<T>` | `T` |
| `singleton_as` | `Result<Arc<T>>` | `T` |

Note that `instance(arc)` registers the value's own type, `Arc<T>`. Use the `_as` methods when `T` itself should be the key.

Contracts work everywhere services do: factories, boot hooks, `Application::resolve`, `laravel::resolve`, handlers, console commands, event listeners and scheduled tasks. Cloning an `Inject<dyn Trait>` shares the same service, so the trait doesn't need `Clone`.

The trait must be usable as a trait object, `Send + Sync + 'static`, so the methods you call through it can't have generic type parameters. Async methods need a little help, described next.

#### Async Contracts

Contracts for Redis, databases or HTTP clients often need async methods, but Rust can't yet call native `async fn` trait methods through `dyn Trait`. The `async-trait` crate fills the gap. Laravel Omega doesn't re-export it, so add it to your own dependencies:

```toml
[dependencies]
async-trait = "0.1"
```

Then apply `#[async_trait]` to both the trait and each implementation:

```rust
use std::{collections::HashMap, sync::Arc};
use async_trait::async_trait;
use laravel::{Application, config::Env, container::Inject};

#[async_trait]
trait CacheStore: Send + Sync {
    async fn get(&self, key: &str) -> Option<String>;
}

struct MemoryCache(HashMap<String, String>);

#[async_trait]
impl CacheStore for MemoryCache {
    async fn get(&self, key: &str) -> Option<String> {
        self.0.get(key).cloned()
    }
}

async fn greeting(cache: Inject<dyn CacheStore>) -> String {
    cache.get("greeting").await.unwrap_or_default()
}

let app = Application::configure()
    .with_env(Env::default())
    .with_services(|app| {
        app.singleton_as(|_| async {
            let cache = MemoryCache(HashMap::from([
                ("greeting".to_owned(), "Hello from the cache".to_owned()),
            ]));
            Ok(Arc::new(cache) as Arc<dyn CacheStore>)
        });
    })
    .with_routing(|routing, _| {
        routing.routes(|route| { route.get("/greeting", greeting); });
    })
    .create();
```

`async_trait` rewrites each async method to return a boxed future. If you'd rather not add the dependency, write that return type yourself:

```rust
use std::{future::Future, pin::Pin};

trait CacheStore: Send + Sync {
    fn get<'a>(&'a self, key: &'a str)
        -> Pin<Box<dyn Future<Output = Option<String>> + Send + 'a>>;
}
```

Either way, handlers call `cache.get("greeting").await` as usual.

<a name="choosing-an-implementation"></a>
### Choosing an Implementation

By the time services are registered, the configuration is final, so a provider can decide which services to register at all:

```rust
fn register(&self, app: &mut Registrar) {
    if app.config().section::<TelescopeConfig>().enabled {
        app.instance(Telescope::new());
    }
}
```

To choose between implementations of the same service, choose inside the factory. An enum works well when you know every implementation up front. When others should be able to add their own, use a [trait contract](#trait-contracts):

```rust
pub enum Cache {
    Redis(RedisStore),
    File(FileStore),
}

app.singleton(|app| async move {
    Ok(match app.config().section::<CacheConfig>().driver {
        CacheDriver::Redis => Cache::Redis(RedisStore::connect().await?),
        CacheDriver::File => Cache::File(FileStore::new(app.config().app.storage_path("cache"))),
    })
});
```

<a name="wiring-services-together"></a>
## Configuring and Booting Services

Configure a service completely in its factory, before returning it. The configuration is already final, so the factory sees every provider's defaults and your application's overrides:

```rust
app.singleton(|app| async move {
    let config = app.config().section::<MailConfig>();
    let mut mailer = Mailer::new();
    mailer.set_sender(&config.sender);

    Ok(mailer)
});
```

Once every service is built, each provider's `boot` method receives a `&Container`, followed by your application's `booted` callbacks. Use these hooks to validate services and initialize integrations through their public APIs, not to change their fields:

```rust
Application::configure()
    .booted(|app| {
        app.resolve::<Mailer>().validate()?;

        Ok(())
    })
```

A `booted` callback returns nothing, or a `laravel::Result` when it can fail. An error stops the application from booting.

The container's `resolve` returns an `Arc<T>` and panics with a helpful message when the service isn't registered. Use `try_resolve` to get an `Option` instead. Event listeners aren't registered here, but through [`with_events`](events.md#registering-listeners).

<a name="using-services"></a>
## Using Services

<a name="in-handlers"></a>
### In Handlers

Handlers take an `Inject<T>` argument, which dereferences to the service:

```rust
async fn index(users: Inject<UserRepository>) -> Json<Vec<User>> {
    Json(users.all().await)
}
```

<a name="anywhere-else"></a>
### Anywhere Else

Code without handler arguments, such as [middleware](middleware.md) or the closures given to [`once`](context.md#memoizing-with-once), can use `laravel::resolve`, Laravel Omega's version of PHP Laravel's `app()`:

```rust
pub async fn current_plan() -> Option<Plan> {
    laravel::resolve::<Billing>().current_plan().await
}
```

It returns an `Inject<T>`, just like a handler's argument, which you may keep for as long as you need it. In middleware, that can span the whole request:

```rust
impl Middleware for SignResponses {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let signer = laravel::resolve::<Signer>();

        let mut response = next.run(request).await;
        signer.sign(&mut response);

        Ok(response)
    }
}
```

It works anywhere the application is running: while it handles a request, and inside [`Application::scope`](context.md#working-outside-a-request). Factories and boot hooks run before the application is ready, so they use the `Resolver` or `Container` they're given. Calling `laravel::resolve` there panics with a message saying so, as do helpers built on it, such as `laravel::db::connection`.

<a name="outside-the-application"></a>
### Outside the Application

Code that holds the application itself, rather than running inside it, can ask the application for a service with `resolve`. It's the same instance your handlers get, so a test can seed data through it:

```rust
#[laravel::test]
async fn the_index_lists_posts() {
    let app = app::testing::create();
    app.resolve::<Posts>().await.create("Hello").await;

    app.get("/").await.assert_see("Hello");
}
```

This boots the application if it hasn't booted yet, and panics if it can't or if the service isn't registered. The call itself still happens outside the application, so if the service's methods use helpers such as `laravel::url::route` or `laravel::once`, call it inside [`scope`](context.md#working-outside-a-request) instead.

[Application tests](testing.md#unit-and-application-tests) run in a scope automatically. Give the test an `Application` argument and call `laravel::resolve::<Posts>()` directly.

<a name="services-are-shared"></a>
## Services Are Shared

A service is built once per application, and every request shares it, on many threads at once. `Arc<T>` and `Inject<T>` let you read a service, but not change its fields. In PHP Laravel, a service can change its own properties, since each request has the process to itself. In Laravel Omega, a service that changes as requests use it has to manage that itself.

So keep application-wide infrastructure and settings in services, and pass the current user, tenant and other per-request state into their methods. Don't store them as "current" fields on a shared service.

<a name="changing-a-services-state"></a>
### Changing a Service's State

Give the service fields that can be changed through a shared reference, which Rust calls interior mutability. A number is an atomic, and anything else goes behind a `Mutex`:

```rust
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

pub struct Visits {
    count: AtomicU64,
    recent: Mutex<Vec<String>>,
}

impl Visits {
    pub fn record(&self, path: &str) {
        self.count.fetch_add(1, Ordering::Relaxed);
        self.recent.lock().unwrap().push(path.to_owned());
    }
}
```

`record` takes `&self`, not `&mut self`, so any request can call it. Services that wrap a database pool or an HTTP client usually need none of this, since the pool or client handles it for you. And for settings that never change during requests, simply [configure the service in its factory](#wiring-services-together).

<a name="locks-and-await"></a>
### Locks and `.await`

Lock a `Mutex` only while you change what's behind it, and release it before you `.await`. A handler can't hold the standard library's lock across an `.await`, because the request could resume on another thread. Rust refuses to compile it, but the error is confusingly about the handler: Axum's `Handler` trait "is not satisfied". If you see that error, look for a lock held across an `.await`. The fix is to keep the lock in a block of its own:

```rust
pub async fn track(visits: Inject<Visits>, request: Request) -> laravel::Result<View> {
    {
        let mut recent = visits.recent.lock().unwrap();
        recent.push(request.path().to_owned());
    } // The lock is released here, before anything is awaited.

    let report = build_report().await?;
    // ...
}
```

If you really need to `.await` while holding the lock, use an async lock such as `tokio::sync::Mutex` instead.

<a name="services-that-hold-other-services"></a>
### Services That Hold Other Services

When one service holds another, store the `Arc<T>` its factory [resolves](#depending-on-other-services) in an ordinary field. `Inject<T>` is for handler arguments:

```rust
use std::sync::Arc;

struct Checkout {
    mailer: Arc<Mailer>,
}

app.singleton(|app| async move {
    Ok(Checkout {
        mailer: app.resolve::<Mailer>().await?,
    })
});
```

Cloning an `Arc<T>` gives you another handle to the same service, not a copy. A handler can keep its `Inject<T>` argument the same way, since `.into()` converts it to the `Arc<T>` it holds. There's no need to wrap services in an `Arc` yourself: register `app.instance(Rules::default())`, not `Arc<Rules>`, and resolve `Rules` directly.

The container never builds a struct on its own, so `Checkout` still needs its own registration, even though its fields are services.

<a name="when-something-goes-wrong"></a>
## When Something Goes Wrong

When the application boots, it stops with a clear message if:

- **A service is missing.** "There's no `Database` service, which `Mailer` needs: register it with `app.singleton(..)` or `app.instance(..)`."
- **Services depend on each other in a cycle.** "`A` depends on itself: A → B → A."
- **A factory fails or panics**, naming the service and the provider that registered it, or your application. A panic also says where it happened.
- **A provider's `boot` or your application's `booted` fails**, naming the provider or your application.

The error keeps the original error's type, causes and source location, so typed exception reporters still receive it. A failed service isn't built again: every factory that depends on it receives the original error, and booting again returns the same failure.
