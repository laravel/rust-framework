# Laravel for Rust

A full-stack Rust web framework, inspired by PHP Laravel. This crate is the framework, `laravel/framework`'s counterpart; new applications start from the [`laravel-rust-skeleton`](../rust) skeleton.

Laravel for Rust is built on [Axum](https://docs.rs/axum) and [Tokio](https://tokio.rs), which give it a solid, fully asynchronous foundation. On that foundation, Laravel adds a variety of full-stack features for building ambitious applications, from routing, sessions, and validation to queues, mail, notifications, and broadcasting.

```rust
use laravel::prelude::*;

pub fn routes(route: &mut Router) {
    route.get("/", home);
    route.post("/users", store);
}

async fn home() -> &'static str {
    "Welcome to Laravel for Rust"
}

async fn store(request: Request) -> laravel::Result<Redirect> {
    let name = request.string("name").or_abort(422)?;
    // ...

    Ok(Redirect::route(home, ()))
}
```

```rust
use laravel::Application;
use laravel::testing::MakesHttpRequests;
use serde_json::json;

#[laravel::test]
async fn users_can_be_created(app: Application) {
    app.post("/users")
        .json(json!({ "name": "Taylor" }))
        .await
        .assert_redirect_to_route(home, ());
}
```

## Documentation

The [documentation](docs/installation.md) covers the framework, from [installation](docs/installation.md) and [routing](docs/routing.md) to [package development](docs/packages.md), [sessions](docs/session.md), [Inertia](docs/inertia.md) and [testing](docs/testing.md).

## Development

The framework is a Cargo workspace. Applications depend on `laravel-rust`, the package at the repository root, and never on the crates in `crates/`. The root package re-exports each internal crate, so every item keeps its `laravel::` path.

Cargo compiles crates that don't depend on each other at the same time, which is why the code is split. The crates build in this order:

| Crate | Holds | Builds after |
| --- | --- | --- |
| `laravel-rust-core` | Configuration, the container, the context, errors, hashing, encryption, time, and the types the other crates share | |
| `laravel-rust-redis` | Named Redis connections, commands, pipelines, and pub/sub | core |
| `laravel-rust-console` | Console commands, output, and prompts | core |
| `laravel-rust-cache` | The cache and rate limiting | core, redis |
| `laravel-rust-client` | The HTTP client | core |
| `laravel-rust-database` | Connections, the query builder, the schema builder, migrations, models, and pagination | core |
| `laravel-rust-http` | Requests, responses, routing, validation, sessions, views, authentication, and file storage | core, redis, cache, client |
| `laravel-rust-queue` | Jobs, the queue drivers, the worker, batches, and chains | console, redis, cache, client, database |
| `laravel-rust-events` | Events, listeners, and broadcasting | database, http, queue |
| `laravel-rust-notifications` | Mail, notifications, SMS, and Slack | http, queue |
| `laravel-rust-workflow` | Workflows | console, database, http, queue |
| `laravel-rust-schedule` | The scheduler and processes | console, cache, events |
| `laravel-rust-feature` | Feature flags | database, http |
| `laravel-rust` | The application, service providers, the framework's commands, and the testing helpers | every crate above |

Each crate lists only the internal crates that its code names. To see what a new dependency costs, run `cargo build --timings` in an application and read when each crate starts.

The proc macros live in `macros/`, in one crate per group of macros that build together:

| Crate | Macros | Used by |
| --- | --- | --- |
| `laravel-rust-macro-support` (`macros/support`) | A library, not a proc-macro crate: the parsing helpers the macro crates share | every macro crate |
| `laravel-rust-macros` (`macros/core`) | The container, configuration, the console, feature flags, the scheduler, and tests | core and the crates above it |
| `laravel-rust-database-macros` | `query!`, `raw!`, `migrations!`, `#[seeder]`, and the derives for column types | database |
| `laravel-rust-model-macros` | `#[model]`, `#[factory]`, `Fill`, `create!`, and `update!` | the root package |
| `laravel-rust-http-macros` | Authentication, middleware, forms, and routing | http |
| `laravel-rust-validation-macros` | The `Validate` derive | the root package |
| `laravel-rust-queue-macros` | Jobs, events, mail, notifications, Slack, and workflows | queue and the crates above it |

An internal crate waits for each macro crate it depends on, and a macro crate waits for its own dependencies. The model macros need `pluralizer`, and the `Validate` derive needs `regex` and `jiff`. Cargo builds those late, so no internal crate depends on these two macro crates. The root package re-exports their macros and holds their docs, in `src/model/mod.rs` and `src/validation/mod.rs`. Keep a dependency that takes seconds to build out of the other macro crates, or give the macro that needs it a crate of its own.

Three rules keep the split invisible to applications:

- Each internal crate names its library `laravel` and declares `extern crate self as laravel;`. Type names, log targets, and the paths in compiler errors read `laravel::…` wherever the code lives, and the proc macros' `::laravel::…` paths resolve in every crate.
- A crate can't name a crate that builds after it. When lower code needs something from higher up, the higher crate registers it, where possible the way a package would. The root package adds the `database` session driver with `app.sessions().extend(..)`, and the feature flags add the `feature()` template function with `views.minijinja(..)`. Where no public extension point fits, the higher crate registers a service binding in `container::Bindings`, or a hook such as `console::Invoke`.
- Each feature of `laravel-rust` enables the same feature in every internal crate that has it, so an application enables features in one place.

The framework keeps an application's state in two places. A service that an application or a provider can resolve or replace, such as the queue manager, is a binding in the container. State that the framework builds once and nothing replaces, such as the route table, the views, and each subsystem's fakes, is a part: one value per type in `context::App::parts`. Framework providers register subsystem parts through `Registrar::part`, `foundation/mod.rs` inserts the core parts when assembling the application, and a crate reads one with `context.part::<T>()`. Each module owns the type of its part, so reading a part names no module above it. An application built without a part panics on the first read and names the type.

Each internal crate's `src/lib.rs` re-exports the modules of the crates it depends on, each from the highest crate that defines it, so `crate::queue::…` means the same in every crate. When you add a module, a feature, or a dependency between internal crates, run `cargo test --all-features --test integration workspace_layout`. It fails with the line to add to a `lib.rs` or a `Cargo.toml`. The same test lists the dependencies between the framework's packages in `GRAPH`. A new dependency makes a clean build compile one package after another, so the test fails until you add the dependency to `GRAPH` on purpose.

Inside a crate, the modules form layers, and a module names only the modules below it. `tests/module_layers.rs` lists each crate's modules in `LAYERS`, lowest first. Run `cargo test --all-features --test integration module_layers` after you add a module or a `use` across modules. It fails with the file and line of each path that names a module above. When a method of a low type needs a higher module, define the method in the higher module, in its own `impl` block. `Redirect::back` reads the session, so `session/redirect.rs` defines it. Two places aren't layered. In `laravel-rust-core`, the `Context` carries the configuration, the container, the clock, and the encrypter, and the helpers of those modules read the context, so `LAYERS` lists them as one layer. The root package assembles the application, so its modules name each other.

An item's visibility says who may use it:

- `laravel`'s API is what the modules in `src/` name. Each module lists the items it re-exports from an internal crate, as `src/context.rs` does with `pub use laravel_core::context::{Context, add, get, …};`. To make an item public, add its name to that list. The `pub(crate) use laravel_core::context::*;` line beside the list gives the root package the module's other items.
- In an internal crate, `pub` means that another crate of the framework uses the item, and `pub(crate)` means that only its own crate does. Neither makes the item part of `laravel`'s API.
- When `laravel` exports a type and only the framework's crates may call some of its methods, put those methods in a trait that `laravel` doesn't export, such as `context::Internals`, `error::ErrorInternals`, `embed::EmbeddedInternals`, `console::ConsoleInternals`, `console::CommandsInternals`, `cache::CacheManagerInternals`, `queue::QueueManagerInternals`, `session::SessionInternals`, and `schedule::ScheduleInternals`. An application can't import those traits, so it can't call the methods. Framework code imports them with `use crate::context::{Context, Internals};` or `use crate::error::ErrorInternals as _;`.
- Mark a `pub` field, or a method that can't move to such a trait, as `#[doc(hidden)]`. An application can still use a hidden member, so keep them few. `FRAMEWORK_ONLY_MEMBERS` in `tests/workspace_layout.rs` holds each crate's count, and the test fails when a count goes up. A member that a macro's output names starts with `__` and isn't counted.
- A subsystem that adds methods to another module's type writes them in its own `impl` block. `Request::user` is in `auth/request.rs` and `Request::validate` is in `validation/request.rs`, so `http/request.rs` names no subsystem. The module layers above depend on this rule.

Run the checks from the repository root:

```bash
cargo test --workspace --all-features
cargo test --no-default-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
```

The examples in the internal crates' docs use `laravel::` paths that reach the whole framework, as application code does. `.cargo/config.toml` runs rustdoc through `scripts/rustdoc`, which compiles those examples against `laravel-rust`. Run Cargo from inside this repository so that it reads that file.

A test in an internal crate can't build an application, because `Application` lives in the root package. Put a test that needs an application in the root package. A test that uses only what an application can use goes in `tests/`. A test of an internal item goes in `src/tests/`, in a file named after the module it tests, such as `src/tests/mail_pending.rs`.

Some database tests run against real PostgreSQL and MySQL/MariaDB servers and are skipped by default. To run them, point `OMEGA_TEST_POSTGRES_URL` and `OMEGA_TEST_MYSQL_URL` at **dedicated, disposable databases**. The tests create and replace `omega_*` tables, functions and procedures, and the PostgreSQL cancellation tests need an endpoint that accepts non-TLS TCP connections:

```bash
cargo test --all-features --test integration database -- --include-ignored
```
