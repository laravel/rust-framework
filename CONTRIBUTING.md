# Contributing

This guide covers setting up and testing the Laravel for Rust framework itself. If you are looking to build an application with Laravel, see the [application repository](https://github.com/laravel/rust) instead.

## Getting started

You will need Git and a Rust toolchain that meets the minimum version specified in [Cargo.toml](Cargo.toml).

Install Rust through [rustup](https://rustup.rs/) if you haven't already, and make sure the formatting and linting components are installed:

```sh
rustup update stable
rustup component add rustfmt clippy --toolchain stable
```

Fork the repository on GitHub, then clone your fork:

```sh
git clone https://github.com/YOUR_USERNAME/rust-framework.git
cd rust-framework
git remote add upstream https://github.com/laravel/rust-framework.git
```

Check that the workspace builds:

```sh
cargo check --workspace
```

## Repository structure

The framework is organized as a Cargo workspace.

| Directory | Description |
| --- | --- |
| `src/` | Main framework crate |
| `crates/` | Framework components, including HTTP, database, cache, and queues |
| `macros/` | Procedural macros and supporting code |
| `tests/` | Integration tests |
| `docs/` | Framework documentation |

## Running tests

When working on a specific component, it is usually quicker to run its tests rather than the entire workspace.

For example, to run the HTTP crate's unit tests:

```sh
cargo test -p laravel-rust-http --lib
```

To run a specific test, pass its name as a filter:

```sh
cargo test -p laravel-rust-http --lib validation::messages::tests
```

Integration tests are grouped into named suites. For example, to run the validation suite:

```sh
cargo test --locked --test validation
```

To run workspace unit tests and doctests with all features enabled:

```sh
cargo test --workspace --all-features --lib --bins
cargo test --workspace --all-features --doc
```

Some integration tests require external services such as PostgreSQL, MySQL, MariaDB, or Redis. Refer to the [CI workflow](.github/workflows/ci.yml) for the service configuration, environment variables, and commands used by each test suite.

## Formatting and linting

Format your changes before submitting a pull request:

```sh
cargo fmt --all
```

The CI workflow also runs the following checks:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo check --no-default-features --all-targets
```

## Submitting a pull request

Create a branch from the latest upstream `0.x` branch:

```sh
git fetch upstream
git switch -c your-branch-name upstream/0.x
```

Keep changes focused and include tests where appropriate. When opening a pull request, describe what changed, why the change is needed, and which tests you ran.

Please follow the Laravel [Code of Conduct](https://laravel.com/docs/contributions#code-of-conduct). Security vulnerabilities should be reported according to the repository's [security policy](https://github.com/laravel/rust-framework/security/policy).
