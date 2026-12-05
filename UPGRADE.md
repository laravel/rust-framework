# Upgrade guide

Each section of this guide covers one minor version of Laravel for Rust and lists the changes to make to your application when you upgrade to it.

Until 1.0, a new minor version, such as 0.2, may change the framework's public API. Cargo treats it as incompatible, so an application that requires `laravel-rust = "0.1"` stays on the newest 0.1 release until you change that requirement. Patch releases, such as 0.1.1, never require changes to your application.

To upgrade, change the `laravel-rust` version in your application's `Cargo.toml`, then work through the section for the new version. Each change says how likely it is to affect your application.

## Upgrading to 0.2

### `DiskConfig` is non-exhaustive

*Likelihood of impact: low*

Custom storage drivers add a `DiskConfig::Custom` variant, and `DiskConfig` is now `#[non_exhaustive]` so that later variants don't break your code again. A `match` on a `DiskConfig` outside the framework needs a wildcard arm:

```rust
match disk {
    DiskConfig::Local(local) => { /* ... */ }
    _ => { /* ... */ }
}
```

Code that only creates disks, such as `filesystems.add_disk("s3", S3Disk::new(..))`, is not affected.
