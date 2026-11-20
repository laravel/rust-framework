# Directory Structure

- [Introduction](#introduction)
- [The root directory](#the-root-directory)
    - [The `resources` directory](#the-resources-directory)
    - [The `storage` directory](#the-storage-directory)
    - [The `tests` directory](#the-tests-directory)
- [The `src` directory](#the-src-directory)
    - [Configuring your application](#configuring-your-application)
    - [Routes, handlers, and middleware](#routes-handlers-and-middleware)
    - [Models](#models)
    - [Configuration files](#config-files)
    - [Console commands and the schedule](#console-commands-and-the-schedule)
    - [Events and listeners](#events-and-listeners)
    - [Adding your own modules](#adding-your-own-modules)
- [Splitting a large application into crates](#splitting-into-crates)
    - [Creating the workspace](#creating-the-workspace)
    - [Moving your models](#moving-your-models)
    - [Adding a feature crate](#adding-a-feature-crate)
    - [Testing a split application](#testing-a-split-application)

<a name="introduction"></a>
## Introduction

A new Laravel application already has a place for your routes, handlers, models, and page components, so you, your teammates, and the agents that write code with you know where to find each part.

As you work, a few paths appear that Git ignores: Cargo's build output in `target/`, `node_modules/`, the assets Vite builds into `public/build/`, the SSR bundle in `bootstrap/ssr/`, and your `.env` file.

<a name="the-root-directory"></a>
## The root directory

| Path | What it holds |
| --- | --- |
| `Cargo.toml` | Your project's name, its dependencies, and the framework's [Cargo features](database.md#drivers), such as the database driver. |
| `build.rs` | Rebuilds your application when you add a migration, because your migrations compile into the binary. |
| `.env` | Your [environment configuration](configuration.md#environment-configuration), such as your database URL and encryption key. |
| `package.json` | Your frontend dependencies and the npm scripts, such as `npm run dev`. |
| `vite.config.ts` | Vite's configuration: its plugins, your frontend's entry point, and the formatting and lint rules that `npm run check` applies. |
| `database/migrations/` | Your [migrations](migrations.md), one Rust file per change. |
| `database/seeders/` | Your [seeders](seeding.md), which fill a database with rows. |
| `src/` | Your application's [Rust code](#the-src-directory). |
| `resources/` | Your [frontend's source](#the-resources-directory), such as page components and styles. |
| `public/` | Files your application serves as they are, such as `favicon.ico` and the assets in `public/build/`. |
| `storage/` | [Files your application writes](#the-storage-directory) as it runs, such as uploads and logs. |
| `bootstrap/ssr/` | The [server-side rendering](inertia.md#server-side-rendering) bundle that `npm run build:ssr` builds. |
| `tests/` | Your [tests](#the-tests-directory). |

You may rename your project in the `[package]` section of `Cargo.toml`. Keep the `[lib]` name `app`, though, because Laravel and your tests find your code by that name, as in `use app::models::User`.

<a name="the-resources-directory"></a>
### The `resources` directory

The `resources` directory holds your frontend's source, which Vite builds into `public/build/`:

| Path | What it holds |
| --- | --- |
| `resources/js/app.tsx` | Your frontend's entry point, which starts Inertia. |
| `resources/js/pages/` | Your [Inertia](inertia.md) page components. A handler renders one by name, so `inertia::render("Welcome", ...)` renders `Welcome.tsx`. `Error.tsx` renders your application's [error pages](inertia.md#error-pages). |
| `resources/views/app.html` | The [root view](inertia.md#the-root-view), the HTML document that every page renders in. Your other [views](views.md) live in `resources/views` too. |
| `resources/css/app.css` | Your styles, which import Tailwind. |
| `resources/images/` | Images your pages import. Vite bundles them with your other assets. |

<a name="the-storage-directory"></a>
### The `storage` directory

The `storage` directory holds the files your application writes, and Git ignores what's inside. `storage/app/` is for files your application keeps, such as uploads or a SQLite database. The `public` [disk](filesystem.md) stores its files in `storage/app/public`, and Laravel [serves them](filesystem.md#the-public-disk) at `/storage`, so a user can download an avatar stored at `avatars/1.png` from `/storage/avatars/1.png`. The `local` disk keeps private files in `storage/app/private`.

In production, you'll usually store uploads in S3-compatible object storage instead, so every server sees the same files and they survive a redeploy. Laravel supports [S3-compatible disks](filesystem.md#s3-compatible-disks) with its `s3` feature, including [Laravel Cloud's object storage](https://laravel.com/cloud/docs/resources/object-storage).

`storage/logs/` holds log files when you use the `daily` [log channel](logging.md#channels). By default, logs go to standard error, so the directory stays empty until you change that setting.

<a name="the-tests-directory"></a>
### The `tests` directory

The `tests` directory holds your [tests](testing.md). Cargo compiles each file in it as a separate crate that depends on your application, so a test sees only the modules `src/lib.rs` declares `pub`. Your application starts with two: `welcome.rs` tests the welcome page, and `api.rs` tests the `/api/users` route. Run them with `cargo test`. They need a PostgreSQL database, as [Refreshing the database](testing.md#refreshing-the-database) explains.

<a name="the-src-directory"></a>
## The `src` directory

Most of your code lives in `src`, with a module for each kind of code, such as `routes` for your route files and `models` for your models.

<a name="configuring-your-application"></a>
### Configuring your application

`src/app.rs` configures your application. Its `configure` function registers your migrations, your packages' [service providers](packages.md#service-providers), your [authentication](authentication.md) guard, your route files, and your [middleware](middleware.md). You'll come back to it whenever you register something new.

`src/main.rs` runs that configuration. With no arguments, it serves your application, and with a command name, such as `cargo run -- migrate`, it runs that [console command](console.md).

`src/testing.rs` starts from the same `configure` function, so your tests run the application you ship. It adds `for_testing`, which isolates your tests from `.env`, and `refresh_database`, which gives each test its own database. `#[laravel::test]` calls its `create` function, so add test-only settings there, as [Configuring your tests](testing.md#configuring-your-tests) describes.

`src/lib.rs` declares your application's modules, as [Adding your own modules](#adding-your-own-modules) describes.

<a name="routes-handlers-and-middleware"></a>
### Routes, handlers, and middleware

The `src/routes` directory holds your route files. Most routes belong in `web.rs`, whose routes run with sessions, encrypted cookies, [CSRF protection](csrf.md), and Inertia. Routes in `api.rs` are stateless, and Laravel prefixes their URIs with `/api`, so the `/users` route in `api.rs` responds at `/api/users`. `channels.rs` decides who may subscribe to your private and presence [broadcast channels](broadcasting.md). [Routing](routing.md#the-default-route-files) covers the route files in detail.

Routes point at [handlers](handlers.md), the async functions in `src/http/handlers` that turn a request into a response. Give each resource its own module, such as `handlers::posts` for the routes that list, show, and store posts. `src/http/middleware` holds your [middleware](middleware.md), including `HandleInertiaRequests`, which [shares data](inertia.md#shared-data) with every page, and an example `#[middleware]` function you may replace.

<a name="models"></a>
### Models

The `src/models` directory holds your [models](models.md). A model is a struct that reads and writes one of your database tables. Your application starts with a `User` model for its `users` table, which [authentication](authentication.md) uses to log users in.

<a name="config-files"></a>
### Configuration files

The `src/config` directory holds your [configuration files](configuration.md#config-files). Most settings come from your `.env` file, so a new application only has three: `database.rs` for your database connections, `cors.rs` for [cross-origin requests](routing.md#cors), and `services.rs` for [your own sections](configuration.md#your-own-config-sections), such as your Sentry DSN. When you need to change something environment variables can't express, such as adding a cache store, you add a file here.

<a name="console-commands-and-the-schedule"></a>
### Console commands and the schedule

The `src/console` directory holds your [console commands](console.md#writing-commands). `src/console/mod.rs` declares each command's file and holds your [schedule](scheduling.md).

Your application starts with an example `inspire` command in `inspire.rs`, which prints an inspiring quote when you run `cargo run -- inspire`, and a schedule that runs it every hour. It's there to show you a command's shape, so you may delete it once you've written your own. Remove its `mod` line and its schedule entry from `src/console/mod.rs` too.

<a name="events-and-listeners"></a>
### Events and listeners

The `src/events` directory holds your [events](events.md), the structs that describe something your application did, such as `UserRegistered`. The `src/listeners` directory holds the `#[listener]` functions that respond to them. For example, a `send_welcome_email` listener might email each new user. Your application starts with one of each, `ExampleEvent` and `handle_example`, to show their shape.

<a name="adding-your-own-modules"></a>
### Adding your own modules

As your application grows, you'll write code your application has no module for yet. Give each kind its own module. These are the usual ones:

| Module | What it holds |
| --- | --- |
| `src/jobs/` | Your [queued jobs](queues.md#creating-jobs). |
| `src/mail/` | Your [mailables](mail.md#writing-mailables). |
| `src/notifications.rs` | Your [notifications](notifications.md#writing-notifications). |
| `src/policies/` | Your [authorization policies](authorization.md#writing-policies). |
| `src/services/` | Your [services](container.md), registered with [`#[singleton]` or `#[bind]`](container.md#service-functions). |
| `src/features.rs` | Your [feature flags](feature-flags.md#defining-features). |

Declare each new module in `src/lib.rs`, and declare its files in the module's `mod.rs`. This `jobs` module holds a `SendWelcomeEmail` job in `src/jobs/send_welcome_email.rs`:

```rust
// src/lib.rs
pub mod jobs;
```

```rust
// src/jobs/mod.rs
mod send_welcome_email;

pub use send_welcome_email::SendWelcomeEmail;
```

Declare a module `pub` when your tests need its items, such as a job your test checks was dispatched. Your application keeps `console` private, because tests run commands by name.

Laravel finds your commands, schedule, listeners, jobs, services, feature flags, and config sections by their attributes, so you don't register them in `src/app.rs`. Rust compiles only the modules you declare, though. If you forget a `mod` line, Rust skips the file without a warning, and nothing in it runs.

<a name="splitting-into-crates"></a>
## Splitting a large application into crates

Rust compiles a crate as one unit. While your application is a single crate, a change to one handler recompiles all of it, so the wait after each save grows with your application. For example, an application with 150 models and 750 routes took about 14 seconds to rebuild after a change to one handler. Split into ten crates, the same application rebuilt in about 3 seconds, because Cargo recompiled only the crate that changed.

A new application doesn't need this. Consider splitting your application once a rebuild after a small change takes more than a few seconds.

A split application keeps everything it has today, and adds a `crates` directory:

| Path | What it holds |
| --- | --- |
| `crates/models/` | Your models and their factories, which the other crates share. |
| `crates/billing/` | One feature of your application: its handlers, forms, jobs, listeners, commands, and services. You'll have one crate like this for each feature. |
| `src/` | The `app` crate, which puts the crates together. It keeps `src/app.rs`, your route files, your middleware, and your configuration. |
| `database/`, `resources/`, `tests/` | Your migrations, seeders, frontend, and tests, which stay where they are. |

Each crate may use the crates below it, and never the other way around: `app` uses your feature crates, and your feature crates use `models`. When two feature crates need the same code, move that code into `models` or into another crate that both of them use.

<a name="creating-the-workspace"></a>
### Creating the workspace

A Cargo workspace is a group of crates that build together and share one `Cargo.lock` and one `target` directory. To make your application a workspace, add these two sections to the end of its `Cargo.toml`:

```toml
[workspace]
members = ["crates/*"]

[workspace.dependencies]
laravel-rust = { version = "1", features = ["database-postgres"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
models = { path = "crates/models" }
billing = { path = "crates/billing" }
```

The `[workspace.dependencies]` section holds each dependency's version and features in one place, so every crate builds against the same Laravel. Copy the `laravel-rust` line from your `[dependencies]` section, then point each crate at the shared entry, starting with your application's own `[dependencies]`:

```toml
[dependencies]
laravel-rust.workspace = true
serde.workspace = true
serde_json.workspace = true
models.workspace = true
billing.workspace = true
```

<a name="moving-your-models"></a>
### Moving your models

Your feature crates all need your models, so your models move first. Create the crate with `cargo new --lib crates/models`, and give it the dependencies your models use:

```toml
# crates/models/Cargo.toml
[dependencies]
laravel-rust.workspace = true
serde.workspace = true
```

Then move the files in `src/models/` to `crates/models/src/`, and rename `mod.rs` to `lib.rs`. In `src/lib.rs`, replace the `pub mod models;` line with a line that exports the crate under the same name:

```rust
// src/lib.rs
pub use models;
```

The rest of your application and your tests keep compiling without changes, because `crate::models::User` and `app::models::User` still name your `User` model.

Every other crate depends on `models`, so a change to a model still recompiles most of your application. If only one feature uses a model, you may keep that model in the feature's crate instead.

<a name="adding-a-feature-crate"></a>
### Adding a feature crate

Give each feature of your application a crate of its own, such as `billing` for your subscriptions and invoices. Create the crate with `cargo new --lib crates/billing`, then add its dependencies:

```toml
# crates/billing/Cargo.toml
[dependencies]
laravel-rust.workspace = true
models.workspace = true
serde.workspace = true
```

Move the feature's code into the crate, and give each kind of code a module, as `src` does. The code itself doesn't change, except that it names a model as `models::Invoice` where it used to say `crate::models::Invoice`. The crate also needs a public function that defines the feature's routes:

```rust
// crates/billing/src/lib.rs
pub mod handlers;
mod listeners;

use laravel::prelude::*;

pub fn routes(route: &mut Router) {
    route.get("/invoices", handlers::invoices::index);
    route.get("/invoices/{invoice}", handlers::invoices::show);
}
```

Two changes to the `app` crate add the feature to your application. First, call the crate's `routes` function from `src/routes/web.rs`, or from `src/routes/api.rs` if the feature is part of your API:

```rust
// src/routes/web.rs
use laravel::prelude::*;

use crate::http::handlers::welcome;

pub fn routes(route: &mut Router) {
    route.get("/", welcome::show);

    billing::routes(route);

    route.fallback(async || laravel::abort(404));
}
```

Then name the crate in `src/app.rs` with `with_crates` and the `crates!` macro:

```rust
// src/app.rs
use laravel::Application;
use laravel::foundation::{ApplicationBuilder, crates};

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_crates(crates![billing])
        // ...
}
```

Laravel then finds the commands, schedule, listeners, jobs, services, seeders, and config sections in `billing` by their attributes, as it does in the `app` crate. Name every feature crate here. Without `with_crates`, Laravel doesn't look in the crate, so a `#[listener]` or a `#[command]` in it never runs.

The `models` crate isn't in the list, because your other crates use its models directly.

Your handlers render pages and views as before. `inertia::render("Invoices/Index", ...)` still renders `resources/js/pages/Invoices/Index.tsx`, and `view("invoices.show", ...)` still renders `resources/views/invoices/show.html`, because Laravel resolves both names from your application's root directory when the handler runs.

`npm run dev` watches the `crates` directory, so the server restarts when you save a file in any crate.

<a name="testing-a-split-application"></a>
### Testing a split application

Keep your tests in the root `tests` directory. A test there creates the whole application, so it can send a request to a route that any crate defines:

```rust
// tests/billing.rs
use app::models::Invoice;
use laravel::testing::prelude::*;

#[laravel::test]
async fn invoices_are_listed(app: Application) -> laravel::Result<()> {
    let invoice = Invoice::factory().create().await?;

    app.get("/invoices").await.assert_ok().assert_see(invoice.number);

    Ok(())
}
```

A test may also use a feature crate's public items, such as a job that the test checks was dispatched. Import the job from the crate, as in `use billing::jobs::SendInvoice;`.

`cargo test` runs the tests in the root `tests` directory. If a crate has unit tests of its own, `cargo test --workspace` runs those too.
