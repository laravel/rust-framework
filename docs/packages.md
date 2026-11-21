# Package Development

- [Introduction](#introduction)
- [Creating a package](#creating-a-package)
- [Service providers](#service-providers)
    - [What a provider can add](#what-a-provider-can-add)
- [Installing a package](#installing-a-package)
    - [Adding the crate](#adding-the-crate)
    - [Enabling package features](#enabling-package-features)
    - [Registering the provider](#registering-the-provider)
- [Configuration](#configuration)
- [Services](#services)
- [Routes](#routes)
- [Middleware](#middleware)
- [Views](#views)
- [Assets](#assets)
    - [Building assets with Vite](#building-assets-with-vite)
- [Migrations](#migrations)
- [Commands and scheduled tasks](#commands)
- [Errors](#errors)
- [Logging](#logging)
- [Head metadata](#head-metadata)
- [Checks at boot](#checks-at-boot)
- [Testing packages](#testing-packages)

<a name="introduction"></a>
## Introduction

Packages are the primary way to extend Laravel with reusable functionality, from a payment provider client to a full admin panel with its own routes, views, and database tables.

General-purpose Rust crates such as `reqwest` and `chrono` work in any application by adding them to `Cargo.toml`. Laravel packages go further: they are standard Rust library crates that depend on `laravel-rust` and integrate with an application through a [service provider](#service-providers), adding configuration, services, routes, views, assets, and migrations.

To illustrate each piece, we'll build `example-package`, a package that serves inspiring quotes with its own configuration, service, routes, middleware, views, and stylesheet.

<a name="creating-a-package"></a>
## Creating a package

Create a library crate with `cargo new --lib`, then add `laravel-rust` with default features disabled:

```shell
cargo add laravel-rust --no-default-features
```

Because Cargo unifies enabled features across the dependency graph, keeping default features enabled in a package would force Inertia and MiniJinja onto every application that installs it. Enable `inertia` only if your package uses `laravel::inertia`, `minijinja` only if it calls the MiniJinja engine directly, and `database` if it ships [migrations](#migrations).

<a name="service-providers"></a>
## Service providers

A service provider is a struct implementing `ServiceProvider` that serves as the entry point for everything your package registers:

```rust
use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::foundation::ServiceProvider;

pub struct InspireServiceProvider;

impl ServiceProvider for InspireServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        // Register your package's default configuration...
    }

    fn register(&self, app: &mut Registrar) {
        // Register services, routes, views, commands, and more...
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        // Validate configuration or run startup checks...

        Ok(())
    }
}
```

All three methods are optional. Laravel invokes them in order:

1. **`config`** runs on every provider to register default [configuration](#configuration). Application configuration runs afterward so application settings override package defaults.
2. **`register`** runs on every provider to bind services, routes, views, commands, and other hooks. Configuration is final at this stage, so you can inspect `app.config()` to decide what to register.
3. **`boot`** runs once during application startup, before serving requests or running commands. Use it to resolve services and perform [startup checks](#checks-at-boot).

`register` cannot resolve services directly because services are constructed lazily on first use. When one service depends on another, resolve the dependency inside the service's factory.

<a name="what-a-provider-can-add"></a>
### What a provider can add

Inside `register`, `Registrar` exposes builders corresponding to the callbacks in an application's `src/app.rs`:

| Builder | Registers | Counterpart in `src/app.rs` |
| --- | --- | --- |
| `routing()` | [Routes](#routes) and embedded [assets](#assets) | `with_routing` |
| `middleware()` | Global, `web`, and `api` [middleware](#middleware) | `with_middleware` |
| `views()` | [View](#views) namespaces, engines, and shared data | `with_views` |
| `events()` | [Event listeners](events.md) | `with_events` |
| `commands()` | [Console commands](#commands) | `with_commands` |
| `schedule()` | [Scheduled tasks](#commands) | `with_schedule` |
| `ticks()` | [Ticks](tasks.md#ticks) that repeat while serving | `with_ticks` |
| `exceptions()` | Custom [error](#errors) statuses and renderers | `with_exceptions` |
| `logging()` | Custom [`tracing` layers](#logging) | `with_logging` |
| `head()` | Default [`<head>` tags](#head-metadata) | `with_head` |
| `migrations()` | Package [migrations](#migrations) | `with_migrations` |
| `sessions()`, `cache()`, `mail()`, `queue()`, `features()` | Custom drivers such as a [session store](session.md#session-stores-of-your-own) or [cache store](cache.md#custom-drivers) | `with_services` |

Packages cannot register [authentication guards](authentication.md#registering-a-guard); only the application registers guards via `with_auth`.

<a name="installing-a-package"></a>
## Installing a package

Installing a package takes two steps: adding the crate to your application and registering its service provider.

<a name="adding-the-crate"></a>
### Adding the crate

From your application's root directory, add the package with `cargo add`:

```shell
cargo add example-package
```

Cargo adds the crate under `[dependencies]` in `Cargo.toml`:

```toml
[dependencies]
example-package = "0.1.0"
```

<a name="enabling-package-features"></a>
### Enabling package features

Packages may place optional functionality behind Cargo features (for example, a `pdf` feature for exporting quotes as PDFs) so applications only compile what they use:

```shell
cargo add example-package --features pdf
```

Or enable features directly in `Cargo.toml`:

```toml
example-package = { version = "0.1.0", features = ["pdf"] }
```

You do not need to manually enable Laravel features required by a package; Cargo combines the package's required features with your application's automatically.

<a name="registering-the-provider"></a>
### Registering the provider

Register the package's service provider in `src/app.rs` using `with_providers`:

```rust
use laravel::Application;

Application::configure()
    .with_providers(|providers| {
        providers.add(example_package::InspireServiceProvider);
    })
```

Providers execute in the order they are added, and later providers override earlier ones for conflicting bindings. Application callbacks such as `with_config` and `with_middleware` always run after all providers, regardless of where `with_providers` appears, allowing applications to customize or replace package defaults.

<a name="configuration"></a>
## Configuration

Most packages expose settings such as API keys or feature toggles. Define a [configuration section](configuration.md#your-own-config-sections) by deriving `Section`:

```rust
use laravel::config::Section;

#[derive(Debug, Clone, Section)]
pub struct InspireConfig {
    #[env("INSPIRE_HEADER", default = true)]
    pub header: bool,
    #[env("INSPIRE_QUOTES", separator = "|")]
    pub quotes: Vec<String>,
}
```

In your provider's `config` method, call `config.discover` to load every derived section in your crate from the environment:

```rust
fn config(&self, config: &mut Config, env: &Env) {
    config.discover(env!("CARGO_CRATE_NAME"), env);
}
```

Because application configuration runs afterward, an application can override individual fields while keeping your defaults (`section_mut` requires `Clone`):

```rust
Application::configure()
    .with_config(|config, _| {
        config.section_mut::<InspireConfig>().header = false;
    })
```

<a name="services"></a>
## Services

Register your package's [services](container.md) inside `register`. For example, this registers a `Quotes` singleton initialized from `InspireConfig`:

```rust
use laravel::container::Registrar;

#[derive(Clone)]
pub struct Quotes {
    quotes: Vec<String>,
}

impl Quotes {
    pub fn new(quotes: Vec<String>) -> Self {
        Self { quotes }
    }

    pub fn all(&self) -> &[String] {
        &self.quotes
    }
}

fn register(&self, app: &mut Registrar) {
    app.singleton(async |app| {
        let config = app.config().section::<InspireConfig>();

        Ok(Quotes::new(config.quotes.clone()))
    });
}
```

Because singleton factories run lazily on first resolution, they always see the application's final configuration.

You may also define services using [`#[singleton]` or `#[bind]`](container.md#service-functions) and call `app.discover` to register all attribute-based services, command functions, listeners, and scheduled tasks in your crate at once:

```rust
use laravel::config::Section;
use laravel::container::singleton;

#[singleton]
async fn quotes(config: Section<InspireConfig>) -> laravel::Result<Quotes> {
    Ok(Quotes::new(config.quotes.clone()))
}

fn register(&self, app: &mut Registrar) {
    app.discover(env!("CARGO_CRATE_NAME"));
}
```

Applications can inject your service with `Inject<Quotes>` or replace it in `with_services`.

<a name="routes"></a>
## Routes

Register routes in the `web` or `api` group through `app.routing()`:

```rust
use laravel::container::{Inject, Registrar};

fn register(&self, app: &mut Registrar) {
    app.routing().web(|route| {
        route.get("/inspire", inspire);
    });
}

/// `GET /inspire`: every quote, one per line.
pub async fn inspire(quotes: Inject<Quotes>) -> String {
    quotes.all().join("\n")
}
```

Make your route handlers `pub`. Because [routes are identified by their handlers](routing.md#routes-are-identified-by-their-handlers), applications link to package routes via the handler path, such as `laravel::url::route(example_package::inspire, ())`.

<a name="middleware"></a>
## Middleware

Register [middleware](middleware.md) through `app.middleware()`. Since configuration is already final during `register`, you can conditionally skip registering middleware when its setting is disabled:

```rust
use laravel::container::Registrar;

fn register(&self, app: &mut Registrar) {
    if app.config().section::<InspireConfig>().header {
        app.middleware().web(|web| {
            web.append(AddInspiration);
        });
    }
}
```

Applications run `with_middleware` after all providers and can remove package middleware with `web.remove::<AddInspiration>()`.

<a name="views"></a>
## Views

Because a deployed Laravel application is a single binary without your package's source tree, embed package templates using `laravel::embed!` (resolved relative to your package's `Cargo.toml`) and register them under a namespace:

```rust
use laravel::container::Registrar;

fn register(&self, app: &mut Registrar) {
    app.views().namespace("inspire", laravel::embed!("resources/views"));
}
```

Render namespaced views with `view("inspire::quote", data! { quote })`. Applications can override any package view by placing a file at `resources/views/vendor/inspire/quote.html`.

Your package does not need to enable the `minijinja` feature for `.html` views in production, since the application provides the engine. Enable it in dev-dependencies for your package's own tests:

```shell
cargo add --dev laravel-rust --no-default-features --features minijinja
```

In debug builds, Laravel reads embedded files directly from your package directory so template edits appear without recompiling (adding a new file still requires a rebuild).

<a name="assets"></a>
## Assets

Embed stylesheets, scripts, and images with `laravel::embed!` and register them via `app.routing().assets(..)`. Laravel serves them under `/vendor/<namespace>/<path>`:

```rust
use laravel::container::Registrar;

fn register(&self, app: &mut Registrar) {
    app.routing().assets("inspire", laravel::embed!("public"));
}
```

Reference package assets using [`vendor_asset`](urls.md#package-assets) in Rust or templates:

```html
<link rel="stylesheet" href="{{ vendor_asset("inspire", "inspire.css") }}">
```

Laravel appends a content hash query string (`/vendor/inspire/inspire.css?id=34b6aba9…`) for cache busting. Applications can override any asset by placing a replacement file in `public/vendor/inspire/`.

<a name="building-assets-with-vite"></a>
### Building assets with Vite

If your package compiles JavaScript or CSS with Vite, build the assets before publishing, include the built directory in your published crate, and embed it with `laravel::embed!` so consuming applications do not need Node or Vite.

For a single entry point, this Vite 8 configuration outputs deterministic filenames (`dist/app.js` and `dist/style.css`):

```js
import { defineConfig } from 'vite';

export default defineConfig({
    base: '/vendor/dashboard/',
    publicDir: false,
    build: {
        outDir: 'dist',
        cssCodeSplit: false,
        rolldownOptions: {
            input: 'resources/js/app.js',
            output: {
                entryFileNames: 'app.js',
                assetFileNames: '[name][extname]',
                codeSplitting: false,
            },
        },
    },
});
```

Import your CSS from the JavaScript entry point (`import '../css/app.css'`) and set `base` to `/vendor/<namespace>/` so relative font and image URLs resolve properly. Register the build directory and link the assets from your views:

```rust
fn register(&self, app: &mut Registrar) {
    app.routing().assets("dashboard", laravel::embed!("dist"));
}
```

```html
<link rel="stylesheet" href="{{ vendor_asset("dashboard", "style.css") }}">
<script type="module" src="{{ vendor_asset("dashboard", "app.js") }}"></script>
```

<a name="including-the-build-in-the-published-crate"></a>
#### Including the build in the published crate

Because `embed!` reads built files when an application compiles your package, explicitly include `dist/**` in `Cargo.toml` even if `.gitignore` ignores it:

```toml
[package]
include = ["src/**", "resources/views/**", "dist/**", "Cargo.toml", "README.md", "LICENSE"]
```

Build your assets before publishing and verify the packaged file list:

```shell
npx vite build
cargo package --list
```

<a name="migrations"></a>
## Migrations

Packages that store database tables can ship [migrations](migrations.md) and register them via `app.migrations()`. Running `migrate` in an application executes package and application migrations together in filename order:

```rust
use laravel::container::Registrar;

fn register(&self, app: &mut Registrar) {
    app.migrations().add(laravel::db::migrations!("database/migrations"));
}
```

Add a `build.rs` in your package so Cargo recompiles when new migration files are added:

```rust
fn main() {
    println!("cargo::rerun-if-changed=database/migrations");
}
```

<a name="commands"></a>
## Commands and scheduled tasks

Package [console commands](console.md#writing-commands) inject services using `Inject<T>` like application commands:

```rust
use laravel::console::{Console, command};
use laravel::container::Inject;

/// List every inspiring quote.
#[command("inspire:list")]
pub async fn list_quotes(console: &mut Console, quotes: Inject<Quotes>) {
    for quote in quotes.all() {
        console.line(quote);
    }
}
```

Calling `app.discover(env!("CARGO_CRATE_NAME"))` registers all `#[command]` functions in your crate. Register [command structs](console.md#command-structs) explicitly with `app.commands().add::<ListQuotes>()`. Applications can override a package command by registering a command with the same name.

Schedule recurring package tasks through `app.schedule()`:

```rust
fn register(&self, app: &mut Registrar) {
    app.schedule().command("billing:sync-invoices").daily_at("08:00");
}
```

Scheduled package tasks run automatically wherever the application runs its scheduler.

<a name="errors"></a>
## Errors

Attach HTTP status codes to domain errors using [`#[derive(Status)]`](errors.md#errors-with-their-own-status) so applications do not have to map each package error manually:

```rust
use laravel::exceptions::Status;

#[derive(Debug, thiserror::Error, Status)]
#[error("The card was declined.")]
#[status(402)]
pub struct CardDeclined;
```

For additional error configuration, use `app.exceptions()` in `register` (matching the application's `with_exceptions` builder). Application settings registered in `with_exceptions` take precedence over package settings for the same error type.

<a name="logging"></a>
## Logging

Packages can attach custom `tracing` layers (such as an error tracker or telemetry exporter) through `app.logging()`:

```rust
use laravel::container::Registrar;

fn register(&self, app: &mut Registrar) {
    if app.config().section::<TelemetryConfig>().enabled {
        app.logging().layer(telemetry_layer());
    }
}
```

To learn how to build and filter custom `tracing` layers, check out [sending logs elsewhere](logging.md#sending-logs-elsewhere) in the logging guide.

<a name="head-metadata"></a>
## Head metadata

Merge default [`<head>` tags](head.md) into every page through `app.head()`:

```rust
use laravel::container::Registrar;
use laravel::head::Head;

fn register(&self, app: &mut Registrar) {
    app.head().defaults(Head::new().theme_color("#ffffff"));
}
```

The application's `with_head` runs after every package, so application defaults take precedence.

<a name="checks-at-boot"></a>
## Checks at boot

Returning an error from `boot` prevents the application from starting, catching misconfigurations at deploy time rather than on the first request:

```rust
use laravel::container::Container;
use laravel::http::HeaderValue;

async fn boot(&self, app: &Container) -> laravel::Result<()> {
    if !app.config().section::<InspireConfig>().header {
        return Ok(());
    }

    let quotes = app.resolve::<Quotes>().await?;

    if let Some(quote) = quotes
        .all()
        .iter()
        .find(|quote| HeaderValue::from_str(quote).is_err())
    {
        return Err(laravel::abort_with(
            500,
            format!("The quote `{quote}` can't be sent in a header."),
        ));
    }

    Ok(())
}
```

The startup error names your provider so developers can immediately identify the failing package. Reserve `boot` for startup checks like this; keep registrations in `register` and service initialization in service factories.

To check paths your package is configured with, such as pages it serves, read the application's routes with `laravel::routing::routes()`.

<a name="testing-packages"></a>
## Testing packages

Write integration tests for your package by building a minimal test application with `for_testing`:

```rust
use example_package::InspireServiceProvider;
use laravel::testing::prelude::*;

fn app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(InspireServiceProvider);
        })
        .create()
}

#[laravel::test(app = app)]
async fn the_package_route_responds_with_a_quote(app: Application) {
    app.get("/inspire").await.assert_ok();
}
```

`#[laravel::test(app = app)]` constructs and boots the test application with a fixed environment, encryption key, and in-memory session and cache. Override package settings in tests using `with_config` or `with_envs([("INSPIRE_HEADER", "false")])`. To explore HTTP assertions, authentication, and fakes, check out the [testing guide](testing.md).
