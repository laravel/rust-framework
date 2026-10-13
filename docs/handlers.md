# Handlers

- [Introduction](#introduction)
- [Writing Handlers](#writing-handlers)
    - [Basic Handlers](#basic-handlers)
    - [Handlers and Routes](#handlers-and-routes)
- [Handler Arguments](#handler-arguments)
- [Coming From Controllers](#coming-from-controllers)

<a name="introduction"></a>
## Introduction

Instead of defining all of your request handling logic as closures in your route files, you may wish to organize it into handlers. A handler is simply an async function that handles a request, and related handlers group naturally into a module, such as `users`. The application skeleton keeps these modules in `src/http/handlers`.

<a name="writing-handlers"></a>
## Writing Handlers

<a name="basic-handlers"></a>
### Basic Handlers

Let's take a look at a module with handlers for listing, showing and creating users:

```rust
// src/http/handlers/users.rs
use laravel::inertia::{self, Response, props};
use laravel::prelude::*;

pub async fn index(users: Inject<Users>) -> laravel::Result<Response> {
    inertia::render("Users/Index", props! { "users" => users.all().await })
}

pub async fn show(users: Inject<Users>, Params(id): Params<u64>) -> laravel::Result<Response> {
    let user = users.find(id).await?.or_abort(404)?;

    inertia::render("Users/Show", props! { "user" => user })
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

Once you've written a handler, point a route at it by its path:

```rust
use crate::http::handlers::users;

pub fn routes(route: &mut Router) {
    route.get("/users", users::index);
    route.get("/users/{user}", users::show);
    route.post("/users", users::store);
}
```

When an incoming request matches the route's URI, the handler is called with the arguments it asks for. Since [routes are identified by their handlers](routing.md#routes-are-identified-by-their-handlers), `users::show` is also how you link to that route: `laravel::url::route(users::show, user.id)`.

<a name="handler-arguments"></a>
## Handler Arguments

A handler asks for what it needs through its arguments, which are extractors. These are the ones you'll use most:

| Argument | What it is |
| --- | --- |
| `Request` | The [request](requests.md), with its input and its [session](session.md). It reads the body, so it must be the last argument. |
| `Valid<T>` | Input [validated](validation.md) into `T`. It reads the body too, so it must be the last argument. |
| `Inject<T>` | A [service](container.md) from the container. |
| `Section<T>` | A [config section](configuration.md#your-own-config-sections) of your own. |
| `Inertia` | The request's [Inertia](inertia.md), for page options beyond `inertia::render`. |
| `Params<T>` | The [route parameters](routing.md#route-parameters). |
| `Json<T>` | A JSON body, deserialized into `T`. |

Any Axum extractor works too, as does any type of your own that implements Axum's `FromRequestParts` or `FromRequest`.

<a name="coming-from-controllers"></a>
## Coming From Controllers

If you're coming from PHP Laravel, a module of handlers is your controller, and each handler is one of its actions. Rust doesn't need a class for this. A module groups handlers just as well, and each handler asks for its dependencies directly instead of through a constructor. Laravel Omega calls them handlers, as Axum does.

Need the equivalent of an invokable controller? Just put a single handler in a module of its own.
