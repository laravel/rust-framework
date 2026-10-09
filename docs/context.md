# The Context

- [Introduction](#introduction)
- [What the Context Holds](#what-the-context-holds)
- [Memoizing With Once](#memoizing-with-once)
    - [Keyed Values](#keyed-values)
- [Adding Values](#adding-values)
- [Working Outside a Request](#working-outside-a-request)
- [Spawned Tasks](#spawned-tasks)
- [Outside the Application](#outside-the-application)

<a name="introduction"></a>
## Introduction

Some of Laravel Omega's most convenient helpers, such as `laravel::url::route`, `laravel::resolve` and `laravel::once`, work without being passed anything. During a request, they read a task-local **context**: the application's routes, services and configuration, plus values for the current work. You can also create a context for work outside HTTP.

```rust
pub fn team_url(team: &Team) -> laravel::Result<String> {
    laravel::url::route(teams::show, team.id)
}
```

Each request runs in a context of its own. Work outside of HTTP, such as a test, can run in one too, with `app.scope(..)`.

<a name="what-the-context-holds"></a>
## What the Context Holds

The context has three layers, and each helper needs only some of them:

| Helper | Needs | Works in |
| --- | --- | --- |
| `laravel::config`, `laravel::resolve`, `laravel::crypt::*` | The application | Any context |
| `laravel::url::route`, `laravel::url::to` | The application | Any context. URLs start with the request's host, or else `APP_URL`. |
| `laravel::once`, `laravel::once_for` | A context | Any context, memoizing until it ends |
| `laravel::view`'s `render`, `laravel::view::vite`, `laravel::view::exists` | The application | Any context |
| `laravel::view::share` | A context | Any context, for the views it renders |
| `laravel::context::add`, `get` and friends | A context | Any context, until it ends |
| `laravel::report` | The application | Any context; outside the application, it only logs |
| `laravel::cookie`'s functions, `Redirect::back` | A request | Requests only (without one, `back` goes to the home page) |
| `laravel::session::csrf_token`, `laravel::session::csrf_field` | A request with a session | The `web` group's routes |

<a name="memoizing-with-once"></a>
## Memoizing With Once

The `once` function computes a value once per context, so later calls from the same place in your code get a copy of the first result. It's useful for values you need in several places while handling a request, such as the current team:

```rust
pub async fn current_team() -> Option<Team> {
    laravel::once(|| async { laravel::resolve::<Teams>().current().await }).await
}
```

Call `current_team()` from a middleware, a handler and three Inertia props, and the team is looked up just once. Calls that run at the same time, such as Inertia props resolving concurrently, share that one lookup instead of racing each other. The next request starts fresh.

The value is cloned for every caller, so return an `Arc` if it's large.

<a name="keyed-values"></a>
### Keyed Values

When the value depends on an argument, use `once_for`, passing the argument as the key:

```rust
pub async fn find_user(id: u64) -> Option<User> {
    laravel::once_for(id, |id| async move { laravel::resolve::<Users>().find(id).await }).await
}
```

> [!NOTE]
> The closures given to `once` and `once_for` can't capture variables. If `find_user` captured `id` instead of receiving it as the key, `find_user(2)` would get user 1's result, so a closure that captures anything fails to compile. Pass what the value depends on as the key.

<a name="adding-values"></a>
## Adding Values

Like PHP Laravel's `Context` facade, the context holds values of your own, such as the user or tenant a request is for, and every log message written in the context carries them:

```rust
laravel::context::add("tenant", "acme");

let tenant: Option<String> = laravel::context::get("tenant");
```

See [Adding Context](logging.md#adding-context) in the logging docs for what's logged, and for hidden values that aren't.

<a name="working-outside-a-request"></a>
## Working Outside a Request

`app.scope(..)` runs a future inside the application without a request, booting it first if needed. [Application tests](testing.md#unit-and-application-tests) create this scope for you:

```rust
#[laravel::test]
async fn the_current_team_is_found(_app: laravel::Application) {
    let team = current_team().await;

    assert!(team.is_some());
}
```

Inside a scope, `resolve`, the `url` helpers, the `crypt` helpers and `once` all work. There's no request, so URLs start with your `APP_URL`. Each scope memoizes separately, just like each request. Queued jobs and console commands will run in scopes too, once Laravel Omega has them.

<a name="spawned-tasks"></a>
## Spawned Tasks

Use [`laravel::task::spawn`](tasks.md#spawned-tasks) to take the current context and tracing span into a new task automatically:

```rust
let handle = laravel::task::spawn(async {
    laravel::url::route(home, ())
});
let url = handle.await??;
```

The context belongs to the task doing the work, so a task you spawn with raw `tokio::spawn` doesn't have one. For explicit propagation, run the task's future in it with `Context::scope` (and instrument its tracing span separately):

```rust
use laravel::context::Context;

let context = Context::current().expect("handling a request");

tokio::spawn(context.scope(async {
    let url = laravel::url::route(home, ());
    // ...
}));
```

The spawned task shares the context, including its memoized values, so `once` still computes each value just once, and the values you've [added](#adding-values), so its log messages carry them too.

See [Concurrency and Tasks](tasks.md) for concurrent operations, blocking work and managed background tasks.

<a name="outside-the-application"></a>
## Outside the Application

Calling one of these helpers outside the application entirely, such as in a task you spawned without its context, is a mistake in the code rather than something that can go wrong at runtime, so the helper panics and names itself:

```text
`laravel::url::to()` can only be used inside the application: while it handles a request, or in `Application::scope`
```

Failures that *can* happen at runtime are errors instead: `laravel::url::route` returns an `Err` when a route parameter is missing, for example.
