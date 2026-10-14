# Service Container

- [Introduction](#introduction)
- [How Services Are Built](#how-services-are-built)
- [Registering Services](#registering-services)
    - [Service Functions](#service-functions)
    - [Services Built From Their Fields](#services-built-from-their-fields)
    - [Discovering Services](#discovering-services)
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
- [Swapping Services in Tests](#swapping-services-in-tests)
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

<a name="how-services-are-built"></a>
## How Services Are Built

As in PHP Laravel, a service is built the first time something asks for it, and then shared:

1. **Register.** Providers declare services on a `Registrar`, then your application's [service functions](#service-functions) are discovered, then its `with_services` callbacks run. Configuration is already final. Nothing is built yet, and the `Registrar` has no way to resolve a service, so nothing can be used too early.
2. **Resolve.** The first time a handler, middleware, command, boot hook or another service's factory resolves a service, its factory runs. Every later resolution, and every one made while it's being built, receives the same instance.

When the application boots, providers' `boot` methods, then your application's `booted` callbacks, receive a `Container` to validate services and initialize integrations. Booting doesn't build anything those hooks don't resolve, so `route:list`, `help` and requests that never touch the database never build its client.

A factory that fails fails only what resolves the service: a request responds with a server error, which is [reported](errors.md) with the service's name. The next resolution calls the factory again, so a service that couldn't connect during a brief outage recovers on its own.

<a name="registering-services"></a>
## Registering Services

Most services are best written as [service functions](#service-functions), async functions that ask for what they need just as handlers do. Your application's are found automatically. For anything else, such as a service whose implementation depends on the configuration, your application registers services in `src/app.rs`, with `with_services`, and packages register theirs in a service provider's `register` method. Both receive a `Registrar`, so registering looks the same in either place.

<a name="service-functions"></a>
### Service Functions

Mark an async function with `#[singleton]`, and it becomes the factory of the service it returns. Its arguments are what the service needs, just like a handler's: other services as `Inject<T>`, and config sections as `Section<T>`:

```rust
use laravel::config::Section;
use laravel::container::{Inject, singleton};

#[singleton]
async fn stripe(config: Section<StripeConfig>, http: Inject<HttpClient>) -> laravel::Result<Stripe> {
    Ok(Stripe::new(&config.key, http.into()))
}
```

That's all: there's nothing to add to `src/app.rs`. Handlers can now take an `Inject<Stripe>`. The function runs the first time `Stripe` is resolved, like any [singleton](#singletons), and returns a `laravel::Result`, so a failure is reported and tried again on the next resolution. Its arguments are resolved one after another, in order, building any that aren't built yet.

Put service functions wherever suits your application, such as `src/services/`, as long as their module is declared with `mod` so it's compiled. Laravel Omega finds them in your application's library, the crate named `app` by the skeleton's `Cargo.toml`, as it does [event listeners](events.md#discovering-tagged-listeners). They're plain functions, too, so you may call one yourself, such as in a test.

An argument may also be an `Arc<T>` for another service, or the `Resolver` itself, for anything decided as the service is built, such as a dependency only some configurations need:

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

To register the service under a [trait contract](#trait-contracts) too, name it with `as`. The contract resolves to the same instance as the service, so `Inject<Stripe>` and `Inject<dyn Billing>` share one client. Repeat `as` for several:

```rust
#[singleton(as = dyn Billing)]
async fn stripe(config: Section<StripeConfig>) -> laravel::Result<Stripe> {
    Ok(Stripe::new(&config.key))
}
```

<a name="services-built-from-their-fields"></a>
### Services Built From Their Fields

Many services just hold other services. Derive `Service`, and the struct is built from its fields: each `Arc<T>` or `Inject<T>` field is resolved from the container, and each `Section<T>` from your configuration:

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

A field marked `#[service(default)]` starts from its type's `Default`, which suits state the service [changes as it's used](#changing-a-services-state). `#[service(as = ..)]` registers a trait contract, just as it does for service functions. Like service functions, derived services are found automatically and built the first time they're resolved.

<a name="discovering-services"></a>
### Discovering Services

Your application's service functions and derived services are registered after every provider's, and before your `with_services` callbacks, so your application's services replace a package's, and `with_services` can still replace either.

Each type should have one service function or derived service. Two in the same crate for the same type, or the same trait contract, stop the application from starting, listing each conflict, since only one could be used.

Packages, and applications whose library isn't named `app`, opt in by calling `discover` in a service provider's `register`. It finds the crate's tagged [event listeners](events.md#discovering-tagged-listeners) too:

```rust
fn register(&self, app: &mut Registrar) {
    app.discover(env!("CARGO_CRATE_NAME"));
}
```

A package's discovered services are registered when its provider calls `discover`, so a later provider, or your application, can replace them.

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

Most services take some work to build, such as connecting to a database. Register those with `singleton` and an async factory. The factory runs the first time the service is resolved, and can read the application's final configuration:

```rust
app.singleton(|app| async move {
    let url = &app.config().section::<DatabaseConfig>().url;

    Ok(Database::connect(url).await?)
});
```

The factory returns a `laravel::Result`, so you can use `?`. If it fails, or panics, whatever resolved the service receives the error, naming the service, and the next resolution calls the factory again.

Since the factory may run again, it's an `Fn` closure, not `FnOnce`. A factory that uses a value it captured clones it before its `async` block:

```rust
let settings = Arc::new(settings);

app.singleton(move |_| {
    let settings = Arc::clone(&settings);

    async move { Ok(Exporter::new(settings)) }
});
```

A value that's ready to use doesn't need a factory at all: register it with [`instance`](#instances).

<a name="depending-on-other-services"></a>
### Depending on Other Services

A [service function](#service-functions) takes the services it depends on as arguments. A factory closure resolves the services it depends on with `resolve`. It receives an `Arc<T>`, a shared handle it can store without copying the service, even when the service isn't `Clone`. Services may be registered in any order, since resolving one that isn't built yet builds it first.

A factory always resolves through its `Resolver`, which notices when services depend on each other in a cycle. `laravel::resolve` returns an error inside a factory, rather than waiting on a service that may be waiting on it.

```rust
app.singleton(|app| async move {
    let database = app.resolve::<Database>().await?;

    Ok(Mailer::new(database))
});
```

<a name="replacing-a-service"></a>
### Replacing a Service

Registering the same type again replaces it. Your application's `with_services` runs after every provider's `register`, and after your [service functions](#discovering-services) are discovered, so your application can always swap a package's service for its own. A test can swap one even after the application has started, as described in [Swapping Services in Tests](#swapping-services-in-tests):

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

`singleton_as` runs on first resolution, just like `singleton`. Its factory returns an `Arc<T>` and registers it under `T`, so the service above is `dyn CacheStore`, not `Arc<dyn CacheStore>`.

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

A [service function](#service-functions) says the same in one place, since your application's discovered services are registered after every provider's:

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

When the application boots, each provider's async `boot` method receives a `&Container`, followed by your application's `booted` callbacks, which receive the `Container` itself. Use these hooks to validate services and initialize integrations through their public APIs, not to change their fields:

```rust
Application::configure()
    .booted(|app| async move {
        app.resolve::<Mailer>().await?.validate()?;

        Ok(())
    })
```

A `booted` callback's future returns nothing, or a `laravel::Result` when it can fail. An error stops the application from booting.

The container's `resolve` builds the service if it isn't built yet, and returns a `laravel::Result<Arc<T>>`: an error when the service isn't registered or fails to build. Event listeners aren't registered here, but through [`with_events`](events.md#registering-listeners).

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

Code without handler arguments, such as [middleware](middleware.md) or the closures given to [`once`](context.md#memoizing-with-once), can use `laravel::resolve`, Laravel Omega's version of PHP Laravel's `app()`. Since resolving may build the service, you `.await` it, and since building may fail, it returns a `laravel::Result`:

```rust
pub async fn current_plan() -> laravel::Result<Option<Plan>> {
    Ok(laravel::resolve::<Billing>().await?.current_plan().await)
}
```

It gives you an `Inject<T>`, just like a handler's argument, which you may keep for as long as you need it. A [middleware function](middleware.md#middleware-arguments) can simply take the service as an argument, while a middleware struct can resolve it for the whole request:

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

It works anywhere the application is running: while it handles a request, in boot hooks, and inside [`Application::scope`](context.md#working-outside-a-request). Factories are the exception: they resolve services from the `Resolver` they're given, and `laravel::resolve` returns an error there saying so.

<a name="outside-the-application"></a>
### Outside the Application

[Application tests](testing.md#unit-and-application-tests) run in a scope automatically, so give the test an `Application` argument and resolve services as your handlers would. It's the same instance your handlers get, so a test can seed data through it:

```rust
#[laravel::test]
async fn the_index_lists_posts(app: laravel::Application) -> laravel::Result<()> {
    laravel::resolve::<Posts>().await?.create("Hello").await;

    app.get("/").await.assert_see("Hello");
    Ok(())
}
```

Code that holds an application it created itself can ask it for a service with `app.resolve::<Posts>().await`. This boots the application if it hasn't booted yet, and panics if it can't, or if the service isn't registered or fails to build. Using the service still needs the application's context when its methods use helpers such as `laravel::url::route`, `laravel::once` or cache stores, so call it inside [`app.scope(..)`](context.md#working-outside-a-request).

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

When one service holds another, store the `Arc<T>` in an ordinary field, and [derive `Service`](#services-built-from-their-fields) to build it from its fields. A factory closure can build it too, from the `Arc<T>` it [resolves](#depending-on-other-services). `Inject<T>` is for handler arguments:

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

The container only builds a struct on its own when it derives `Service`. Otherwise, `Checkout` needs its own registration, even though its fields are services.

<a name="swapping-services-in-tests"></a>
## Swapping Services in Tests

To test with a fake in place of a real service, such as a payment client, swap it in the test itself. `swap` registers the fake in place of the application's service and returns its shared handle for your assertions:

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

Everything that resolves the service from then on receives the fake: handlers, middleware, commands and other services' factories. As in PHP Laravel, services already built with the original keep it, so swap a service before the requests that use it. The real service's factory never runs unless something resolved it first.

<a name="when-something-goes-wrong"></a>
## When Something Goes Wrong

Resolving a service fails with a clear message if:

- **A service is missing.** "There's no `Database` service, which `Mailer` needs: register it with a `#[singleton]` function, `app.singleton(..)` or `app.instance(..)`."
- **Services depend on each other in a cycle.** "`A` depends on itself: A → B → A."
- **A factory fails or panics**, naming the service and the provider that registered it, or your application. A panic also says where it happened.

The failure reaches whatever resolved the service. An `Inject<T>` argument responds with a server error and [reports](errors.md#reporting-errors) it, `laravel::resolve` returns it, and a boot hook that resolves the service with `?` stops the application from booting. The error keeps the original error's type, causes and source location, so typed exception reporters still receive it. A failed build isn't kept: everything waiting on that build receives its error, and the next resolution tries again.

A provider's `boot` or your application's `booted` failing stops the application from booting, naming the provider or your application.
