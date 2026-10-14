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
    - [Building Assets with Vite](#building-assets-with-vite)
- [Logging](#logging)
- [Errors](#errors)
- [Checks at Boot](#checks-at-boot)
- [Installing a Package](#installing-a-package)
- [Testing Packages](#testing-packages)

<a name="introduction"></a>
## Introduction

Packages are the primary way of adding functionality to Laravel Omega. A package might be anything from a client for a payment provider to a complete admin panel. Under the covers, a package is an ordinary Rust crate that depends on `laravel` and plugs itself into an application through a [service provider](providers.md).

Throughout this page, we'll build on `laravel-omega-package`, a small package of inspiring quotes, much like PHP Laravel's `php artisan inspire`. It adds configuration, a service, routes, middleware, a view and a stylesheet, so it's a handy tour of everything a package can do.

<a name="creating-a-package"></a>
## Creating a Package

A package is a library crate that depends on `laravel`. Turn off Laravel Omega's default features and enable only the ones your package uses:

```toml
[dependencies]
laravel-omega = { path = "../omega-framework", default-features = false }
```

For now, packages depend on the framework by path. Published packages will use versions.

Cargo combines every crate's features, so a package that keeps the defaults would turn on Inertia and MiniJinja in every application that installs it. Enable `inertia` only if your package uses `laravel::inertia`, and `minijinja` only if it uses the MiniJinja engine directly. Shipping `.html` views doesn't need it, since they're rendered by whichever engine the application registered.

<a name="service-providers"></a>
## Service Providers

A service provider is the connection point between your package and Laravel Omega. Everything your package adds to an application goes through it:

```rust
use laravel::prelude::*;

pub struct InspireServiceProvider;

impl ServiceProvider for InspireServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) { /* ... */ }
    fn register(&self, app: &mut Registrar) {
        app.commands().add::<Install>();
        app.routing().web(|route| {
            route.get("/inspire", inspire);
        });
        app.views().namespace("inspire", laravel::embed!("resources/views"));
    }
    async fn boot(&self, app: &Container) -> laravel::Result<()> { /* ... */ Ok(()) }
}
```

Each method is optional, so implement only the ones you need. Most of what a package adds goes in `register`, through builders such as `app.routing()` and `app.views()`. The sections below show them one at a time, but your provider combines them in a single `register` method. The [service provider documentation](providers.md) covers each builder and the order everything runs in.

<a name="commands"></a>
## Commands

Packages may add [console commands](console.md#writing-commands) through `app.commands()`:

```rust
fn register(&self, app: &mut Registrar) {
    app.commands().add::<Install>();
}
```

Your commands receive `Inject<T>` services just like route handlers, since every console invocation boots the application, even for help and listings. An application can replace one of your commands by registering its own with the same name in `with_commands`. You don't need a direct `clap` dependency or any extra framework feature.

<a name="configuration"></a>
## Configuration

A package's configuration is a config section of its own, shaped just like Laravel Omega's sections. Its `Default` holds your defaults, and its `from_env` reads environment variables over them:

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

The application's own configuration runs afterwards, so it always has the last word. It may change a single setting with `section_mut`, keeping the rest of your defaults, much like a published config file in PHP Laravel:

```rust
config.section_mut::<InspireConfig>().header = false;
```

Or it may replace the whole section with `config.set(InspireConfig { .. })`. Your section must implement `Clone` for `section_mut` to work. Invalid environment variables your package reads are reported alongside the application's when it starts.

<a name="services"></a>
## Services

Register your package's services in `register`. A singleton's factory runs the first time the service is resolved, and sees the final configuration, including the application's changes:

```rust
fn register(&self, app: &mut Registrar) {
    app.singleton(|app| async move {
        let config = app.config().section::<InspireConfig>();

        Ok(Quotes::new(config.quotes.clone()))
    });
}
```

Or write it as a [service function](container.md#service-functions), and register your package's service functions, derived services and tagged listeners with `discover`:

```rust
#[singleton]
async fn quotes(config: Section<InspireConfig>) -> laravel::Result<Quotes> {
    Ok(Quotes::new(config.quotes.clone()))
}

fn register(&self, app: &mut Registrar) {
    app.discover(env!("CARGO_CRATE_NAME"));
}
```

Applications can then take your service as an `Inject<Quotes>` argument, or replace it with their own service function or in `with_services`. See the [service container documentation](container.md) for more.

<a name="routes"></a>
## Routes

Add routes to the `web` or `api` group through `app.routing()`:

```rust
fn register(&self, app: &mut Registrar) {
    app.routing().web(|route| {
        route.get("/inspire", inspire);
    });
}

/// `GET /inspire`: a random quote.
pub async fn inspire(quotes: Inject<Quotes>) -> String {
    quotes.random().to_owned()
}
```

Make your handlers public. [Routes are identified by their handlers](routing.md#routes-are-identified-by-their-handlers), so that's how applications link to your routes: `laravel::url::route(laravel_omega_package::inspire, ())`.

<a name="middleware"></a>
## Middleware

Add middleware through `app.middleware()`. Configuration is already final, so you can add only what's enabled instead of checking on every request:

```rust
fn register(&self, app: &mut Registrar) {
    if app.config().section::<InspireConfig>().header {
        app.middleware().web(|web| {
            web.append(AddInspiration);
        });
    }
}
```

The application's `with_middleware` runs afterwards, so it can remove yours with `web.remove::<AddInspiration>()`.

<a name="views"></a>
## Views

A Rust binary is deployed without its dependencies' source files, so a package embeds its files in the binary with `laravel::embed!`. The macro takes a directory relative to your package's `Cargo.toml` and skips files whose names start with a dot.

To ship views, embed them and register them under a namespace through `app.views()`, like PHP Laravel's `loadViewsFrom`:

```rust
fn register(&self, app: &mut Registrar) {
    app.views().namespace("inspire", laravel::embed!("resources/views"));
}
```

Your views are then named with the namespace, as in `view("inspire::quote", data! { quote })`. An application may override one by placing its own file in `resources/views/vendor/inspire`. The same builder can also share data with every view or add a [template engine](views.md#other-template-engines).

Your `.html` views are rendered by the application's engine, so your package doesn't need the `minijinja` feature. Its tests do, though, as a dev-dependency:

```toml
[dev-dependencies]
laravel-omega = { path = "../omega-framework", default-features = false, features = ["minijinja"] }
```

In debug mode, views are read from your package's directory rather than the binary, so your edits show up without a rebuild. New files are different: Cargo can't watch a directory, so touch a source file or rebuild to include them.

<a name="assets"></a>
## Assets

A package's stylesheets, scripts and images are embedded the same way, and Laravel Omega serves them at `/vendor/<namespace>/<path>`. Register them through `app.routing()`:

```rust
fn register(&self, app: &mut Registrar) {
    app.routing().assets("inspire", laravel::embed!("public"));
}
```

Link to an asset with `vendor_asset`, in Rust or in a view:

```html
<link rel="stylesheet" href="{{ vendor_asset("inspire", "inspire.css") }}">
```

The URL includes a hash of the file, as in `/vendor/inspire/inspire.css?id=34b6aba9…`, so browsers can cache it for a long time and still pick up changes. Unlike PHP Laravel, there's nothing to publish again when an application updates your package.

An application may replace one of your assets by placing its own file in `public/vendor/inspire`, which is served first.

<a name="building-assets-with-vite"></a>
### Building Assets with Vite

A package may have its own Vite setup. You build its JavaScript and CSS before publishing, include the built files in the crate, and embed them like any other assets. Applications using your package don't need Node or Vite at all.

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

A few notes on this configuration:

- Import your stylesheet from the entry point, such as `import '../css/app.css'`. Vite extracts it into its own file.
- Disabling code splitting bundles dynamic imports too, so there's no lazy loading. Stick to one entry point.
- `base` matches the URL prefix your package serves its files from, so references to fonts and images resolve.
- `publicDir: false` turns off Vite's public directory. Import assets from your source files instead.
- With Vite 7, use `rollupOptions` instead of `rolldownOptions`, and `inlineDynamicImports: true` instead of `codeSplitting: false`.

Images, fonts and workers may still be separate files, so embed the whole build directory.

Register the built directory in your provider:

```rust
fn register(&self, app: &mut Registrar) {
    app.routing().assets("dashboard", laravel::embed!("dist"));
}
```

Your views can then link to the known filenames, with no manifest needed:

```html
<link rel="stylesheet" href="{{ vendor_asset("dashboard", "style.css") }}">
<script type="module" src="{{ vendor_asset("dashboard", "app.js") }}"></script>
```

Leave out the stylesheet tag if your build doesn't produce CSS. Since `vendor_asset` adds a content hash to each URL, these fixed filenames still bust the cache when your package updates.

#### Including the Build in the Published Crate

Cargo must also include the built files in your published crate, so `embed!` can read them when an application compiles your package. Add an explicit `include` list to your `[package]` section, covering every file your crate needs:

```toml
[package]
# Keep your existing name, version and other metadata.
include = ["src/**", "resources/views/**", "dist/**", "Cargo.toml", "README.md", "LICENSE"]
```

An explicit list includes `dist` even if Git ignores it. Remember any build script or other compile-time files, too. Then run your Vite build and check the package contents before publishing:

```bash
npx vite build
cargo package --list
```

The output should list `dist/app.js`, `dist/style.css` if you have one, and every other built file. Cargo doesn't run Vite for you, so rebuild your assets before each release.

<a name="logging"></a>
## Logging

A package may send the application's logs somewhere of its own, such as an error tracker, by adding a `tracing` layer through `app.logging()`, only when it's enabled:

```rust
fn register(&self, app: &mut Registrar) {
    if app.config().section::<TelemetryConfig>().enabled {
        app.logging().layer(telemetry_layer());
    }
}
```

The layer receives events alongside the application's log channels, and the application's `with_logging` runs afterwards. See [Sending Logs Elsewhere](logging.md#sending-logs-elsewhere) for more.

<a name="errors"></a>
## Errors

A package configures how its errors are reported and rendered through `app.exceptions()`, the same `Exceptions` builder an application's `with_exceptions` receives. For example, you may give an expected error its status code, so applications don't have to:

```rust
fn register(&self, app: &mut Registrar) {
    app.exceptions().status::<CardDeclined>(402);
}
```

Your package may also render its errors with a [renderer](errors.md#rendering-errors). The application's `with_exceptions` runs afterwards and takes precedence, so it can always restyle your errors, or return `None` from its renderer to leave some of them to yours.

<a name="checks-at-boot"></a>
## Checks at Boot

A provider's `boot` method runs when the application boots, and returning an error stops the application from starting. That makes it the right place to catch misconfiguration early. For example, when its header is on, the quotes package refuses to start if a quote can't be sent in a header:

```rust
async fn boot(&self, app: &Container) -> laravel::Result<()> {
    if !app.config().section::<InspireConfig>().header {
        return Ok(());
    }

    if let Some(quote) = app.resolve::<Quotes>().await?.all().iter().find(|quote| !fits_in_a_header(quote)) {
        return Err(laravel::abort_with(500, format!("The quote `{quote}` can't be sent in a header")));
    }

    Ok(())
}
```

The error message names your provider, so developers can tell where the problem came from.

<a name="installing-a-package"></a>
## Installing a Package

To install a package, add it to your application's dependencies, then register its provider in `src/app.rs`:

```rust
Application::configure()
    .with_providers(|providers| {
        providers.add(laravel_omega_package::InspireServiceProvider);
    })
```

Your application's own callbacks run after every provider, so it can replace anything a package configures or registers.

<a name="testing-packages"></a>
## Testing Packages

A package's tests build a small application around it, just as a real application would use it:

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
            config.session.driver = Driver::Memory;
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

The `#[laravel::test]` attribute calls your factory, boots the application and runs the test in its context. Web routes need an encryption key, and the `memory` session driver keeps sessions in memory. For more examples, `laravel-omega-package`'s own tests cover configuration, middleware, views, assets and boot checks. See [Testing](testing.md) for everything the test client can do.
