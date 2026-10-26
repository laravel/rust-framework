# Service container

- [Introduction](#introduction)
- [How services are built](#how-services-are-built)
- [Registering services](#registering-services)
    - [Service functions](#service-functions)
    - [Services built from their fields](#services-built-from-their-fields)
    - [Discovering services](#discovering-services)
    - [Instances](#instances)
    - [Singletons](#singletons)
    - [Transient bindings](#transient-bindings)
    - [Depending on other services](#depending-on-other-services)
    - [Replacing a service](#replacing-a-service)
    - [Trait contracts](#trait-contracts)
    - [Choosing an implementation](#choosing-an-implementation)
- [Configuring and booting services](#wiring-services-together)
- [Using services](#using-services)
    - [In handlers](#in-handlers)
    - [Anywhere else](#anywhere-else)
    - [Outside the application](#outside-the-application)
- [Services are shared](#services-are-shared)
    - [Changing a service's state](#changing-a-services-state)
    - [Locks and `.await`](#locks-and-await)
    - [Services that hold other services](#services-that-hold-other-services)
- [Swapping services in tests](#swapping-services-in-tests)
- [When something goes wrong](#when-something-goes-wrong)

<a name="introduction"></a>
## Introduction

The service container is where your application keeps its services: the clients, connection pools, and other long-lived values that the rest of your application shares. You register a service once, in `src/app.rs` or a package's [service provider](providers.md), and every handler that needs it can ask for it:

```rust
use laravel::container::Inject;

async fn checkout(stripe: Inject<Stripe>) -> laravel::Result<Redirect> {
    stripe.charge(2_000).await?;

    Ok(Redirect::back())
}
```

The container identifies each service by its type, so there are no string keys to keep in sync.

<a name="how-services-are-built"></a>
## How services are built

By default, the container builds a service the first time something asks for it, and then shares it:

1. **Register.** Providers declare services on a `Registrar`. Next, Laravel Omega discovers your application's [service functions](#service-functions), and then your application's `with_services` callbacks run. Configuration is already final. Nothing is built yet, and the `Registrar` has no way to resolve a service, so no code can use a service too early.
2. **Resolve.** The first time a handler, middleware, command, boot hook, or another service's factory resolves a singleton, its factory runs. Every later resolution, and every resolution made while the singleton is being built, receives the same instance. A [transient binding](#transient-bindings) runs its factory on every resolution instead.

When the application boots, providers' `boot` methods receive a `Container`, and then your application's `booted` callbacks do. These hooks validate services and initialize integrations. Booting doesn't build anything those hooks don't resolve, so `route:list`, `help`, and requests that never touch the database never build its client.

A failing factory fails only the code that resolves the service. For example, a request responds with a server error, and Laravel Omega [reports](errors.md) the error with the service's name. The next resolution calls the factory again, so a service that couldn't connect during a brief outage recovers on its own.

<a name="registering-services"></a>
## Registering services

Most services are best written as [service functions](#service-functions), async functions that ask for what they need the way handlers do. Laravel Omega finds your application's service functions automatically. For anything else, such as a service whose implementation depends on the configuration, your application registers services in `src/app.rs` with `with_services`, and packages register theirs in a service provider's `register` method. Both receive a `Registrar`, so registering looks the same in either place.

<a name="service-functions"></a>
### Service functions

Mark an async function with `#[singleton]`, and it becomes the factory of the service it returns. Its arguments are what the service needs, like a handler's: other services as `Inject<T>`, and config sections as `Section<T>`:

```rust
use laravel::config::Section;
use laravel::container::{Inject, singleton};

#[singleton]
async fn stripe(config: Section<StripeConfig>, http: Inject<HttpClient>) -> laravel::Result<Stripe> {
    Ok(Stripe::new(&config.key, http.into()))
}
```

There's nothing to add to `src/app.rs`. Handlers can now take an `Inject<Stripe>`. The function runs the first time something resolves `Stripe`, like any [singleton](#singletons). It returns a `laravel::Result`, so Laravel Omega reports a failure and tries again on the next resolution. The container resolves its arguments one after another, in order, and builds any that aren't built yet.

Put service functions anywhere in your application, such as `src/services/`, as long as you declare their module with `mod` so it compiles. Laravel Omega finds them in your application's library, the crate that the skeleton's `Cargo.toml` names `app`, as it finds [event listeners](events.md#discovering-tagged-listeners). They're plain functions too, so you can call one yourself, such as in a test.

An argument can also be an `Arc<T>` for another service. It can be the `Resolver` itself, for anything the function decides while it builds the service, such as a dependency that only some configurations need:

```rust
use laravel::container::{Resolver, singleton};

#[singleton]
async fn mailer(config: Section<MailConfig>, app: Resolver) -> laravel::Result<Mailer> {
    let mut mailer = Mailer::new(&config.sender);

    if config.archive {
        mailer.archive_to(app.resolve::<Archive>().await?);
    }

    Ok(mailer)
}
```

To register the service under a [trait contract](#trait-contracts) too, name it with `as`. The contract resolves to the same instance as the service, so `Inject<Stripe>` and `Inject<dyn Billing>` share one client. Repeat `as` to register several contracts:

```rust
#[singleton(as = dyn Billing)]
async fn stripe(config: Section<StripeConfig>) -> laravel::Result<Stripe> {
    Ok(Stripe::new(&config.key))
}
```

<a name="services-built-from-their-fields"></a>
### Services built from their fields

Many services only hold other services. Derive `Service`, and the container builds the struct from its fields. It resolves each `Arc<T>` or `Inject<T>` field as a service, and reads each `Section<T>` field from your configuration:

```rust
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use laravel::container::Service;

#[derive(Service)]
#[service(as = dyn Checkouts)]
pub struct Checkout {
    mailer: Arc<Mailer>,
    stripe: Arc<Stripe>,
    #[service(default)]
    orders: AtomicU64,
}
```

A field marked `#[service(default)]` starts from its type's `Default`. Use it for state that the service [changes as it's used](#changing-a-services-state). `#[service(as = ..)]` registers a trait contract, as it does for service functions. Laravel Omega finds derived services automatically, like service functions, and builds each one the first time something resolves it.

Derived services are singletons by default. Add `#[service(transient)]` to build a fresh service on every resolution:

```rust
use std::sync::{Arc, Mutex};
use laravel::container::Service;

#[derive(Service)]
#[service(transient)]
pub struct Report {
    mailer: Arc<Mailer>,
    #[service(default)]
    rows: Mutex<Vec<String>>,
}
```

You can combine `transient` and `as = dyn Trait` in one attribute. Each contract inherits the transient lifetime and resolves the concrete service anew. Separate resolutions of the concrete type and its contracts receive separate instances.

<a name="discovering-services"></a>
### Discovering services

Laravel Omega registers your application's service functions and derived services after every provider's services and before your `with_services` callbacks. So your application's services replace a package's, and `with_services` can still replace either.

Give each type one service function or derived service. Only one of them could be used, so two in the same crate for the same type, or for the same trait contract, stop the application from starting. The startup error lists each conflict.

Packages, and applications whose library isn't named `app`, opt in by calling `discover` in a service provider's `register`. `discover` also finds the crate's tagged [event listeners](events.md#discovering-tagged-listeners) too:

```rust
fn register(&self, app: &mut Registrar) {
    app.discover(env!("CARGO_CRATE_NAME"));
}
```

`discover` registers a package's services at the moment its provider calls it, so a later provider, or your application, can replace them.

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

Most services take some work to build, such as connecting to a database. Register those with `singleton` and an async factory. The factory runs the first time something resolves the service, and it can read the application's final configuration:

```rust
app.singleton(|app| async move {
    let url = &app.config().section::<DatabaseConfig>().url;

    Ok(Database::connect(url).await?)
});
```

The factory returns a `laravel::Result`, so you can use `?`. If the factory fails or panics, whatever resolved the service receives an error that names the service. The next resolution calls the factory again.

The factory can run again, so it's an `Fn` closure, not `FnOnce`. A factory that uses a captured value clones the value before its `async` block:

```rust
let settings = Arc::new(settings);

app.singleton(move |_| {
    let settings = Arc::clone(&settings);

    async move { Ok(Exporter::new(settings)) }
});
```

A value that's ready to use doesn't need a factory. Register it with [`instance`](#instances).

<a name="transient-bindings"></a>
### Transient bindings

Use `bind` when each consumer needs an independently initialized service, such as a report builder with its own accumulated rows:

```rust
app.bind(|app| async move {
    let mailer = app.resolve::<Mailer>().await?;

    Ok(Report::new(mailer))
});
```

The factory takes the same `Resolver` and returns the same `laravel::Result<T>` as a singleton factory. Every resolution runs the factory, including concurrent resolutions. The container caches neither the result nor an in-progress build. Dropping a pending resolution cancels that transient factory, but leaves any shared singleton initialization available to other callers.

For a trait contract, use `bind_as` with a factory returning `Arc<dyn Trait>`:

```rust
app.bind_as(|app| async move {
    let mailer = app.resolve::<Mailer>().await?;

    Ok(Arc::new(Report::new(mailer)) as Arc<dyn Reports>)
});
```

`bind_as` runs its factory every time. A factory that returns an existing handle shares that instance deliberately.

Transient means per resolution, not per request. Two `Inject<Report>` arguments in one handler receive separate reports. Cloning an `Inject<T>` or `Arc<T>` still shares that particular instance. These handles do not provide mutable ownership, so mutable fields still need interior mutability.

A singleton that stores a transient dependency keeps the instance it received when it was built. Its later method calls do not resolve that dependency again. Pools, reusable clients, and stateless services generally belong in singletons.

<a name="depending-on-other-services"></a>
### Depending on other services

A [service function](#service-functions) takes the services it depends on as arguments. A factory closure resolves the services it depends on with `resolve`. `resolve` returns an `Arc<T>`, a shared handle that the factory can store without copying the service, even when the service isn't `Clone`. You can register services in any order, because resolving a service that isn't built yet builds it first.

A factory usually resolves services through its `Resolver`. The container detects when services depend on each other in a cycle. A factory whose dependencies lead back to its own service gets an error instead of waiting forever. The container also detects the cycle when the factory calls `laravel::resolve`, or when a task the factory spawns calls it.

```rust
app.singleton(|app| async move {
    let database = app.resolve::<Database>().await?;

    Ok(Mailer::new(database))
});
```

<a name="replacing-a-service"></a>
### Replacing a service

Registering the same type again replaces it. Your application's `with_services` runs after every provider's `register`, and after Laravel Omega discovers your [service functions](#discovering-services), so your application can always swap a package's service for its own. A test can swap a service even after the application has started, as described in [Swapping services in tests](#swapping-services-in-tests):

```rust
.with_services(|app| {
    app.instance(Mailer::fake());
})
```

<a name="trait-contracts"></a>
### Trait contracts

To make a service swappable for a different implementation, register it as a trait contract instead of a concrete struct. Code that uses the service then asks for `Inject<dyn Trait>`:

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

`singleton_as` runs its factory on first resolution, like `singleton`. The factory returns an `Arc<T>`, and `singleton_as` registers it under `T`, so the service above is `dyn CacheStore`, not `Arc<dyn CacheStore>`.

Your application's `with_services` can then replace the binding with another implementation. If that implementation is a singleton of its own, return its shared handle instead of building it twice:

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

The package's original factory never runs, and `RedisCache` and `dyn CacheStore` now resolve to the same instance. Registering `RedisCache` alone doesn't replace the contract, because the container never binds a struct's traits automatically.

A [service function](#service-functions) does the same in one place, because Laravel Omega registers your application's discovered services after every provider's:

```rust
#[singleton(as = dyn CacheStore)]
async fn redis_cache(config: Section<RedisConfig>) -> laravel::Result<RedisCache> {
    RedisCache::connect(&config).await
}
```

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

`instance(arc)` registers the value under its own type, `Arc<T>`. Use the `_as` methods when `T` itself should be the key.

Contracts work everywhere services do: factories, boot hooks, `Application::resolve`, `laravel::resolve`, handlers, console commands, event listeners, and scheduled tasks. Cloning an `Inject<dyn Trait>` shares the same service, so the trait doesn't need `Clone`.

The trait must be usable as a trait object and be `Send + Sync + 'static`, so the methods you call through it can't have generic type parameters. Async methods need one more step, described next.

#### Async contracts

Contracts for Redis, databases, or HTTP clients often need async methods, but Rust can't yet call native `async fn` trait methods through `dyn Trait`. The `async-trait` crate makes them work. Laravel Omega doesn't re-export it, so add it to your own dependencies:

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
    .replace_env(Env::default())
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
### Choosing an implementation

The configuration is final by the time providers register services, so a provider can decide which services to register at all:

```rust
fn register(&self, app: &mut Registrar) {
    if app.config().section::<TelescopeConfig>().enabled {
        app.instance(Telescope::new());
    }
}
```

To choose between implementations of the same service, choose inside the factory. An enum works well when you know every implementation in advance. When other code should be able to add its own implementation, use a [trait contract](#trait-contracts):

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
## Configuring and booting services

Configure a service completely in its factory, before returning it. The configuration is already final, so the factory sees every provider's defaults and your application's overrides:

```rust
app.singleton(|app| async move {
    let config = app.config().section::<MailConfig>();
    let mut mailer = Mailer::new();
    mailer.set_sender(&config.sender);

    Ok(mailer)
});
```

When the application boots, each provider's async `boot` method receives a `&Container`. Then your application's `booted` callbacks run and receive the `Container` itself. Use these hooks to validate services and initialize integrations through their public APIs, not to change their fields:

```rust
Application::configure()
    .booted(|app| async move {
        app.resolve::<Mailer>().await?.validate()?;

        Ok(())
    })
```

A `booted` callback's future returns nothing, or a `laravel::Result` when it can fail. An error stops the application from booting.

The container's `resolve` builds the service if it isn't built yet, and returns a `laravel::Result<Arc<T>>`. The result is an error when the service isn't registered or fails to build. Register event listeners through [`with_events`](events.md#registering-listeners), not in these hooks.

<a name="using-services"></a>
## Using services

<a name="in-handlers"></a>
### In handlers

Handlers take an `Inject<T>` argument, which dereferences to the service:

```rust
async fn index(users: Inject<UserRepository>) -> Json<Vec<User>> {
    Json(users.all().await)
}
```

<a name="anywhere-else"></a>
### Anywhere else

Code without handler arguments, such as [middleware](middleware.md) or the closures given to [`once`](context.md#memoizing-with-once), can use `laravel::resolve`. Resolving may build the service, so you `.await` it. Building may fail, so `laravel::resolve` returns a `laravel::Result`:

```rust
pub async fn current_plan() -> laravel::Result<Option<Plan>> {
    Ok(laravel::resolve::<Billing>().await?.current_plan().await)
}
```

`laravel::resolve` gives you an `Inject<T>`, like a handler's argument, and you can keep it for as long as you need it. A [middleware function](middleware.md#middleware-arguments) can take the service as an argument, and a middleware struct can resolve it for the whole request:

```rust
impl Middleware for SignResponses {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let signer = laravel::resolve::<Signer>().await?;

        let mut response = next.run(request).await;
        signer.sign(&mut response);

        Ok(response)
    }
}
```

`laravel::resolve` works anywhere the application is running: while it handles a request, in boot hooks, inside [`Application::scope`](context.md#working-outside-a-request), and in factories and the tasks they spawn. Factories usually resolve services from the `Resolver` they receive.

<a name="outside-the-application"></a>
### Outside the application

[Application tests](testing.md#unit-and-application-tests) run in a scope automatically, so give the test an `Application` argument and resolve services as your handlers would. The test gets the same instance your handlers get, so it can seed data through that instance:

```rust
#[laravel::test]
async fn the_index_lists_posts(app: laravel::Application) -> laravel::Result<()> {
    laravel::resolve::<Posts>().await?.create("Hello").await;

    app.get("/").await.assert_see("Hello");
    Ok(())
}
```

Code that holds an application it created itself can ask it for a service with `app.resolve::<Posts>().await`. `Application::resolve` boots the application if it hasn't booted yet. It panics if the application can't boot, or if the service isn't registered or fails to build. If the service's methods use helpers such as `laravel::url::route`, `laravel::once`, or cache stores, they still need the application's context, so call them inside [`app.scope(..)`](context.md#working-outside-a-request).

<a name="services-are-shared"></a>
## Services are shared

The container builds a singleton once per application, and every request shares it, on many threads at once. [Transient bindings](#transient-bindings) build a new instance per resolution instead. In either case, `Arc<T>` and `Inject<T>` let you read a service, but not change its fields. A service whose state changes as requests use it has to handle concurrent changes itself.

So keep application-wide infrastructure and settings in services, and pass the current user, tenant, and other per-request state into their methods. Don't store per-request state as "current" fields on a shared service.

<a name="changing-a-services-state"></a>
### Changing a service's state

Give the service fields that you can change through a shared reference, which Rust calls interior mutability. Use an atomic for a number, and put anything else behind a `Mutex`:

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

`record` takes `&self`, not `&mut self`, so any request can call it. Services that wrap a database pool or an HTTP client usually need none of this, because the pool or client already handles concurrent use. For settings that never change during requests, [configure the service in its factory](#wiring-services-together).

<a name="locks-and-await"></a>
### Locks and `.await`

Lock a `Mutex` only while you change what's behind it, and release it before you `.await`. A handler can't hold the standard library's lock across an `.await`, because the request could resume on another thread. Rust refuses to compile that handler, and the error confusingly points at the handler itself: Axum's `Handler` trait "is not satisfied". If you see that error, look for a lock held across an `.await`. To fix it, keep the lock in a block of its own:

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

If you need to `.await` while holding the lock, use an async lock such as `tokio::sync::Mutex` instead.

<a name="services-that-hold-other-services"></a>
### Services that hold other services

When one service holds another, store the `Arc<T>` in an ordinary field, and [derive `Service`](#services-built-from-their-fields) so the container builds the struct from its fields. A factory closure can also build the struct from the `Arc<T>` it [resolves](#depending-on-other-services). `Inject<T>` is for handler arguments:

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

Cloning an `Arc<T>` gives you another handle to the same service, not a copy. A handler can keep its `Inject<T>` argument the same way, because `.into()` converts the argument to the `Arc<T>` it holds. You don't need to wrap services in an `Arc` yourself. Register `app.instance(Rules::default())`, not `Arc<Rules>`, and resolve `Rules` directly.

The container builds a struct from its fields only when the struct derives `Service`. Otherwise, `Checkout` needs its own registration, even though its fields are services.

<a name="swapping-services-in-tests"></a>
## Swapping services in tests

To test with a fake in place of a real service, such as a payment client, swap the fake in from the test itself. `swap` registers the fake in place of the application's service and returns its shared handle for your assertions:

```rust
#[laravel::test]
async fn checkout_sends_a_receipt(app: Application) {
    let mailer = app.swap(Mailer::fake());

    app.post("/checkout").await.assert_redirect();

    mailer.assert_sent_to("taylor@example.com");
}
```

For a [trait contract](#trait-contracts), keep a handle to the fake and swap it in with `swap_as`:

```rust
let billing = Arc::new(FakeBilling::default());
app.swap_as(Arc::clone(&billing) as Arc<dyn Billing>);

app.post("/checkout").await.assert_redirect();
billing.assert_charged(2_000);
```

Everything that resolves the service from then on receives the fake: handlers, middleware, commands, and other services' factories. Services already built with the original keep it, so swap a service before the requests that use it. The real service's factory never runs unless something resolved it first.

<a name="when-something-goes-wrong"></a>
## When something goes wrong

Resolving a service fails with a message that names the problem in these cases:

- **A service is missing.** "there's no `Database` service, which `Mailer` needs: register it with a `#[singleton]` function, `app.singleton(..)` or `app.instance(..)`".
- **Services depend on each other in a cycle.** "`A` depends on itself: A → B → A".
- **A factory fails or panics.** The message names the service and the provider that registered it, or your application. A panic's message also says where the panic happened.

The failure reaches whatever resolved the service. For an `Inject<T>` argument, the request responds with a server error, and Laravel Omega [reports](errors.md#reporting-errors) the error. `laravel::resolve` returns the error, and a boot hook that resolves the service with `?` stops the application from booting. The error keeps the original error's type, causes, and source location, so typed exception reporters still receive it. The container doesn't keep a failed build. Everything waiting on that build receives its error, and the next resolution tries again.

If a provider's `boot` method or your application's `booted` callback fails, the application doesn't boot, and the error names the provider or your application.
