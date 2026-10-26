# Laravel Omega documentation

Welcome to Laravel Omega! It's a full-stack web framework for Rust, with expressive APIs, clear conventions, frontend tooling, typed configuration, and async handlers.

If you're new here, start with [Installation](installation.md), then read [Routing](routing.md). Already know Laravel Classic? [Coming from Laravel Classic](coming-from-laravel.md) maps what you know to Laravel Omega.

<a name="the-prelude"></a>
### The prelude

Most examples in these docs assume Laravel Omega's prelude, which imports the types you'll use most in one line:

```rust
use laravel::prelude::*;
```

The prelude brings in `Application`, `Request`, `Redirect`, `Router`, `Json`, `StatusCode`, `Middleware`, `Session`, the service provider and container types, the `OrAbort` and [`Str`](strings.md) traits, and the `MakesHttpRequests`, `MakesConsoleRequests`, and `RunsJobs` traits for [tests](testing.md), among others. It leaves out `Result` and `Error` because they would shadow the standard library's types, so write those as `laravel::Result` and `laravel::Error`.

Examples also assume your own application's types, such as `User` and `Users`, and import `serde::{Deserialize, Serialize}` and `serde_json::json` where needed.

## Getting started

- [Installation](installation.md)
- [Coming from Laravel Classic](coming-from-laravel.md)
- [Configuration](configuration.md)
- [Directory structure](structure.md)

## Architecture concepts

- [Request lifecycle](lifecycle.md)
- [Service container](container.md)
- [Service providers](providers.md)
- [The context](context.md)

## The basics

- [Routing](routing.md)
- [Middleware](middleware.md)
- [CSRF protection](csrf.md)
- [Handlers](handlers.md)
- [Requests](requests.md)
- [Validation](validation.md)
- [Responses](responses.md)
- [URL generation](urls.md)
- [Session](session.md)
- [Cookies](cookies.md)
- [Error handling](errors.md)
- [Logging](logging.md)
- [Tracing](tracing.md)
- [Database](database.md)
- [Redis](redis.md)

## Frontend

- [Inertia](inertia.md)
- [Views](views.md)
- [Templates](templates.md)

## Digging deeper

- [Broadcasting](broadcasting.md)
- [Cache](cache.md)
- [Concurrency and tasks](tasks.md)
- [Events](events.md)
- [File storage](filesystem.md)
- [HTTP client](http-client.md)
- [Processes](processes.md)
- [Queues](queues.md)
- [Rate limiting](rate-limiting.md)
- [Console](console.md)
- [Task scheduling](scheduling.md)
- [Dates and time](time.md)
- [Strings](strings.md)
- [Package development](packages.md)

## Security

- [Authentication](authentication.md)
- [Encryption](encryption.md)
- [Hashing](hashing.md)

## Testing

- [Testing](testing.md)

<a name="whats-next"></a>
## What's next

Laravel Omega is young, and some features aren't built yet: route model binding, route parameter constraints, a database query builder and ORM, unique queued jobs, a `schedule:interrupt` command, and maintenance mode. For now, the [database](database.md) gives you named connections and raw SQL through SQLx. [Validation](validation.md) covers the common rules, but the full rule catalog, database rules, and translations aren't built yet.
