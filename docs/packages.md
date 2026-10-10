# Package Development

- [Introduction](#introduction)
- [Creating a Package](#creating-a-package)
- [Service Providers](#service-providers)
- [Commands](#commands)
- [Configuration](#configuration)
- [Services](#services)
- [Routes](#routes)
- [Middleware](#middleware)
- [Views](#views)
- [Assets](#assets)
- [Logging](#logging)
- [Errors](#errors)
- [Checks at Boot](#checks-at-boot)
- [Installing a Package](#installing-a-package)
- [Testing Packages](#testing-packages)

<a name="introduction"></a>
## Introduction

Packages are the primary way of adding functionality to Laravel Omega. A package might be anything from a client for a payment provider to a complete admin panel. A Laravel Omega package is an ordinary Rust crate that depends on `laravel`, and adds itself to an application through a [service provider](providers.md).

Throughout this page, we'll look at `laravel-omega-package`, a small package of inspiring quotes, much like PHP Laravel's `php artisan inspire`. It adds config, a service, routes, middleware, a view and a stylesheet, and checks itself at boot, and it's tested from outside the framework, just as your packages will be.

<a name="creating-a-package"></a>
## Creating a Package

A package is a library crate that depends on `laravel`. Turn off Laravel Omega's default features, and turn on only the ones your package uses:

```toml
[dependencies]
laravel-omega = { path = "../omega-framework", default-features = false }
```

These sibling paths are needed in the current workspace; published packages will use versions.

Cargo adds up every crate's features, so a package that depends on `laravel` with its defaults turns on Inertia and MiniJinja in every application that installs it, even one built without them. Turn on `inertia` only if your package uses `laravel::inertia`, and `minijinja` only if it uses the MiniJinja engine itself. Shipping `.html` views doesn't need it: they're rendered by whichever engine the application registered.

<a name="service-providers"></a>
## Service Providers

A service provider is the connection point between your package and Laravel Omega. Everything a package adds to an application goes through it:

```rust
use laravel::exceptions::Exceptions;
use laravel::prelude::*;
use laravel::view::ViewConfig;

pub struct InspireServiceProvider;

impl ServiceProvider for InspireServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) { /* ... */ }
    fn register(&self, app: &mut Registrar) { /* ... */ }
    fn boot(&self, app: &Container) -> laravel::Result<()> { /* ... */ Ok(()) }
    fn sessions(&self, sessions: &mut laravel::session::Drivers, config: &Config) { /* ... */ }
    fn routes(&self, routing: &mut Routing, config: &Config) { /* ... */ }
    fn middleware(&self, middleware: &mut MiddlewareConfig, config: &Config) { /* ... */ }
    fn views(&self, views: &mut ViewConfig, config: &Config) { /* ... */ }
    fn logging(&self, logging: &mut LogLayers, config: &Config) { /* ... */ }
    fn exceptions(&self, exceptions: &mut Exceptions, config: &Config) { /* ... */ }
    fn commands(&self, commands: &mut laravel::console::Commands, config: &Config) { /* ... */ }
}
```

Every method is optional, so implement only the ones your package needs. The [service provider documentation](providers.md) covers each of them, and the order they run in.

<a name="commands"></a>
## Commands

Packages can add [typed console commands](console.md#writing-commands) through the provider's `commands` hook:

```rust
fn commands(&self, commands: &mut laravel::console::Commands, _config: &Config) {
    commands.add::<Install>();
}
```

The hook receives final configuration. The application boots before a command runs, and `handle` can take `Inject<T>` services just like HTTP handlers. Applications can replace a package command through `with_commands` by registering the same name. No additional framework feature or direct clap dependency is required.

<a name="configuration"></a>
## Configuration

A package's configuration is a config section of its own: a type, following the same shape as Laravel Omega's own sections. Its `Default` holds the package's defaults, and its `from_env` reads environment variables over them:

```rust
#[derive(Debug, Clone)]
pub struct InspireConfig {
    pub header: bool,
    pub quotes: Vec<String>,
}

impl Default for InspireConfig {
    fn default() -> Self {
        Self { header: true, quotes: Vec::new() }
    }
}

impl InspireConfig {
    pub fn from_env(env: &Env) -> Self {
        let default = Self::default();

        Self {
            header: env.get("INSPIRE_HEADER").unwrap_or(default.header),
            quotes: env
                .get::<String>("INSPIRE_QUOTES")
                .map_or(default.quotes, |quotes| quotes.split('|').map(|quote| quote.trim().to_owned()).collect()),
        }
    }
}
```

The provider sets the section in its `config` method:

```rust
fn config(&self, config: &mut Config, env: &Env) {
    config.set(InspireConfig::from_env(env));
}
```

The application's own config files run afterwards, so an application has the last word. It changes one setting with `section_mut`, keeping the rest as your package set them, like a PHP Laravel application's published config file overriding the keys that `mergeConfigFrom` merged:

```rust
config.section_mut::<InspireConfig>().header = false;
```

Or it replaces the whole section, with `config.set(InspireConfig { .. })`. For `section_mut`, your section must implement `Clone`. Invalid environment variables your package reads are reported along with the application's, when it starts.

<a name="services"></a>
## Services

Register your package's services in `register`. A singleton's factory runs when the application boots, so it sees the final configuration, including anything the application changed:

```rust
fn register(&self, app: &mut Registrar) {
    app.singleton(|app| async move {
        let config = app.config().section::<InspireConfig>();

        Ok(Quotes::new(config.quotes.clone()))
    });
}
```

Applications then take your service as an `Inject<Quotes>` argument, change it in their `booted` callbacks, or replace it by registering their own with `with_services`. See the [service container](container.md).

<a name="routes"></a>
## Routes

Add routes in `routes`, to the `web` or `api` group:

```rust
fn routes(&self, routing: &mut Routing, _config: &Config) {
    routing.web(|route| {
        route.get("/inspire", inspire);
    });
}

/// `GET /inspire`: a random quote.
pub async fn inspire(quotes: Inject<Quotes>) -> String {
    quotes.random().to_owned()
}
```

Make your handlers public. Since [routes are identified by their handlers](routing.md#routes-are-identified-by-their-handlers), that's what lets applications link to your routes: `laravel::url::route(laravel_omega_package::inspire, ())`.

<a name="middleware"></a>
## Middleware

Add middleware in `middleware`. It receives the final configuration, so a package can add only what's enabled, rather than checking on every request:

```rust
fn middleware(&self, middleware: &mut MiddlewareConfig, config: &Config) {
    if config.section::<InspireConfig>().header {
        middleware.web(|web| {
            web.append(AddInspiration);
        });
    }
}
```

The application's own `with_middleware` runs afterwards, so it can remove your middleware with `web.remove::<AddInspiration>()`.

<a name="views"></a>
## Views

A PHP Laravel package's files are deployed with the application, in `vendor/`. A Rust binary is deployed without its dependencies' sources, so a package embeds its files in the binary instead, with `laravel::embed!`. It takes a directory relative to your package's `Cargo.toml`, and leaves out files whose names start with a dot.

A package ships views of its own by embedding them and registering them under a namespace in `views`, like PHP Laravel's `loadViewsFrom`:

```rust
fn views(&self, views: &mut ViewConfig, config: &Config) {
    views.namespace("inspire", laravel::embed!("resources/views"));
}
```

Its views are then named with the namespace, as in `view("inspire::quote", data! { quote })`. An application overrides one with its own file in `resources/views/vendor/inspire`. The same hook can share data with every view, or add a [template engine](views.md#other-template-engines).

Your views are rendered by the application's engine for their extension, so a package with `.html` views doesn't need Laravel Omega's `minijinja` feature; its tests do, as a dev-dependency:

```toml
[dev-dependencies]
laravel-omega = { path = "../omega-framework", default-features = false, features = ["minijinja"] }
```

While you work on your package, debug mode reads its views from your package's directory rather than the binary, so your edits show without a rebuild. Adding a file is different: Cargo can't watch a directory, so touch a source file, or rebuild, for the binary to include it.

<a name="assets"></a>
## Assets

A package's stylesheets, scripts and images are embedded the same way, and served by Laravel Omega at `/vendor/<namespace>/<path>`, where a PHP Laravel package would publish them. Register them in `routes`:

```rust
fn routes(&self, routing: &mut Routing, config: &Config) {
    routing.assets("inspire", laravel::embed!("public"));
}
```

Link to an asset with `vendor_asset`, in Rust or in a view:

```html
<link rel="stylesheet" href="{{ vendor_asset("inspire", "inspire.css") }}">
```

Its URL has a hash of the file in it, `/vendor/inspire/inspire.css?id=34b6aba9…`, so it changes whenever the file does, and browsers may keep a long-lived cached copy. There's nothing for applications to publish again when they update your package.

An application replaces one of your assets with its own file in `public/vendor/inspire`, which is served first.

<a name="building-assets-with-vite"></a>
### Building Assets with Vite

A package can have its own Vite setup. Build its JavaScript and CSS before publishing the crate, include the finished files in the crate, and embed them when the consuming application compiles. Applications don't need Node or Vite to use those built assets, and deployed binaries don't need the package's source directory.

For a single JavaScript entry point, this Vite 8 configuration produces a predictable `dist/app.js` and, if the entry imports CSS, `dist/style.css`:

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

Import your stylesheet from the entry point, for example `import '../css/app.css'`. Disabling code splitting puts dynamically imported JavaScript in the same bundle, giving up lazy loading; use one entry point for this setup. CSS is extracted into a separate stylesheet, not put inside the JavaScript. With Vite 7, use `rollupOptions` instead of `rolldownOptions`, and `inlineDynamicImports: true` instead of `codeSplitting: false`.

The `base` matches the URL prefix where the package serves its files, so generated references to fonts, images and other assets resolve correctly. `publicDir: false` disables Vite's separate public-directory copying; import assets from your source files instead. Include the whole build directory, since images, fonts and workers may still be separate files.

Register the built directory in your provider:

```rust
fn routes(&self, routing: &mut Routing, _config: &Config) {
    routing.assets("dashboard", laravel::embed!("dist"));
}
```

Your package view can link to the known filenames without a manifest:

```html
<link rel="stylesheet" href="{{ vendor_asset("dashboard", "style.css") }}">
<script type="module" src="{{ vendor_asset("dashboard", "app.js") }}"></script>
```

Omit the stylesheet tag if your build doesn't produce CSS. `vendor_asset` adds a content hash to each URL, so these stable filenames still get cache-busting URLs when the package updates.

#### Including the Build in the Published Crate

Building the files isn't enough: Cargo must include them in the published crate so `embed!` can read them when an application compiles your package. Add an explicit `include` list under your existing `[package]` section in `Cargo.toml`, adapting it to cover all files your crate needs:

```toml
[package]
# Keep your existing name, version and other metadata.
include = ["src/**", "resources/views/**", "dist/**", "Cargo.toml", "README.md", "LICENSE"]
```

An explicit list includes `dist` even if it is Git-ignored. If your crate has a build script or other compile-time files, include those too. Run your Vite build, then inspect the package contents before publishing:

```bash
npx vite build
cargo package --list
```

Check that the output lists `dist/app.js`, `dist/style.css` if present, and every other required build file. Rebuild the assets before each release; Cargo doesn't run Vite for you.

<a name="logging"></a>
## Logging

A package can send the application's logs somewhere of its own, such as an error tracker, by adding a `tracing` layer in `logging`. It receives the final configuration, so it can add the layer only when it's enabled:

```rust
fn logging(&self, logging: &mut LogLayers, config: &Config) {
    if config.section::<TelemetryConfig>().enabled {
        logging.layer(telemetry_layer());
    }
}
```

The layer receives events alongside the application's log channels, and the application's own `with_logging` runs afterwards. See [Sending Logs Elsewhere](logging.md#sending-logs-elsewhere).

<a name="errors"></a>
## Errors

A package configures how its own errors are reported and rendered in `exceptions`, which receives the same `Exceptions` an application's `with_exceptions` does. Give an error that isn't a failure its status, so applications don't have to:

```rust
fn exceptions(&self, exceptions: &mut Exceptions, _config: &Config) {
    exceptions.status::<CardDeclined>(402);
}
```

A package may render its errors too, with a [renderer](errors.md#rendering-errors). The application's own `with_exceptions` runs afterwards, and its statuses and renderers take precedence, so an application can always restyle your package's errors, or return `None` from its renderer to leave some of them to yours.

<a name="checks-at-boot"></a>
## Checks at Boot

A provider's `boot` runs once every service is built, and returning an error stops the application from starting. That makes it the place for checks that should prevent a misconfigured application from serving at all. The example package refuses to start if a quote can't be sent in a header:

```rust
fn boot(&self, app: &Container) -> laravel::Result<()> {
    if let Some(quote) = app.resolve::<Quotes>().all().iter().find(|quote| !fits_in_a_header(quote)) {
        return Err(laravel::abort_with(500, format!("The quote `{quote}` can't be sent in a header")));
    }

    Ok(())
}
```

The error message names your provider, so it's clear where the problem came from.

<a name="installing-a-package"></a>
## Installing a Package

To install a package, add it to your application's dependencies, then add its provider in `src/app.rs`:

```rust
Application::configure()
    .with_providers(|providers| {
        providers.add(laravel_omega_package::InspireServiceProvider);
    })
```

Your application runs after every provider, so it can replace anything the package configures or registers.

<a name="testing-packages"></a>
## Testing Packages

A package's tests build a small application around it, from outside the framework, just as an application would use it:

```rust
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
use laravel::prelude::*;
use laravel::testing::MakesHttpRequests;

fn app() -> Application {
    Application::configure()
        .with_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Array;
        })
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

The attribute calls your factory, boots its services and runs the test in the application's context. The factory gives web routes an encryption key and keeps sessions in memory. `laravel-omega-package`'s own tests check configuration, service overrides, views and middleware.
