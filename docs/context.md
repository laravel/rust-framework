# The context

- [Introduction](#introduction)
- [What the context holds](#what-the-context-holds)
- [Memoizing with once](#memoizing-with-once)
    - [Keyed values](#keyed-values)
    - [Once closures](#once-closures)
- [Adding values](#adding-values)
- [Working outside a request](#working-outside-a-request)
- [Spawned tasks](#spawned-tasks)
- [Outside the application](#outside-the-application)

<a name="introduction"></a>
## Introduction

Some of Laravel Omega's most convenient helpers, such as `laravel::url::route`, `laravel::resolve`, and `laravel::once`, never ask you for the application or the request. They read the current context, which holds the application's routes, services, and configuration, plus values for the work at hand. So a helper like this one needs no extra arguments:

```rust
pub fn team_url(team: &Team) -> laravel::Result<String> {
    laravel::url::route(teams::show, team.id)
}
```

Each request and console command runs in a context of its own. Other work, such as a test, can run in one too, with `app.scope(..)`.

<a name="what-the-context-holds"></a>
## What the context holds

Different helpers need different things from the context. Most need only the application, and a few need an actual request:

| Helper | Needs | Works in |
| --- | --- | --- |
| `laravel::config`, `laravel::resolve`, `laravel::crypt::*` | The application | Any context |
| `laravel::url::route`, `laravel::url::to` | The application | Any context. URLs start with the request's host, or else `APP_URL`. |
| `laravel::now` | The application | Any context, at the time a test traveled to, if any |
| `laravel::once`, `laravel::once_for` | A context | Any context, memoizing until it ends |
| `laravel::view`'s `render`, `laravel::view::vite`, `laravel::view::exists` | The application | Any context |
| `laravel::view::share` | A context | Any context, for the views it renders |
| `laravel::context::add`, `get`, and related functions | A context | Any context, until it ends |
| `laravel::report` | The application | Any context. Outside the application, it only logs. |
| `laravel::cookie`'s functions | A request | Requests only |
| `Redirect::back` | A context | Any context. Without a request, it goes to the home page. |
| `laravel::session::csrf_token`, `laravel::session::csrf_field` | A request with a session | The `web` group's routes |

<a name="memoizing-with-once"></a>
## Memoizing with once

Mark an async function with `#[laravel::once]` to compute its result once per context. Later calls get a copy of the first result. It's handy for values you need in several places while handling a request, such as the current team:

```rust
#[laravel::once]
pub async fn current_team() -> laravel::Result<Option<Team>> {
    Ok(laravel::resolve::<Teams>().await?.current().await)
}
```

Call `current_team()` from a middleware, a handler, and three Inertia props, and the function body runs only once, even when those calls run at the same time. The next request starts fresh. Every caller gets a clone of the value, so return an `Arc` if the value is large. `once` remembers an error like any other result.

<a name="keyed-values"></a>
### Keyed values

When the value depends on arguments, the arguments are its key. Each distinct argument gets its own value, computed once:

```rust
#[laravel::once]
pub async fn find_user(id: u64) -> laravel::Result<Option<User>> {
    Ok(laravel::resolve::<Users>().await?.find(id).await)
}
```

Arguments must be owned values that can be hashed, such as a `u64` or a `String` rather than a `&str`. The function can't be generic or take `self`.

<a name="once-closures"></a>
### Once closures

To memoize a value computed in the middle of a function, use the `once` and `once_for` functions. Both take a closure, and `once_for` also takes the key:

```rust
pub async fn find_user(id: u64) -> laravel::Result<Option<User>> {
    laravel::once_for(id, |id| async move { Ok(laravel::resolve::<Users>().await?.find(id).await) }).await
}
```

> [!NOTE]
> The closures you pass to `once` and `once_for` can't capture variables. A closure that captures one doesn't compile. Otherwise, a `find_user` that captured `id` would hand user 1's result to `find_user(2)`. Pass whatever the value depends on as the key instead.

<a name="adding-values"></a>
## Adding values

The context can also hold values of your own, such as the tenant a request is for. Every log message written in the context carries them:

```rust
laravel::context::add("tenant", "acme");

let tenant: Option<String> = laravel::context::get("tenant");
```

See [Adding context](logging.md#adding-context) in the logging docs for more, including hidden values that stay out of your logs.

<a name="working-outside-a-request"></a>
## Working outside a request

`app.scope(..)` runs a future inside the application without a request, and boots the application first if needed. [Application tests](testing.md#unit-and-application-tests) create this scope for you:

```rust
#[laravel::test]
async fn the_current_team_is_found(_app: laravel::Application) -> laravel::Result<()> {
    let team = current_team().await?;

    assert!(team.is_some());
    Ok(())
}
```

Inside a scope, `resolve`, the `url` and `crypt` helpers, and `once` all work. There's no request, so URLs start with your `APP_URL`. Each scope memoizes separately, like each request.

<a name="spawned-tasks"></a>
## Spawned tasks

The context belongs to the task doing the work, so a task you spawn with `tokio::spawn` doesn't have one. Use [`laravel::task::spawn`](tasks.md#spawned-tasks) instead. It carries the current context and tracing span into the new task:

```rust
let handle = laravel::task::spawn(async {
    laravel::url::route(home, ())
});
let url = handle.await??;
```

If you need `tokio::spawn` directly, run the task's future in the context with `Context::scope`, and instrument its tracing span yourself:

```rust
use laravel::context::Context;

let context = Context::current().expect("handling a request");

tokio::spawn(context.scope(async {
    let url = laravel::url::route(home, ());
    // ...
}));
```

Either way, the spawned task shares the context. `once` still computes each value only once, and the task's log messages carry the values you've [added](#adding-values).

See [Concurrency and tasks](tasks.md) for concurrent operations, blocking work, and managed background tasks.

<a name="outside-the-application"></a>
## Outside the application

Calling one of these helpers outside the application entirely, such as in a task you spawned without its context, is a bug in your code, not something that can go wrong at runtime. So the helper panics and names itself:

```text
`laravel::url::to()` can only be used inside the application: while it handles a request or runs a command, in `Application::scope`, or in a task spawned with `laravel::task::spawn`
```

That includes `laravel::now`, `once`, and cache stores. Without a context, `laravel::now` would read the system clock, which a test can't move. `once` would compute again, and cache stores would leave stale values in a [memo](cache.md#memoizing-reads). Instead, they panic and tell you the context is missing. A test without an `Application` argument has no context either, so give the test one when the code it calls uses these helpers.

Failures that *can* happen at runtime are errors instead. For example, `laravel::url::route` returns an `Err` when a route parameter is missing.
