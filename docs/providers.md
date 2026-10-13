# Service Providers

- [Introduction](#introduction)
- [Writing Service Providers](#writing-service-providers)
    - [The Config Method](#the-config-method)
    - [The Register Method](#the-register-method)
    - [The Boot Method](#the-boot-method)
    - [Routes and Middleware](#the-routes-and-middleware-methods)
    - [Views](#the-views-method)
    - [Logging](#the-logging-method)
    - [Exceptions](#the-exceptions-method)
    - [Events](#the-events-method)
    - [Sessions](#the-sessions-method)
    - [Commands](#the-commands-method)
- [Registering Providers](#registering-providers)
- [Your Application Doesn't Need One](#your-application-doesnt-need-one)
- [The Order of Things](#the-order-of-things)

<a name="introduction"></a>
## Introduction

Service providers are how packages plug into a Laravel Omega application. A provider can add services, configuration, routes, middleware, views, events and console commands.

The framework also has internal service providers for its console commands and view defaults. The view provider shares an empty `errors` map and registers MiniJinja for `.html` templates when the `minijinja` feature is enabled. They use the same hooks and run before package and application providers in every phase, including boot. The application's builder callbacks run last in each phase. `app.providers()` lists discovered and explicit providers in their effective order. It excludes internal framework providers.

Your application doesn't need one. `src/app.rs` has builder callbacks for the same setup responsibilities, running after providers in each phase, so a fresh application has no providers of its own. As your application grows, you may still group parts of it into providers, such as a `BillingServiceProvider`. See [Your Application Doesn't Need One](#your-application-doesnt-need-one).

<a name="writing-service-providers"></a>
## Writing Service Providers

A service provider is a type that implements the `ServiceProvider` trait. Every method has a default, so implement only the ones you need:

```rust
use laravel::prelude::*;

pub struct StripeServiceProvider;

impl ServiceProvider for StripeServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.set(StripeConfig::from_env(env));
    }

    fn register(&self, app: &mut Registrar) {
        app.singleton(|app| async move {
            let key = &app.config().section::<StripeConfig>().key;

            Ok(Stripe::new(key))
        });

        if app.config().section::<StripeConfig>().webhooks {
            app.routing().web(|route| {
                route.post("/stripe/webhook", webhook);
            });
        }
    }
}
```

<a name="the-config-method"></a>
### The Config Method

The `config` method sets the defaults of the provider's own config sections, usually read from the environment. The application's config files run after every provider's `config`, so they can replace anything a provider set here.

<a name="the-register-method"></a>
### The Register Method

The `register` method declares [services](container.md) and configures the package's subsystems. By the time it runs, the configuration is final, so `app.config()` can decide which services to register, or which implementation to build. `ServiceProvider` has only three hooks: `config`, `register` and `boot`.

Alongside `config()`, `instance` and `singleton`, `Registrar` exposes mutable builders through `events()`, `sessions()`, `cache()`, `routing()`, `middleware()`, `views()`, `logging()`, `exceptions()`, `commands()` and `schedule()`. Use these inside one `register` implementation; the examples below show separate contributions to that method, not additional trait hooks.

Singleton factories haven't run during `register`, and the `Registrar` has no container resolution API. A service's factory resolves its dependencies when it runs during construction; handlers and listeners receive their injected services when they execute. You may construct a value directly and register it with `instance`, but registration cannot resolve other container services to construct it.

Routes, views and the other definitions belong here rather than in `boot`: they must be available for synchronous application validation and logging setup before services are built. Registration keeps those definitions fixed while requests are running. `boot` validates and initializes services rather than changing application definitions.

The separate `config` hook lets every package establish defaults before application overrides, so every `register` sees the same final configuration. It is the one setup phase that cannot be folded into registration without losing that guarantee.

<a name="the-boot-method"></a>
### The Boot Method

The `boot` method runs once every provider has registered and every service is built. It receives `&Container`, with shared access to services, so it's where you validate them and initialize integrations through their public APIs. Configure service settings in factories instead:

```rust
fn boot(&self, app: &Container) -> laravel::Result<()> {
    app.resolve::<Mailer>().validate()
}
```

Returning an error stops the application from booting, with your provider's name in the message. That makes `boot` a good place for checks that should prevent the application from starting at all.

<a name="the-routes-and-middleware-methods"></a>
### Routes and Middleware

Inside `register`, `app.routing()` adds routes to the `web` or `api` group or neither, just as your route files do. `app.middleware()` adds global or group middleware. Read final configuration before borrowing a mutable builder:

```rust
fn register(&self, app: &mut Registrar) {
    if app.config().section::<InspireConfig>().header {
        app.middleware().web(|web| {
            web.append(AddInspiration);
        });
    }
}
```

Your application's own `with_middleware` runs after every provider's `register`, so it can remove anything a package added.

<a name="the-sessions-method"></a>
### Sessions

Use `app.sessions()` in `register` to register named [session driver factories](session.md#session-stores-of-your-own). The application's `with_sessions` callbacks run after every provider, so they can replace package defaults. The selected name is checked during application creation; its async factory runs once during application boot using the container resolver, before provider `boot` hooks. Register stores as ordinary singletons in the same method, then resolve them in the named factory. An unregistered name stops application creation; factory failures stop boot.

Use `app.cache()` in `register` to register named [cache drivers](cache.md#custom-drivers) the same way. Each configured store using a driver gets its own factory call during boot, with the store's definition and any settings it was given. A store whose driver isn't registered stops application creation; factory failures stop boot.

<a name="the-views-method"></a>
### Views

Use `app.views()` in `register` for view namespaces, engines and shared data. Packages should [embed their views](packages.md#views), so a deployed application doesn't need the package's source files:

```rust
fn register(&self, app: &mut Registrar) {
    app.views().namespace("inspire", laravel::embed!("resources/views"));
}
```

See [Views](views.md) for engine registration and shared data.

<a name="the-logging-method"></a>
### Logging

Use `app.logging()` in `register` to add `tracing` layers alongside your application's log channels, such as an error tracker. See [Sending Logs Elsewhere](logging.md#sending-logs-elsewhere):

```rust
fn register(&self, app: &mut Registrar) {
    if app.config().section::<TelemetryConfig>().enabled {
        app.logging().layer(telemetry_layer());
    }
}
```

<a name="the-exceptions-method"></a>
### Exceptions

Use `app.exceptions()` in `register` to configure how errors are [reported and rendered](errors.md#customizing-the-error-handler): their status, a renderer, or a reporter:

```rust
fn register(&self, app: &mut Registrar) {
    app.exceptions().status::<CardDeclined>(402);
}
```

Your application's own `with_exceptions` runs after every provider's `register`, so its status mappings and renderers take precedence over the package's. A renderer can return `None` to let an earlier one handle the error.

<a name="the-events-method"></a>
### Events

Use `app.events()` in `register` for [event listeners](events.md), before services are built:

```rust
fn register(&self, app: &mut Registrar) {
    app.events().listen(send_receipt);
}
```

Listeners resolve their `Inject<T>` arguments when an event is dispatched. Providers run first, then tagged listeners in the `app` crate are discovered automatically, then the application's `with_events` callbacks run. Packages may discover their own `#[listener]` functions by calling `app.events().discover(env!("CARGO_CRATE_NAME"))` here.

<a name="the-commands-method"></a>
### Commands

Use `app.commands()` in `register` for [console commands](console.md#writing-commands):

```rust
fn register(&self, app: &mut Registrar) {
    app.commands().add::<SendEmails>();
}
```

Register definitions here; services are built when the application boots. Framework commands register first, followed by providers, then the application's `with_commands` callbacks. Registering the same name replaces a command in dispatch, listings and help.

### Scheduled Tasks

Use `app.schedule()` in `register` for [scheduled tasks](scheduling.md):

```rust
fn register(&self, app: &mut Registrar) {
    app.commands().add::<SendEmails>();
    app.schedule().command("emails:send").daily_at("08:00");
}
```

Provider tasks append in registration order, followed by the application's `with_schedule` callbacks. Task callbacks resolve services at execution, after application boot, not during registration.

<a name="registering-providers"></a>
## Registering Providers

The skeleton discovers providers from direct dependencies that enable [package discovery](packages.md#package-discovery). Use `with_providers` in `src/app.rs` for other providers:

```rust
Application::configure()
    .with_providers(|providers| {
        providers.add(BillingServiceProvider);
    })
```

Internal providers run first, followed by discovered providers sorted by package name, then explicit providers in registration order. The first instance of each provider type wins; later instances are ignored. To replace a discovered instance, exclude its package with `dont-discover` and register it explicitly. Application callbacks run last in each phase, regardless of the order of builder methods.

<a name="your-application-doesnt-need-one"></a>
## Your Application Doesn't Need One

PHP Laravel applications start with an `AppServiceProvider`. Laravel Omega applications don't: the application builder covers the same setup responsibilities, so `src/app.rs` can do anything a provider can:

| Provider hook or builder used in `register` | In `src/app.rs` |
| --- | --- |
| `config` | `with_config` |
| `register` | `with_services` |
| `boot` | `booted` |
| `app.routing()` | `with_routing` |
| `app.middleware()` | `with_middleware` |
| `app.views()` | `with_views` |
| `app.logging()` | `with_logging` |
| `app.exceptions()` | `with_exceptions` |
| `app.commands()` | `with_commands` |
| `app.schedule()` | `with_schedule` |
| `app.events()` | `with_events` |
| `app.sessions()` | `with_sessions` |
| `app.cache()` | `with_cache` |

```rust
Application::configure()
    .with_services(|app| {
        app.singleton(|app| async move {
            Ok(Stripe::new(&app.config().section::<StripeConfig>().key))
        });
    })
    .with_events(|events, _| {
        events.listen(send_receipt);
    })
```

Your application runs after every provider, in every phase, so it has the last word: its config replaces packages' defaults, its services replace theirs, and its `booted` callbacks run once every provider has booted, like PHP Laravel's `booted` callbacks. A `booted` callback returns nothing, or a `laravel::Result` when it can fail.

When a closure grows past a few lines, give it a name, as the route files do: `.booted(boot)`, with `fn boot(app: &Container)` below. When a whole area grows, group its setup in a provider's `register`, using the corresponding registrar builders and `app.config()` rather than separate callback arguments.

<a name="the-order-of-things"></a>
## The Order of Things

Creation and asynchronous boot are separate:

1. Every provider's `config` sets its defaults, then the application's `with_config` runs.
2. Every provider's `register` runs in provider order with final configuration, declaring services and configuring all subsystems together.
3. Application registration callbacks (`with_services`, `with_events`, `with_sessions`, `with_cache`, `with_middleware`, `with_routing`, `with_views`, `with_logging`, `with_exceptions`, `with_commands` and `with_schedule`) run after all providers. Automatic listener discovery in the `app` crate precedes `with_events`. `with_config` is the earlier configuration override phase, not a registration callback.
4. `try_create` validates and freezes definitions, including routes, commands, scheduled tasks and the selected session driver. No singleton factories or boot hooks run yet.
5. Asynchronous boot builds every registered singleton in dependency order, including the selected session store, then runs every provider's `boot` in provider order, then application `booted` callbacks.

The eager container is intentional: after boot, synchronous service access is ready, and factory failures stop startup instead of appearing on an arbitrary request. A service may defer opening its connections until first use without deferring its own construction. Every console invocation boots the application; see [Console](console.md).

The [example package](../../omega-package/README.md) shows configuration, services, routes, middleware and embedded views in use, with tests from outside the framework. See [Package Development](packages.md) for the complete registration API.
