# Upgrade guide

Each section of this guide covers one minor version of Laravel for Rust and lists the changes to make to your application when you upgrade to it.

Until 1.0, a new minor version, such as 0.2, may change the framework's public API. Cargo treats it as incompatible, so an application that requires `laravel-rust = "0.1"` stays on the newest 0.1 release until you change that requirement. Patch releases, such as 0.1.1, never require changes to your application.

To upgrade, change the `laravel-rust` version in your application's `Cargo.toml`, then work through the section for the new version. Each change says how likely it is to affect your application.

## 0.1.4

### Request extensions are grouped

Each request used to carry its ID, auth cache, configuration, encrypter, and span as separate entries in the request extensions. They are now grouped: the request's ID and auth cache live in `RequestDetails`, and its configuration, encrypter, and span live in `RequestExtensions`.

This is unlikely to affect your application. It only matters if your middleware or handlers read the request extensions directly, such as `parts.extensions.get::<RequestId>()` or `Extension<RequestId>`: those reads now return `None`, with no error. Read the values through the framework instead: take `RequestId` as a handler argument, or call `Request::id()` for the request ID, and use `Auth` for the authenticated user.
