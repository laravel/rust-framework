# Laravel Omega Documentation

Welcome to Laravel Omega! It brings Laravel's expressive APIs, conventions and frontend tooling to Rust, with typed configuration and async handlers.

If you're new here, start with [Installation](installation.md), then read [Routing](routing.md). Already know PHP Laravel? [Coming From PHP Laravel](coming-from-laravel.md) translates what you know, and each page points out where Laravel Omega does things differently.

<a name="the-prelude"></a>
### The Prelude

Most examples in these docs assume Laravel Omega's prelude, which imports the types you'll use most in one line:

```rust
use laravel::prelude::*;
```

The prelude brings in `Application`, `Request`, `Redirect`, `Router`, `Json`, `StatusCode`, `Middleware`, `Session`, the service provider and container types, the `OrAbort` and [`Str`](strings.md) traits, and the `MakesHttpRequests` and `MakesConsoleRequests` traits for [tests](testing.md), among others. It leaves out `Result` and `Error`, which would shadow the standard library's, so write those as `laravel::Result` and `laravel::Error`.

Examples also assume your own application's types, such as `User` and `Users`, and import `serde::{Deserialize, Serialize}` and `serde_json::json` where needed.

## Getting Started

- [Installation](installation.md)
- [Coming From PHP Laravel](coming-from-laravel.md)
- [Configuration](configuration.md)
- [Directory Structure](structure.md)

## Architecture Concepts

- [Request Lifecycle](lifecycle.md)
- [Service Container](container.md)
- [Service Providers](providers.md)
- [The Context](context.md)

## The Basics

- [Routing](routing.md)
- [Middleware](middleware.md)
- [CSRF Protection](csrf.md)
- [Handlers](handlers.md)
- [Requests](requests.md)
- [Validation](validation.md)
- [Responses](responses.md)
- [URL Generation](urls.md)
- [Session](session.md)
- [Cookies](cookies.md)
- [Error Handling](errors.md)
- [Logging](logging.md)
- [Database](database.md)

## Frontend

- [Inertia](inertia.md)
- [Views](views.md)
- [Templates](templates.md)

## Digging Deeper

- [Cache](cache.md)
- [Concurrency and Tasks](tasks.md)
- [Events](events.md)
- [HTTP Client](http-client.md)
- [Processes](processes.md)
- [Console](console.md)
- [Task Scheduling](scheduling.md)
- [Dates and Time](time.md)
- [Strings](strings.md)
- [Package Development](packages.md)

## Security

- [Encryption](encryption.md)

## Testing

- [Testing](testing.md)

<a name="whats-next"></a>
## What's Next

Laravel Omega is young, and some of what you'd expect from PHP Laravel isn't here yet: resource routes, route model binding, route parameter constraints, rate limiting, a database query builder and ORM, queues, a `schedule:interrupt` command and maintenance mode. For now, the [database](database.md) gives you named connections and raw SQL through SQLx. [Validation](validation.md) covers the common rules, but the full rule catalog, database rules and translations are still to come.
