# Service Providers

- [Introduction](#introduction)
- [Writing Service Providers](#writing-service-providers)
    - [The Config Method](#the-config-method)
    - [The Register Method](#the-register-method)
    - [The Boot Method](#the-boot-method)
    - [The Routes and Middleware Methods](#the-routes-and-middleware-methods)
    - [The Views Method](#the-views-method)
    - [The Logging Method](#the-logging-method)
    - [The Exceptions Method](#the-exceptions-method)
    - [The Events Method](#the-events-method)
    - [The Sessions Method](#the-sessions-method)
    - [The Commands Method](#the-commands-method)
- [Registering Providers](#registering-providers)
- [Your Application Doesn't Need One](#your-application-doesnt-need-one)
- [The Order of Things](#the-order-of-things)

<a name="introduction"></a>
## Introduction

Service providers are how packages plug into a Laravel Omega application. A provider can add services, configuration, routes, middleware, views, events and console commands.

The framework also has internal service providers for its console commands and view defaults. The view provider shares an empty `errors` map and registers MiniJinja for `.html` templates when the `minijinja` feature is enabled. They use the same hooks and run before package and application providers in every phase, including boot. The application's builder callbacks run last in each phase. `app.providers()` lists only providers explicitly registered by the application; internal providers are managed by the framework.

Your application doesn't need one. `src/app.rs` has a builder method for every provider hook, and it always runs after every provider, so a fresh application has no providers of its own. As your application grows, you may still group parts of it into providers, such as a `BillingServiceProvider`. See [Your Application Doesn't Need One](#your-application-doesnt-need-one).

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
    }

    fn routes(&self, routing: &mut Routing, config: &Config) {
        if config.section::<StripeConfig>().webhooks {
            routing.web(|route| {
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

The `register` method declares [services](container.md). By the time it runs, the configuration is final, so `app.config()` can decide which services to register, or which implementation to build.

Nothing is built yet during `register`, so services can't be used here. A service's factory resolves what it depends on when it's built. Using a service too early isn't something you need to remember to avoid: the `Registrar` simply has no way to do it.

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
### The Routes and Middleware Methods

The `routes` method adds routes, to the `web` or `api` group or neither, just as your route files do. The `middleware` method adds global middleware, or middleware for the `web` and `api` groups. Both receive the final configuration, so a provider can add only what's enabled:

```rust
fn middleware(&self, middleware: &mut MiddlewareConfig, config: &Config) {
    if config.section::<InspireConfig>().header {
        middleware.web(|web| {
            web.append(AddInspiration);
        });
    }
}
```

Your application's own `with_middleware` runs after every provider's `middleware`, so it can remove anything a package added.

<a name="the-sessions-method"></a>
### The Sessions Method

The `sessions` hook registers named [session driver factories](session.md#session-stores-of-your-own) with the final configuration. The application's `with_sessions` callbacks run after every provider, so they can replace package defaults. The selected name is checked during application creation; its async factory runs once during application boot using the container resolver, before provider `boot` hooks. Register stores as ordinary singletons in `register`, then resolve them in the named factory. An unregistered name stops application creation; factory failures stop boot.

<a name="the-views-method"></a>
### The Views Method

The `views` hook registers a package's view namespaces, engines and shared data. It receives the final configuration, just like `with_views`. Packages should [embed their views](packages.md#views), so a deployed application doesn't need the package's source files:

```rust
use laravel::view::ViewConfig;

fn views(&self, views: &mut ViewConfig, _config: &Config) {
    views.namespace("inspire", laravel::embed!("resources/views"));
}
```

See [Views](views.md) for engine registration and shared data.

<a name="the-logging-method"></a>
### The Logging Method

The `logging` method adds `tracing` layers alongside your application's log channels, so a package can send logs somewhere of its own, such as an error tracker. See [Sending Logs Elsewhere](logging.md#sending-logs-elsewhere):

```rust
fn logging(&self, logging: &mut LogLayers, config: &Config) {
    if config.section::<TelemetryConfig>().enabled {
        logging.layer(telemetry_layer());
    }
}
```

<a name="the-exceptions-method"></a>
### The Exceptions Method

The `exceptions` method configures how the package's errors are [reported and rendered](errors.md#customizing-the-error-handler): their status, a renderer, or a reporter:

```rust
fn exceptions(&self, exceptions: &mut Exceptions, config: &Config) {
    exceptions.status::<CardDeclined>(402);
}
```

Your application's own `with_exceptions` runs after every provider's `exceptions`, so its status mappings and renderers take precedence over the package's. A renderer can return `None` to let an earlier one handle the error.

<a name="the-events-method"></a>
### The Events Method

The `events` hook registers [event listeners](events.md) with the final configuration, before services are built:

```rust
use laravel::event::Dispatcher;

fn events(&self, events: &mut Dispatcher, _config: &Config) {
    events.listen(send_receipt);
}
```

Listeners resolve their `Inject<T>` arguments when an event is dispatched. Providers run first, then tagged listeners in the `app` crate are discovered automatically, then the application's `with_events` callbacks run. Packages may discover their own `#[listener]` functions by calling `events.discover(env!("CARGO_CRATE_NAME"))` here.

<a name="the-commands-method"></a>
### The Commands Method

The `commands` hook registers the package's [console commands](console.md#writing-commands), with the final configuration:

```rust
use laravel::console::Commands;

fn commands(&self, commands: &mut Commands, _config: &Config) {
    commands.add::<SendEmails>();
}
```

Register definitions here; services are built when the application boots. Framework commands register first, followed by providers, then the application's `with_commands` callbacks. Registering the same name replaces a command in dispatch, listings and help.

<a name="registering-providers"></a>
## Registering Providers

Providers are registered in `src/app.rs`, with `with_providers`, which plays the part of PHP Laravel's `bootstrap/providers.php`:

```rust
Application::configure()
    .with_providers(|providers| {
        providers.add(laravel_omega_package::InspireServiceProvider);
        providers.add(BillingServiceProvider);
    })
```

Providers run in the order they're added, so add packages' first and your own after them. Your application itself runs last, wherever `with_providers` is in the builder.

<a name="your-application-doesnt-need-one"></a>
## Your Application Doesn't Need One

PHP Laravel applications start with an `AppServiceProvider`. Laravel Omega applications don't: every provider hook has a twin on the application builder, taking the same arguments, so `src/app.rs` can do anything a provider can:

| Provider hook | In `src/app.rs` |
| --- | --- |
| `config` | `with_config` |
| `register` | `with_services` |
| `boot` | `booted` |
| `routes` | `with_routing` |
| `middleware` | `with_middleware` |
| `views` | `with_views` |
| `logging` | `with_logging` |
| `exceptions` | `with_exceptions` |
| `commands` | `with_commands` |
| `events` | `with_events` |
| `sessions` | `with_sessions` |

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

When a closure grows past a few lines, give it a name, as the route files do: `.booted(boot)`, with `fn boot(app: &Container)` below. When a whole area of your application grows, move its closures into a provider of its own. The bodies move unchanged, since each hook takes the same arguments as its twin.

<a name="the-order-of-things"></a>
## The Order of Things

Providers run in the order they're added, one hook at a time:

1. Every provider's `config` sets its defaults, then the application's `with_config` runs.
2. Every provider's `events`, then automatic listener discovery in the `app` crate, then the application's `with_events`, with the final configuration.
3. Every provider's `register`, then the application's `with_services`.
4. Every provider's `sessions`, then the application's `with_sessions`, then the selected session factory is registered with the container.
5. Every provider's `middleware`, then the application's `with_middleware`.
6. Every provider's `routes`, then the application's `with_routing`.
7. Every provider's `views`, then the application's `with_views`.
8. Every provider's `logging`, then the application's `with_logging`.
9. Every provider's `exceptions`, then the application's `with_exceptions`.
10. Every provider's `commands`, then the application's `with_commands`.
11. When the application boots: every service is built, then every provider's `boot` runs, then the application's `booted` callbacks.

The [example package](../../omega-package/README.md) shows configuration, services, routes, middleware and embedded views in use, with tests from outside the framework. See [Package Development](packages.md) for the full set of hooks.
