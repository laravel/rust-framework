# Package development

- [Introduction](#introduction)
- [Creating a package](#creating-a-package)
- [Service providers](#service-providers)
- [Commands](#commands)
- [Configuration](#configuration)
- [Services](#services)
- [Routes](#routes)
- [Middleware](#middleware)
- [Views](#views)
- [Assets](#assets)
    - [Building assets with Vite](#building-assets-with-vite)
- [Logging](#logging)
- [Errors](#errors)
- [Checks at boot](#checks-at-boot)
- [Installing a package](#installing-a-package)
- [Testing packages](#testing-packages)

<a name="introduction"></a>
## Introduction

Packages are the main way to add functionality to Laravel Omega. A package might be a client for a payment provider or a complete admin panel. Either way, it's an ordinary Rust crate that depends on `laravel` and plugs into an application through a [service provider](providers.md).

Throughout this page, we'll build on `laravel-omega-package`, a small package of inspiring quotes. It adds configuration, a service, routes, middleware, a view, and a stylesheet, so it touches everything a package can do.

<a name="creating-a-package"></a>
## Creating a package

A package is a library crate that depends on `laravel`. Turn off Laravel Omega's default features and enable only the ones your package uses:

```toml
[dependencies]
laravel-omega = { path = "../omega-framework", default-features = false }
```

For now, packages depend on the framework by path. Published packages will use versions.

Cargo combines every crate's features, so a package that keeps the defaults would turn on Inertia and MiniJinja in every application that installs it. Enable `inertia` only if your package uses `laravel::inertia`, and `minijinja` only if it uses the MiniJinja engine directly. Shipping `.html` views doesn't need `minijinja`, because the engine the application registered renders them.

<a name="service-providers"></a>
## Service providers

A service provider connects your package to Laravel Omega. Everything your package adds to an application goes through it:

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

Each method is optional, so implement only the ones you need. Most of what a package adds goes in `register`, through builders such as `app.routing()` and `app.views()`. The sections below show the builders one at a time, but your provider combines them in a single `register` method. [Service providers](providers.md) covers each builder and the order everything runs in.

<a name="commands"></a>
## Commands

Packages may add [console commands](console.md#writing-commands) through `app.commands()`:

```rust
fn register(&self, app: &mut Registrar) {
    app.commands().add::<Install>();
}
```

Your commands receive `Inject<T>` services the same way route handlers do, because every console invocation boots the application, even for help and listings. An application can replace one of your commands by registering its own command with the same name in `with_commands`. You don't need a direct `clap` dependency or any extra framework feature.

<a name="configuration"></a>
## Configuration

A package's configuration is a [config section](configuration.md#your-own-config-sections) of its own. You derive it the same way an application does, with your defaults and the environment variables that override them:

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

The provider sets your crate's sections in its `config` method:

```rust
fn config(&self, config: &mut Config, env: &Env) {
    config.discover(env!("CARGO_CRATE_NAME"), env);
}
```

To set one section yourself, call `config.set(InspireConfig::from_env(env))`.

The application's own configuration runs afterwards, so it always has the last word. It may change a single setting with `section_mut` and keep the rest of your defaults:

```rust
config.section_mut::<InspireConfig>().header = false;
```

It may also replace the whole section with `config.set(InspireConfig { .. })`. Your section must implement `Clone` for `section_mut` to work. When the application starts, it reports invalid environment variables that your package reads alongside its own.

<a name="services"></a>
## Services

Register your package's services in `register`. A singleton's factory runs the first time something resolves the service, and it sees the final configuration, including the application's changes:

```rust
fn register(&self, app: &mut Registrar) {
    app.singleton(|app| async move {
        let config = app.config().section::<InspireConfig>();

        Ok(Quotes::new(config.quotes.clone()))
    });
}
```

You can also write it as a [service function](container.md#service-functions). Register your package's service functions, derived services, and tagged listeners with `discover`:

```rust
#[singleton]
async fn quotes(config: Section<InspireConfig>) -> laravel::Result<Quotes> {
    Ok(Quotes::new(config.quotes.clone()))
}

fn register(&self, app: &mut Registrar) {
    app.discover(env!("CARGO_CRATE_NAME"));
}
```

Applications can then take your service as an `Inject<Quotes>` argument, or replace it with their own service function or in `with_services`. See [Service container](container.md) for more.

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

Make your handlers public. [Routes are identified by their handlers](routing.md#routes-are-identified-by-their-handlers), so applications link to your routes through them, as in `laravel::url::route(laravel_omega_package::inspire, ())`.

<a name="middleware"></a>
## Middleware

Add middleware through `app.middleware()`. Configuration is already final, so you can add only the middleware that's enabled instead of checking on every request:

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

A Rust binary ships without its dependencies' source files, so a package embeds its files in the binary with `laravel::embed!`. The macro takes a directory relative to your package's `Cargo.toml` and skips files whose names start with a dot.

To ship views, embed them and register them under a namespace through `app.views()`:

```rust
fn register(&self, app: &mut Registrar) {
    app.views().namespace("inspire", laravel::embed!("resources/views"));
}
```

Your views then take the namespace in their names, as in `view("inspire::quote", data! { quote })`. An application may override one by placing its own file in `resources/views/vendor/inspire`. The same builder can also share data with every view or add a [template engine](views.md#other-template-engines).

The application's engine renders your `.html` views, so your package doesn't need the `minijinja` feature. Its tests do, though, as a dev-dependency:

```toml
[dev-dependencies]
laravel-omega = { path = "../omega-framework", default-features = false, features = ["minijinja"] }
```

In debug mode, Laravel Omega reads views from your package's directory instead of the binary, so your edits show up without a rebuild. New files are different. Cargo can't watch a directory, so touch a source file or rebuild to include them.

<a name="assets"></a>
## Assets

A package embeds its stylesheets, scripts, and images the same way, and Laravel Omega serves them at `/vendor/<namespace>/<path>`. Register them through `app.routing()`:

```rust
fn register(&self, app: &mut Registrar) {
    app.routing().assets("inspire", laravel::embed!("public"));
}
```

Link to an asset with `vendor_asset`, in Rust or in a view:

```html
<link rel="stylesheet" href="{{ vendor_asset("inspire", "inspire.css") }}">
```

The URL includes a hash of the file, as in `/vendor/inspire/inspire.css?id=34b6aba9…`, so browsers can cache it for a long time and still pick up changes. The assets live in the binary, so an application that updates your package gets the new files without copying anything.

An application may replace one of your assets by placing its own file in `public/vendor/inspire`. Laravel Omega serves that file first.

<a name="building-assets-with-vite"></a>
### Building assets with Vite

A package may have its own Vite setup. You build its JavaScript and CSS before publishing, include the built files in the crate, and embed them like any other assets. Applications that use your package don't need Node or Vite.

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
- Disabling code splitting also bundles dynamic imports, so there's no lazy loading. Use one entry point.
- `base` matches the URL prefix your package serves its files from, so references to fonts and images resolve.
- `publicDir: false` turns off Vite's public directory. Import assets from your source files instead.
- With Vite 7, use `rollupOptions` instead of `rolldownOptions`, and `inlineDynamicImports: true` instead of `codeSplitting: false`.

Images, fonts, and workers may still be separate files, so embed the whole build directory.

Register the built directory in your provider:

```rust
fn register(&self, app: &mut Registrar) {
    app.routing().assets("dashboard", laravel::embed!("dist"));
}
```

Your views can then link to the known filenames without a manifest:

```html
<link rel="stylesheet" href="{{ vendor_asset("dashboard", "style.css") }}">
<script type="module" src="{{ vendor_asset("dashboard", "app.js") }}"></script>
```

Leave out the stylesheet tag if your build doesn't produce CSS. Because `vendor_asset` adds a content hash to each URL, browsers still fetch the new files when your package updates, even though the filenames stay fixed.

#### Including the build in the published crate

Cargo must also include the built files in your published crate, so `embed!` can read them when an application compiles your package. Add an explicit `include` list to your `[package]` section that covers every file your crate needs:

```toml
[package]
# Keep your existing name, version and other metadata.
include = ["src/**", "resources/views/**", "dist/**", "Cargo.toml", "README.md", "LICENSE"]
```

An explicit list includes `dist` even if Git ignores it. List any build script or other compile-time files too. Then run your Vite build and check the package contents before publishing:

```bash
npx vite build
cargo package --list
```

The output should list `dist/app.js`, `dist/style.css` if you have one, and every other built file. Cargo doesn't run Vite for you, so rebuild your assets before each release.

<a name="logging"></a>
## Logging

A package may send the application's logs to a destination of its own, such as an error tracker, by adding a `tracing` layer through `app.logging()`. Add the layer only when it's enabled:

```rust
fn register(&self, app: &mut Registrar) {
    if app.config().section::<TelemetryConfig>().enabled {
        app.logging().layer(telemetry_layer());
    }
}
```

The layer receives events alongside the application's log channels, and the application's `with_logging` runs afterwards. See [Sending logs elsewhere](logging.md#sending-logs-elsewhere) for more.

<a name="errors"></a>
## Errors

Give your package's expected errors their status with [`#[derive(Status)]`](errors.md#errors-with-their-own-status), so applications don't have to. The status works as soon as an application uses the type, with no registration:

```rust
#[derive(Debug, thiserror::Error, laravel::exceptions::Status)]
#[error("The card was declined")]
#[status(402)]
pub struct CardDeclined;
```

A package configures the rest of its error handling through `app.exceptions()`, the same `Exceptions` builder that an application's `with_exceptions` receives. There, `status::<E>(..)` gives a status to an error type from another crate.

Your package may also render its errors with a [renderer](errors.md#rendering-errors). The application's `with_exceptions` runs afterwards and takes precedence. It can always restyle your errors, or return `None` from its renderer to leave some of them to yours.

<a name="checks-at-boot"></a>
## Checks at boot

A provider's `boot` method runs when the application boots, and returning an error stops the application from starting. Use it to catch misconfiguration early. For example, when its header is on, the quotes package refuses to start if a quote can't be sent in a header:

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
## Installing a package

To install a package, add it to your application's dependencies, then register its provider in `src/app.rs`:

```rust
Application::configure()
    .with_providers(|providers| {
        providers.add(laravel_omega_package::InspireServiceProvider);
    })
```

Your application's own callbacks run after every provider, so the application can replace anything a package configures or registers.

<a name="testing-packages"></a>
## Testing packages

A package's tests build a small application around the package, the same way a real application uses it:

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

The `#[laravel::test]` attribute calls your factory, boots the application, and runs the test in its context. Web routes need an encryption key, and the `memory` session driver keeps sessions in memory. For more examples, see `laravel-omega-package`'s own tests, which cover configuration, middleware, views, assets, and boot checks. See [Testing](testing.md) for everything the test client can do.
