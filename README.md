# Laravel Omega

A full-stack Rust web framework, inspired by PHP Laravel. This crate is the framework, `laravel/framework`'s counterpart; new applications start from the [`laravel-omega-skeleton`](../omega) skeleton.

Laravel Omega is built on [Axum](https://docs.rs/axum). Handlers are Axum handlers, so any Axum extractor or Tower layer works, but applications program against Laravel Omega's own API: its router, requests, middleware, errors and test client.

```rust
use laravel::prelude::*;

pub fn routes(route: &mut Router) {
    route.get("/", home);
    route.post("/users", store);
}

async fn home() -> &'static str {
    "Welcome to Laravel Omega"
}

async fn store(request: Request) -> laravel::Result<Redirect> {
    let name = request.string("name").or_abort(422)?;
    // ...

    Redirect::route(home, ())
}
```

```rust
use laravel::Application;
use laravel::testing::MakesHttpRequests;
use serde_json::json;

#[laravel::test]
async fn users_can_be_created(app: Application) {
    app.post("/users")
        .json(&json!({ "name": "Taylor" }))
        .await
        .assert_redirect_to_route(home, ());
}
```

## Documentation

The [documentation](docs/README.md) covers the framework, from [installation](docs/installation.md) and [routing](docs/routing.md) to [service providers](docs/providers.md), [sessions](docs/session.md), [Inertia](docs/inertia.md) and [testing](docs/testing.md).

## Development

Use the [Laravel Omega workspace](https://github.com/laravel/omega-workspace) to clone the framework, application skeleton and companion libraries side by side. Its setup scripts prepare the skeleton so you can exercise framework changes through an application.

```bash
cargo test
cargo test --no-default-features
cargo clippy --all-targets -- -D warnings
```
