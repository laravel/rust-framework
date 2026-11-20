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
| `laravel-rust-macros` (`macros/`) | The proc macros | |
| `laravel-rust-core` | Configuration, the container, the context, errors, hashing, encryption, time, and the types the other crates share | macros |
| `laravel-rust-console` | Console commands, output, and prompts | core |
| `laravel-rust-database` | Connections, the query builder, models, and pagination | core |
| `laravel-rust-http` | Requests, responses, routing, validation, sessions, views, authentication, the cache, and file storage | core |
| `laravel-rust-queue` | The queue, events, and broadcasting | console, database, http |
| `laravel-rust-notifications` | Mail, notifications, SMS, and Slack | queue |
| `laravel-rust-workflow` | Workflows | queue |
| `laravel-rust-schedule` | The scheduler and processes | queue |
| `laravel-rust-feature` | Feature flags | queue |
| `laravel-rust` | The application, service providers, the framework's commands, and the testing helpers | every crate above |

Three rules keep the split invisible to applications:

- Each internal crate names its library `laravel` and declares `extern crate self as laravel;`. Type names, log targets, and the paths in compiler errors read `laravel::…` wherever the code lives, and the proc macros' `::laravel::…` paths resolve in every crate.
- A crate can't name a crate that builds after it. When lower code needs something from higher up, the higher crate registers it: a service binding in `container::Bindings`, or a hook such as `console::Invoke`.
- Each feature of `laravel-rust` enables the same feature in every internal crate that has it, so an application enables features in one place.

Run the checks from the repository root:

```bash
cargo test --workspace --all-features
cargo test --no-default-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
```

The examples in the internal crates' docs use `laravel::` paths that reach the whole framework, as application code does. `.cargo/config.toml` runs rustdoc through `scripts/rustdoc`, which compiles those examples against `laravel-rust`. Run Cargo from inside this repository so that it reads that file.

A test in an internal crate can't build an application, because `Application` lives in the root package. Put a test that needs an application in the root package: in `tests/`, or in `src/moved_tests/` beside the unit tests that moved there with the split.

Some database tests run against real PostgreSQL and MySQL/MariaDB servers and are skipped by default. To run them, point `OMEGA_TEST_POSTGRES_URL` and `OMEGA_TEST_MYSQL_URL` at **dedicated, disposable databases**. The tests create and replace `omega_*` tables, functions and procedures, and the PostgreSQL cancellation tests need an endpoint that accepts non-TLS TCP connections:

```bash
cargo test --all-features --test integration database -- --include-ignored
```
