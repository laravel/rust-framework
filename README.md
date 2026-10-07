# Laravel Omega

A full-stack Rust web framework, inspired by PHP Laravel. This crate is the framework, `laravel/framework`'s counterpart; new applications start from the [`laravel-omega-skeleton`](../laravel-omega-skeleton) skeleton.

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

```bash
cargo test
cargo test --no-default-features
cargo clippy --all-targets -- -D warnings
```

### Supported Rust versions

Laravel Omega supports Rust 1.91 and later. Install the toolchains once, then check them all:

```bash
for minor in $(seq 91 99); do rustup toolchain install 1.$minor --profile minimal; done
cargo install cargo-sweep --locked

scripts/msrv.sh          # cargo test on 1.91 and 1.99, cargo check on the versions between
scripts/msrv.sh --full   # cargo test on every version
```

The script reports which toolchains failed and exits non-zero. Edit `FIRST` and `LAST` at the top of
[`scripts/msrv.sh`](scripts/msrv.sh) to change the range.

Every toolchain shares `target/msrv`, built without debug info. Before each run the script stamps the directory, and
afterwards `cargo sweep` removes whatever the run did not use, so dependencies stay cached while the directory stops
growing. It refuses to start with less than 10G free (`MSRV_MIN_FREE_GB`). To reclaim the space entirely, run
`rm -rf target/msrv`; `cargo clean` also removes it, along with the rest of `target`.

Keep local testing clean. Test every toolchain through `scripts/msrv.sh` rather than setting a new `CARGO_TARGET_DIR`
under `/tmp` for each experiment: a target directory per toolchain and per experiment is how builds once grew to over
200G. Use one target directory, let the script sweep it, and delete any scratch directory you do create when you finish.
