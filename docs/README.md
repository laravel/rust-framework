# Laravel Omega Documentation

Welcome to Laravel Omega. It brings Laravel's expressive APIs, conventions and frontend integration to Rust, with typed configuration, async handlers and a service container built around shared ownership.

If you're new here, start with [Installation](installation.md) and then read [Routing](routing.md). Coming from PHP Laravel? Start with [Coming From PHP Laravel](coming-from-laravel.md), which translates what you know into Laravel Omega. You'll find most concepts where you expect them, and each page points out where Laravel Omega does things differently, and why.

<a name="the-prelude"></a>
### The Prelude

Most of the examples in these docs assume Laravel Omega's prelude, which imports what most applications and packages use in one line:

```rust
use laravel::prelude::*;
```

Examples focus on the API being explained and assume your application's types, such as `User` and `Users`. Where needed, import `serde::{Deserialize, Serialize}` and `serde_json::json` from your application's dependencies.

The prelude brings in `Application`, `Request`, `Redirect`, `Router`, `Json`, `StatusCode`, `Middleware`, `Session`, the service provider and container types, and the `OrAbort` and [`Str`](strings.md) traits, among others. It leaves out `Result` and `Error`, which would shadow the standard library's, so write those as `laravel::Result` and `laravel::Error`.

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

Laravel Omega is young, and some of what you'd expect from PHP Laravel isn't here yet: resource routes, route model binding, route parameter constraints, rate limiting, a database query builder and ORM, a database session driver, queues, shared scheduler controls and maintenance mode. [Database support](database.md) currently provides named, lazy connections and raw SQL through SQLx.

Typed [validation](validation.md) supports nested objects, lists, collection constraints, conditional rules, custom rules, custom messages and friendly field labels. The larger rule catalog, database rules and translations are still to come.
