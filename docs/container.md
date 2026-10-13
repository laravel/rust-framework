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

Services are identified by their type, so there are no string keys to keep in sync, and asking for a service gives you exactly that type.

<a name="the-three-phases"></a>
## The Three Phases

PHP Laravel's container lets you resolve anything at any time. Laravel Omega's works in three phases instead, and each phase gives you a different type, so a step that's wrong for its phase simply doesn't compile:

1. **Register.** Providers declare services on a `Registrar` with final configuration, then the application's `with_services` callbacks run. `try_create` validates and freezes definitions. Nothing is built yet, so nothing can be used yet.
2. **Build.** When the application boots, every service is built once, in the order their dependencies need. A service's factory resolves what it needs from its `Resolver`.
3. **Boot.** Providers, then your application, receive a read-only `Container` of built services to validate them and initialize integrations.

Services are shared from construction onward. Factories and boot hooks resolve `Arc<T>` handles to the same instances handlers receive through `Inject<T>`. Services that need mutable state manage their own synchronization.

The eager container is intentional: every registered singleton builds during asynchronous boot, making synchronous service access ready and catching factory failures at startup. Services may defer opening connections internally, but their factories still run at boot. Every console invocation boots the application, including help, route listing and key generation.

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

Most services take some work to build, such as connecting to a database. Register those with `singleton`, giving it an async factory. The factory runs once, when the application boots, and can read the application's final configuration:

```rust
app.singleton(|app| async move {
    let url = &app.config().section::<DatabaseConfig>().url;

    Ok(Database::connect(url).await?)
});
```

The factory returns a `laravel::Result`, so any error converts with `?`, and a failure stops the application from booting, with the service's name. A panicking factory stops it the same way, with the file and line it panicked at.

Booting builds every service, even for a request or command that never uses one. So for services that connect to something, prefer a client that connects on first use, such as sqlx's `PgPoolOptions::connect_lazy`, as PHP Laravel's database connections do. Then commands that never query never connect, and the application can start while the database is still coming up.

<a name="depending-on-other-services"></a>
### Depending on Other Services

A factory resolves the services it depends on with `resolve`, as everything does. It receives an `Arc<T>`: a shared handle it can store without copying the service, even when the service isn't `Clone`. Services may be registered in any order: resolving one that isn't built yet builds it first.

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

When packages or applications need to replace a service with a different implementation, register a trait contract rather than only a concrete struct. Consumers take `Inject<dyn Trait>` without specifying a box or another shared handle:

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

`singleton_as` runs once during boot, just like `singleton`. Its factory returns `Arc<T>` and registers under `T`, so the example's container key is `dyn CacheStore`, not `Arc<dyn CacheStore>`.

The application's `with_services` can replace that binding with another implementation. If the concrete implementation is already a singleton, return its shared handle as the contract rather than constructing it again:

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

The original contract factory is replaced before construction starts and never runs. Resolving `RedisCache` and `dyn CacheStore` now gives handles to the same instance. Registering `RedisCache` alone does **not** replace a contract binding: Omega does not automatically discover or bind the traits a struct implements.

For a ready shared instance, use `instance_as`:

```rust
app.instance_as(Arc::new(MemoryCache::new()) as Arc<dyn CacheStore>);
```

| Registration | Input or factory result | Container key |
| --- | --- | --- |
| `instance` | `T` | `T` |
| `singleton` | `Result<T>` | `T` |
| `instance_as` | `Arc<T>` | `T` |
| `singleton_as` | `Result<Arc<T>>` | `T` |

The existing value registrations keep their behavior: `instance(arc)` registers the value's type, `Arc<T>`. Use the `_as` methods when the handle's target `T` should be the key. Existing boxed-trait registrations remain valid, but their consumers must still request the matching boxed type.

Trait contracts work throughout the container: factory and boot resolution, `Application::resolve`, `laravel::resolve`, HTTP handlers, console commands, event listeners and scheduled tasks. Cloning `Inject<dyn Trait>` shares the same service; the trait need not implement `Clone` or `Debug`.

The trait must support dynamic dispatch and its object must be `Send + Sync + 'static`. Methods called through the trait object cannot have generic type parameters. Native `async fn` methods also need an adapter to support dynamic dispatch, as shown below. Trait bindings use the same eager construction, dependency-cycle detection and error handling as concrete services.

#### Async Contracts

Contracts for Redis, databases or HTTP clients often need async methods. Rust supports native async trait methods, but they cannot currently be called through `dyn Trait`. The third-party `async-trait` crate lets you write those methods naturally while making the contract compatible with `Inject<dyn Trait>`.

Add it to your application's or package's dependencies; Omega does not require or re-export it:

```toml
[dependencies]
async-trait = "0.1"
```

Apply `#[async_trait]` to both the trait and each implementation. This complete example uses an in-memory implementation of a contract that a network-backed cache could also implement:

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

`async_trait` rewrites each async method to return a boxed future, adding a heap allocation per call. It is a convenience, not container machinery. Without the dependency, write that return type explicitly instead:

```rust
use std::{future::Future, pin::Pin};

trait CacheStore: Send + Sync {
    fn get<'a>(&'a self, key: &'a str)
        -> Pin<Box<dyn Future<Output = Option<String>> + Send + 'a>>;
}
```

Both forms support `cache.get("greeting").await` through `Inject<dyn CacheStore>`.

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

To choose between implementations of the same service, choose inside the factory. An enum works when the implementations form a closed set; a [trait contract](#trait-contracts) lets packages and applications supply additional implementations:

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

Configure a service completely before returning it from its factory. The application's configuration is already final, so a factory sees every provider's defaults and the application's overrides:

```rust
app.singleton(|app| async move {
    let config = app.config().section::<MailConfig>();
    let mut mailer = Mailer::new();
    mailer.set_sender(&config.sender);

    Ok(mailer)
});
```

Once every service is built, each provider's `boot` method receives `&Container`, then your application's `booted` callbacks do. Use these hooks for validation and initialization through the services' public APIs, not for changing their fields:

```rust
Application::configure()
    .booted(|app| {
        app.resolve::<Mailer>().validate()?;

        Ok(())
    })
```

Register event listeners through [`with_events`](events.md#registering-listeners).

A `booted` callback returns nothing, or a `laravel::Result` when it can fail, so it can use `?`. An error stops the application from booting.

The boot container's `resolve` returns `Arc<T>` and panics with a helpful message when the service isn't registered; `try_resolve` returns `None` instead. There is no mutable resolution API: a dependency already held by another service is the same shared instance.

To migrate a mutable boot hook, move settings into configuration or the service's factory, change the hook's argument from `&mut Container` to `&Container`, and keep only validation or explicit integration initialization in the hook. Factories that previously cloned a borrowed service can now store the returned `Arc<T>` directly.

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

Code that has no handler arguments, such as [middleware](middleware.md) or the closures given to [`once`](context.md#memoizing-with-once), uses `laravel::resolve`, PHP Laravel's `app()`:

```rust
pub async fn current_plan() -> Option<Plan> {
    laravel::resolve::<Billing>().current_plan().await
}
```

It returns an `Inject<T>`, like a handler's argument, which you may keep for as long as you need it. In middleware, that's before and after the request is handled:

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

It works anywhere the application is running: while it handles a request, and in [`Application::scope`](context.md#working-outside-a-request). Factories and boot hooks run while the application boots, before it's ready, so they resolve services from the `Resolver` or `Container` they're given. There, `laravel::resolve` panics and says so, as do helpers built on it, such as `laravel::db::connection`.

<a name="outside-the-application"></a>
### Outside the Application

Code that holds the application itself, rather than running inside it, asks it for a service with `resolve`, PHP Laravel's `app(..)` in a test. It's the same instance your handlers get, so a test can seed data through it:

```rust
#[laravel::test]
async fn the_index_lists_posts() {
    let app = app::testing::create();
    app.resolve::<Posts>().await.create("Hello").await;

    app.get("/").await.assert_see("Hello");
}
```

It boots the application first, if it hasn't yet, and panics if it can't, or if no provider registered the service. Calling the service still happens outside the application, so a service whose methods use Laravel Omega's helpers, such as `laravel::url::route` or `laravel::once`, should be called inside [`scope`](context.md#working-outside-a-request) instead.

[Application tests](testing.md#unit-and-application-tests) run in a scope automatically: give the test an `Application` argument and call `laravel::resolve::<Posts>()` directly.

<a name="services-are-shared"></a>
## Services Are Shared

A service is built once per application instance, and every request shares it, on many threads at once. `Arc<T>` and `Inject<T>` let you read a service, but not change its fields. In PHP Laravel, a service can change its own properties, since each request has the process to itself. In Laravel Omega, a service that changes as requests use it manages that itself.

Keep application-wide infrastructure and settings in services. Pass the current user, tenant and other per-operation state into methods instead of storing them as "current" fields on a singleton. A deliberately synchronized cache keyed by tenant is different: its entries are shared data, not the identity of the request using the service.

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

`record` takes `&self`, not `&mut self`, so any request can call it. Services that talk to something else, such as a database pool or an HTTP client, usually need none of this: the pool or client does it for you.

For settings that don't change during requests, configure the service in its factory instead of adding synchronization. See [Configuring and Booting Services](#wiring-services-together).

<a name="locks-and-await"></a>
### Locks and `.await`

Lock a `Mutex` only while you change what's behind it, and let go before you `.await`. A handler can't hold the standard library's lock across an `.await`, because the request could resume on another thread, which a lock doesn't allow. Rust refuses to compile it, but the error is about the handler rather than the lock: Axum's `Handler` trait "is not satisfied". If you see it, look for a lock held across an `.await`. Keep the lock in a block of its own:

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

When the work itself has to `.await` while holding the lock, use an async lock, such as Tokio's `tokio::sync::Mutex`, whose `lock().await` waits without blocking the thread.

<a name="services-that-hold-other-services"></a>
### Services That Hold Other Services

A factory [resolves](#depending-on-other-services) shared handles. Use ordinary Rust `Arc<T>` fields for dependencies stored in services, and `Inject<T>` for handler arguments:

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

Cloning an `Arc<T>` creates another handle to the same service, not a copy of its fields. A handler can store its `Inject<T>` argument the same way: `.into()` converts it to the `Arc<T>` it holds. Register the service itself with `app.instance(Rules::default())`, not an extra `Arc`, and resolve `Rules` directly.

Service structs still need explicit registration. An `Arc<Mailer>` field describes ownership; it doesn't instruct the container to construct `Checkout` automatically.

<a name="when-something-goes-wrong"></a>
## When Something Goes Wrong

The container tells you exactly what's wrong, and where. When the application boots, it stops with a clear message if:

- **A service is missing.** "There's no `Database` service, which `Mailer` needs: register it with `app.singleton(..)` or `app.instance(..)`."
- **Services depend on each other in a cycle.** "`A` depends on itself: A → B → A."
- **A factory fails or panics**, naming the service and the provider that registered it, or your application. A panic also says where it happened.
- **A provider's `boot` or your application's `booted` fails**, naming the provider or your application.

Boot failures retain the original error's type, causes and source location, alongside the service or provider context. Typed exception reporters still receive the underlying error. A service is built at most once: every factory that resolves a failed service receives its original error, and repeated boot attempts return the same failure without rebuilding services. Startup failures remain server errors, even if the underlying error carries a client status.
