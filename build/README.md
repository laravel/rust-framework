# Laravel Omega Build Support

This crate connects Cargo dependencies to Laravel Omega service providers. It has no dependency on the framework runtime.

A package sets `package.metadata.laravel.package = true`, sets a unique `package.links` value, and calls `laravel_omega_build::package()` from `build.rs`. Its library declares one provider with `laravel::foundation::package!(MyServiceProvider)`. The macro generates the constant factory.

An application calls `laravel_omega_build::discover()` from `build.rs`, then uses:

```rust
Application::configure()
    .with_discovered_providers(laravel::foundation::register_packages!())
```

See [Package Discovery](../docs/packages.md#package-discovery) for complete setup, exclusions, provider order, and Cargo restrictions.

Run `cargo test` and `cargo clippy --all-targets -- -D warnings` in this directory. The Cargo integration test builds temporary packages to check dependency selection and the framework macros on stable Rust.
