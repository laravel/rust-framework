# Laravel Rust

A full-stack Rust web framework inspired by Laravel PHP. This repository holds the `laravel-rust` framework crate; new applications start from the [application skeleton](../rust).

Laravel Rust is built on [Axum](https://docs.rs/axum) and [Tokio](https://tokio.rs), giving it a fast, fully asynchronous foundation. On top of that foundation, Laravel Rust provides routing, sessions, validation, models, queues, mail, notifications, broadcasting, and testing out of the box.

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

The [documentation](docs/installation.md) covers the framework from [installation](docs/installation.md) and [routing](docs/routing.md) to [models](docs/models.md), [Inertia](docs/inertia.md), [queues](docs/queues.md), and [testing](docs/testing.md).

## Development

The framework is organized as a Cargo workspace so independent subsystems compile in parallel. Applications depend only on the root `laravel-rust` crate, which re-exports the internal crates in `crates/` and procedural macros in `macros/` under the `laravel::` namespace. Crate boundaries, feature forwarding, and internal module layering are enforced by `tests/workspace_layout.rs` and `tests/module_layers.rs`.

Run the test suite and linter from the repository root:

```bash
cargo test --workspace --all-features
cargo test --no-default-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
```

Integration tests that require an `Application` live in the root crate (`tests/` for public API tests and `src/tests/` for internal unit tests).

Database integration tests against PostgreSQL and MySQL/MariaDB are ignored by default. To run them, point `OMEGA_TEST_POSTGRES_URL` and `OMEGA_TEST_MYSQL_URL` at dedicated, disposable databases (PostgreSQL cancellation tests require a non-TLS TCP endpoint):

```bash
cargo test --all-features --test integration database -- --include-ignored
```
