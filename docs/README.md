# Laravel for Rust documentation

Welcome to Laravel for Rust! It's a full-stack web framework, with async handlers, typed configuration, a database layer, queues, and frontend tooling.

If you're new here, start with [Installation](installation.md), then read [Routing](routing.md).

<a name="the-prelude"></a>
### The prelude

Most examples in these docs assume Laravel's prelude:

```rust
use laravel::prelude::*;
```

The prelude imports two kinds of item:

- Extension traits, whose methods work only while the trait is in scope: `OrAbort` for `or_abort`, [`Authorizable`](authorization.md#checking-abilities) for `can` and `authorize`, [`HasFeatures`](feature-flags.md#checking-features) for `features`, [`Str`](strings.md) for string helpers, [`Dates`](time.md) and `ToSpan` for dates and spans, and `IntoResponse` for responses.
- The types and helpers most handlers and route files use: `Application`, `Request`, `Response`, `Redirect`, `Json`, `StatusCode`, `Router`, `Params`, `Inject`, `Session`, and the [`view` function and `data!` macro](views.md).

Import everything else from its module, such as `laravel::foundation::ServiceProvider` or `laravel::view::View`. Each section's first example shows these imports, and the shorter examples after it assume them. The prelude leaves out `Result` and `Error` because they would shadow the standard library's types, so write `laravel::Result` and `laravel::Error`.

Tests use `laravel::testing::prelude` instead. It adds the test clients' traits to the prelude, as [Testing](testing.md) describes.

Examples also assume your own application's models, such as `User` and `Post`, as [Models](models.md) describes, and import `serde::{Deserialize, Serialize}`, `serde_json::json`, and `tokio` items such as `tokio::fs` where needed. The skeleton depends on all three crates.

## Getting started

- [Installation](installation.md)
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
- [Rate limiting](rate-limiting.md)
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

## Frontend

- [Inertia](inertia.md)
- [Views](views.md)
- [Templates](templates.md)
- [Head metadata](head.md)

## Digging deeper

- [Broadcasting](broadcasting.md)
- [Cache](cache.md)
- [Concurrency and tasks](tasks.md)
- [Events](events.md)
- [Feature flags](feature-flags.md)
- [File storage](filesystem.md)
- [HTTP client](http-client.md)
- [OpenAPI](openapi.md)
- [Processes](processes.md)
- [Queues](queues.md)
- [Console](console.md)
- [Task scheduling](scheduling.md)
- [Package development](packages.md)

## Database

- [Getting started](database.md)
- [Query builder](queries.md)
- [Pagination](pagination.md)
- [Schema builder](schema.md)
- [Migrations](migrations.md)
- [Seeding](seeding.md)
- [Redis](redis.md)

## Models

- [Getting started](models.md)
- [Relationships](model-relationships.md)
- [Factories](factories.md)

## Security

- [Authentication](authentication.md)
- [Authorization](authorization.md)
- [Email verification](verification.md)
- [Encryption](encryption.md)
- [Hashing](hashing.md)
- [Resetting passwords](passwords.md)
- [Social login](social-login.md)

## Communication

- [Mail](mail.md)
- [Notifications](notifications.md)
- [Slack](slack.md)
- [SMS](sms.md)

## Utilities

- [Dates and time](time.md)
- [Lottery](lottery.md)
- [Strings](strings.md)

## Testing

- [Testing](testing.md)

<a name="whats-next"></a>
## What's next

Some features aren't built yet: route parameter constraints, unique queued jobs, a `schedule:interrupt` command, and maintenance mode. For now, the [database](database.md) gives you named connections and raw SQL through SQLx, the [query builder](queries.md) writes SQL for you, [models](models.md) map rows to structs, and the [schema builder](schema.md) creates and changes tables. [Validation](validation.md) covers the common rules, including database rules, but wildcard field paths and translated messages aren't built yet.
