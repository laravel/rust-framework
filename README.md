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

```bash
cargo test --all-features
cargo test --no-default-features
cargo clippy --all-targets --all-features -- -D warnings
```

Some database tests run against real PostgreSQL and MySQL/MariaDB servers and are skipped by default. To run them, point `OMEGA_TEST_POSTGRES_URL` and `OMEGA_TEST_MYSQL_URL` at **dedicated, disposable databases**. The tests create and replace `omega_*` tables, functions and procedures, and the PostgreSQL cancellation tests need an endpoint that accepts non-TLS TCP connections:

```bash
cargo test --all-features --test integration database -- --include-ignored
```
