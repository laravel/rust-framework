# Service providers

- [Introduction](#introduction)
- [Writing service providers](#writing-service-providers)
    - [The config method](#the-config-method)
    - [The register method](#the-register-method)
    - [The boot method](#the-boot-method)
    - [Routes and middleware](#the-routes-and-middleware-methods)
    - [Sessions](#the-sessions-method)
    - [Views](#the-views-method)
    - [Logging](#the-logging-method)
    - [Exceptions](#the-exceptions-method)
    - [Events](#the-events-method)
    - [Commands](#the-commands-method)
    - [Scheduled tasks](#the-schedule-method)
    - [Ticks](#the-ticks-method)
    - [Rate limiters](#the-rate-limiters-method)
- [Registering providers](#registering-providers)
- [Your application doesn't need one](#your-application-doesnt-need-one)
- [The order of things](#the-order-of-things)

<a name="introduction"></a>
## Introduction

Service providers are how packages plug into a Laravel Omega application. A provider can add configuration, services, routes, middleware, views, events, console commands, and more. Laravel Omega sets up its own console commands, views, cache commands, and HTTP client the same way, with internal providers that always run before yours. With the `database` feature, it sets up database connections that way too. `app.providers()` lists only the providers your application added.

Your application doesn't need a provider of its own. `src/app.rs` has builder callbacks for everything a provider can do, and they always run after every provider, so a fresh application has none. As your application grows, you can group parts of it into providers, such as a `BillingServiceProvider`. See [Your application doesn't need one](#your-application-doesnt-need-one).

<a name="writing-service-providers"></a>
## Writing service providers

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
### The config method

The `config` method sets the defaults for the provider's own config sections, usually read from the environment. A package that [derives its sections](configuration.md#your-own-config-sections) sets them all with `config.discover(env!("CARGO_CRATE_NAME"), env)`. Your application's derived sections and config files run after every provider's `config`, so they can replace anything a provider sets here.

<a name="the-register-method"></a>
### The register method

The `register` method is where a provider does almost everything. It declares [services](container.md) and adds the package's routes, middleware, views, listeners, and commands. The configuration is already final, so you can read `app.config()` to decide what to register or which implementation to build.

`ServiceProvider` has three hooks: `config`, `register`, and `boot`. Besides `instance`, `singleton`, and `discover`, the `Registrar` gives you a builder for each part of the application: `events()`, `sessions()`, `cache()`, `routing()`, `middleware()`, `views()`, `logging()`, `exceptions()`, `commands()`, `schedule()`, `ticks()`, and `rate_limiters()`. The sections below show each one inside `register`.

A package can write its services as [service functions](container.md#service-functions) and [derived services](container.md#services-built-from-their-fields), and register them all, along with its tagged listeners, by calling `app.discover(env!("CARGO_CRATE_NAME"))` here.

Laravel Omega builds nothing during `register`, so you can't use services here. The `Registrar` has no way to resolve a service, so you can't use one too early by mistake. A service is built the first time something resolves it. Its factory resolves its dependencies at that point, and handlers and listeners receive theirs when they run.

Routes, views, and other definitions belong in `register` instead of `boot`, because the application validates them when it's created. Once the application is running, they don't change.

<a name="the-boot-method"></a>
### The boot method

The async `boot` method runs when the application boots, once every provider has registered. It receives a `&Container` with shared access to your services, so it's the place to validate them and initialize integrations. Resolving a service builds it if nothing has built it yet. Configure a service's settings in its factory instead of in `boot`:

```rust
async fn boot(&self, app: &Container) -> laravel::Result<()> {
    app.resolve::<Mailer>().await?.validate()
}
```

Returning an error stops the application from booting, and the message names your provider. That happens, for example, when a service that `boot` resolves isn't registered or fails to build. A panic also stops the application, and the message includes the file and line where the panic happened. Use `boot` for checks that should keep the application from starting at all. Services that `boot` doesn't resolve aren't built until something uses them, so they can't stop the application from starting.

<a name="the-routes-and-middleware-methods"></a>
### Routes and middleware

Inside `register`, `app.routing()` adds routes to the `web` or `api` group, or neither, the same way your route files do. `app.middleware()` adds global middleware, or middleware for the `web` and `api` groups. Read the configuration first, so a provider adds only what's enabled:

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

Use `app.sessions()` to register named [session drivers](session.md#session-stores-of-your-own). Register the store itself as an ordinary singleton, then resolve it in the driver's factory. Your application's `with_sessions` callbacks run after every provider, so they can replace a package's drivers.

`app.cache()` registers named [cache drivers](cache.md#custom-drivers) the same way. Each configured store that uses a driver gets its own factory call, with the store's definition and settings.

If a configured session or cache driver isn't registered, the application fails to start. The selected session driver's factory runs when a request first uses the session. A failing factory fails that request, and Laravel Omega runs it again for the next request. A cache driver's factory runs on its store's first cache operation. A failing factory fails that operation, and Laravel Omega runs it again for the next operation.

<a name="the-views-method"></a>
### Views

Use `app.views()` for view namespaces, engines, and shared data. Packages should [embed their views](packages.md#views), so a deployed application doesn't need the package's source files:

```rust
fn register(&self, app: &mut Registrar) {
    app.views().namespace("inspire", laravel::embed!("resources/views"));
}
```

See [Views](views.md) for engine registration and shared data.

<a name="the-logging-method"></a>
### Logging

Use `app.logging()` to add `tracing` layers alongside your application's log channels, so a package can send logs to a destination of its own, such as an error tracker. See [Sending logs elsewhere](logging.md#sending-logs-elsewhere) for details:

```rust
fn register(&self, app: &mut Registrar) {
    if app.config().section::<TelemetryConfig>().enabled {
        app.logging().layer(telemetry_layer());
    }
}
```

<a name="the-exceptions-method"></a>
### Exceptions

Use `app.exceptions()` to configure how the package's errors are [reported and rendered](errors.md#customizing-the-error-handler), such as their status, a renderer, or a reporter:

```rust
fn register(&self, app: &mut Registrar) {
    app.exceptions().status::<CardDeclined>(402);
}
```

Your application's `with_exceptions` runs after every provider's `register`, so its status mappings and renderers win over the package's. A renderer can return `None` to let an earlier one handle the error.

<a name="the-events-method"></a>
### Events

Use `app.events()` to register [event listeners](events.md):

```rust
fn register(&self, app: &mut Registrar) {
    app.events().listen(send_receipt);
}
```

Listeners resolve their `Inject<T>` arguments when an event is dispatched. Laravel Omega discovers only the `app` crate's `#[listener]` functions automatically. A package can discover its own by calling `app.discover(env!("CARGO_CRATE_NAME"))` here, which also registers its [service functions](container.md#service-functions), or `app.events().discover(..)` for its listeners alone.

<a name="the-commands-method"></a>
### Commands

Use `app.commands()` to register the package's [console commands](console.md#writing-commands):

```rust
fn register(&self, app: &mut Registrar) {
    app.commands().add::<SendEmails>();
}
```

Framework commands register first, then providers' commands, then your application's `with_commands` callbacks. Registering a command with the same name replaces the earlier one.

<a name="the-schedule-method"></a>
### Scheduled tasks

Use `app.schedule()` to add [scheduled tasks](scheduling.md):

```rust
fn register(&self, app: &mut Registrar) {
    app.commands().add::<SendEmails>();
    app.schedule().command("emails:send").daily_at("08:00");
}
```

Providers' tasks come first, in the order the providers were added, followed by your application's `with_schedule` callbacks. A task resolves its services when it runs, not when it's registered.

<a name="the-ticks-method"></a>
### Ticks

Use `app.ticks()` to add [ticks](tasks.md#ticks), which repeat while the server runs:

```rust
fn register(&self, app: &mut Registrar) {
    app.ticks().every(30.seconds(), refresh_flags).name("flags:refresh").immediately();
}
```

Providers' ticks come first, followed by your application's `with_ticks` callbacks. Two ticks can't share a name, so prefix a package's tick names with the package name, as in `flags:refresh`.

<a name="the-rate-limiters-method"></a>
### Rate limiters

Use `app.rate_limiters()` to define [named rate limiters](rate-limiting.md#named-limiters), which routes use with `Throttle::using`:

```rust
fn register(&self, app: &mut Registrar) {
    app.rate_limiters().define("billing:webhooks", |_request| Limit::per_minute(100));
}
```

Providers' limiters come first, followed by your application's `with_rate_limiters` callbacks, so an application limiter with the same name replaces a provider's.

<a name="registering-providers"></a>
## Registering providers

Register providers in `src/app.rs` with `with_providers`:

```rust
Application::configure()
    .with_providers(|providers| {
        providers.add(laravel_omega_package::InspireServiceProvider);
        providers.add(BillingServiceProvider);
    })
```

Providers run in the order they're added, so add packages first and your own providers after them. Your application's own callbacks always run last, wherever `with_providers` appears in the builder.

<a name="your-application-doesnt-need-one"></a>
## Your application doesn't need one

Laravel Omega applications don't need an `AppServiceProvider`, because the application builder can do anything a provider can:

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
| `app.ticks()` | `with_ticks` |
| `app.rate_limiters()` | `with_rate_limiters` |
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

Your application runs after every provider, in every phase, so it always has the last word. Its config replaces packages' defaults, its services replace theirs, and its `booted` callbacks run once every provider has booted. A `booted` callback receives the `Container` and returns a future. The future returns nothing, or a `laravel::Result` when the callback can fail:

```rust
.booted(|app| async move {
    app.resolve::<Mailer>().await?.validate()
})
```

When a closure grows past a few lines, give it a name, as the route files do: `.booted(boot)`, with `async fn boot(app: Container) -> laravel::Result<()>` below. When a whole area of your application grows, move its setup into a provider's `register`. Use the matching `Registrar` builders there, and `app.config()` in place of the callbacks' arguments.

<a name="the-order-of-things"></a>
## The order of things

Creating the application and booting it are separate steps. Creating it runs these steps in order:

1. Every provider's `config` sets its defaults, then Laravel Omega reads your application's [derived sections](configuration.md#your-own-config-sections), then your application's `with_config` runs.
2. Every provider's `register` runs, in the order the providers were added.
3. Laravel Omega discovers the `app` crate's [service functions](container.md#service-functions) and derived services.
4. Your application's registration callbacks run: `with_services`, `with_events`, `with_sessions`, `with_cache`, `with_middleware`, `with_routing`, `with_views`, `with_logging`, `with_exceptions`, `with_commands`, `with_schedule`, `with_ticks`, and `with_rate_limiters`. Laravel Omega discovers the `app` crate's listeners just before `with_events`.
5. The application checks what was registered, such as routes, commands, scheduled tasks, ticks, log channels, and the configured session and cache drivers. It builds no services.

Booting happens later, on the first request or command:

6. Every provider's `boot` runs, then your application's `booted` callbacks.

Laravel Omega builds a service the first time something resolves it, whether that's a boot hook, a request, or a command. A failing factory fails only what uses the service, and Laravel Omega tries the factory again the next time. Every console command boots the application too. See [Console](console.md).

The [example package](../../omega-package/README.md) uses configuration, services, routes, middleware, and embedded views, and has tests for them. See [Package development](packages.md) for more on building packages.
