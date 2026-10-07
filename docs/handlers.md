# Handlers

- [Introduction](#introduction)
- [Writing Handlers](#writing-handlers)
    - [Basic Handlers](#basic-handlers)
    - [Handlers and Routes](#handlers-and-routes)
- [Handler Arguments](#handler-arguments)
- [Coming From Controllers](#coming-from-controllers)

<a name="introduction"></a>
## Introduction

A handler is an async function that handles a request. Keep short handlers in your route files, or group related ones in a module such as `users`. The skeleton puts these modules in `src/http/handlers`.

<a name="writing-handlers"></a>
## Writing Handlers

<a name="basic-handlers"></a>
### Basic Handlers

Here is a module with handlers for listing, showing and creating users:

```rust
// src/http/handlers/users.rs
use laravel::inertia::{Inertia, Response, props};
use laravel::prelude::*;

pub async fn index(inertia: Inertia, users: Inject<Users>) -> Response {
    inertia.render("Users/Index", props! { "users" => users.all().await })
}

pub async fn show(inertia: Inertia, users: Inject<Users>, Params(id): Params<u64>) -> laravel::Result<Response> {
    let user = users.find(id).await?.or_abort(404)?;

    Ok(inertia.render("Users/Show", props! { "user" => user }))
}

pub async fn store(users: Inject<Users>, request: Request) -> laravel::Result<Redirect> {
    let user = users.create(request.parse()?).await?;

    Redirect::route(show, user.id)
}
```

Remember to declare the module in `src/http/handlers/mod.rs`:

```rust
pub mod users;
pub mod welcome;
```

<a name="handlers-and-routes"></a>
### Handlers and Routes

Point a route at a handler by its path:

```rust
use crate::http::handlers::users;

pub fn routes(route: &mut Router) {
    route.get("/users", users::index);
    route.get("/users/{user}", users::show);
    route.post("/users", users::store);
}
```

When an incoming request matches the route's URI, the handler is called with the arguments it asks for. And since [routes are identified by their handlers](routing.md#routes-are-identified-by-their-handlers), `users::show` is also how you link to that route: `laravel::url::route(users::show, user.id)`.

<a name="handler-arguments"></a>
## Handler Arguments

A handler asks for what it needs through its arguments, which are extractors. Laravel Omega's most common ones are:

| Argument | What it is |
| --- | --- |
| `Request` | The [request](requests.md), with its input and its [session](session.md). It reads the body, so it must be the last argument. |
| `Inject<T>` | A [service](container.md) from the container. |
| `Section<T>` | A [config section](configuration.md#your-own-config-sections) of your own. |
| `Inertia` | [Inertia](inertia.md), to render pages. |
| `Params<T>` | The [route parameters](routing.md#route-parameters). |
| `Json<T>` | A JSON body, deserialized into `T`. |

Any Axum extractor works, too, and so does any type of your own that implements Axum's `FromRequestParts` or `FromRequest`.

<a name="coming-from-controllers"></a>
## Coming From Controllers

If you're coming from PHP Laravel, a module of handlers is your controller, and each handler is one of its actions. Rust doesn't need a class for them: a module groups handlers just as well, and a handler asks for its dependencies directly, rather than through a constructor. That's why Laravel Omega calls them by what they are: handlers, as Axum, Laravel Omega's foundation, does too.

A module is only for grouping. If you'd like a single handler in a file of its own, as with PHP Laravel's invokable controllers, that's a module with one function, and nothing more is needed.
