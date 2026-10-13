# Concurrency and Tasks

- [Introduction](#introduction)
- [Concurrent Operations](#concurrent-operations)
- [Spawned Tasks](#spawned-tasks)
- [Blocking Work](#blocking-work)
- [Managed Background Work](#managed-background-work)
- [Context and Shared State](#context-and-shared-state)

<a name="introduction"></a>
## Introduction

Sometimes a request needs to do several independent things at once, such as counting users while it counts orders, or hand slow work off so the response isn't kept waiting. The `laravel::task` module covers these cases. Unlike raw Tokio, its helpers carry Laravel Omega's application context and tracing span into the work they run, so `resolve`, `config` and logging keep working.

For most requests, `join!` or `try_join!` is all you need. Reach for `spawn` when work should be scheduled independently, `spawn_blocking` for synchronous code, and `background` for fire-and-forget work the application waits for when it shuts down.

<a name="concurrent-operations"></a>
## Concurrent Operations

To run a few independent async operations at the same time, use `join!`:

```rust
use laravel::task;

let (users, orders) = task::join!(count_users(), count_orders());
```

These are Tokio's own macros, re-exported. They run the futures concurrently within the calling task, so nothing is spawned and the futures may borrow local data. `join!` waits for every branch and returns their outputs in the order you wrote them, whatever order they finish in.

When each operation returns a `Result` with the same error type, `try_join!` gives you all the values or the first error:

```rust
let (users, orders) = task::try_join!(count_users(), count_orders())?;
```

On failure, the unfinished branches are dropped. Their side effects so far are not undone. Don't add `.await` to the arguments, since the macros do the waiting for you.

> [!NOTE]
> These macros give you concurrent I/O, not CPU parallelism: a branch that blocks the thread blocks the others. For a collection, `futures_util::StreamExt::buffered(n)` limits how many run at once and keeps input order, while `buffer_unordered(n)` yields results as they complete.

<a name="spawned-tasks"></a>
## Spawned Tasks

`spawn` schedules an async task to run independently, carrying the current context and tracing span:

```rust
let handle = task::spawn(async move {
    laravel::resolve::<Billing>().await?.balance(user_id).await
});

let balance = handle.await??;
```

It returns Tokio's `JoinHandle<T>`. Awaiting the handle gives a `Result<T, JoinError>`, so when your task also returns a `Result`, `??` unwraps both. Errors and panics aren't reported automatically: return them from your handler for normal error handling, or call `laravel::report` yourself. A task's panic arrives as a `JoinError`.

The future must be `Send + 'static`, so capture owned, thread-safe data with `async move`.

> [!WARNING]
> Dropping the handle, or timing out while awaiting it, detaches the task rather than cancelling it. `try_join!` over spawned handles can leave the remaining tasks running after a failure. When one operation should own a group of tasks, use Tokio's `JoinSet`, wrapping each future in `Context::scope` and instrumenting it with the current span, since raw Tokio spawning doesn't carry them.

<a name="blocking-work"></a>
## Blocking Work

`spawn_blocking` runs a synchronous closure on Tokio's blocking thread pool, with the caller's context and tracing span:

```rust
let thumbnail = task::spawn_blocking(move || generate_thumbnail(image)).await??;
```

Use it for blocking libraries or the occasional expensive computation, not for ordinary async database queries. The closure must be `Send + 'static`. Once started, blocking work can't be aborted, even if the caller times out. For sustained CPU-heavy work, limit concurrency with a semaphore or use a dedicated executor such as Rayon.

Neither `spawn` nor `spawn_blocking` is tracked by graceful shutdown. Use `background` for that.

<a name="managed-background-work"></a>
## Managed Background Work

For best-effort work whose result you don't need, use `background`:

```rust
task::background(async move {
    laravel::resolve::<Metrics>().await?.record_order(order_id).await?;
    Ok(())
})?;
```

The future returns `laravel::Result<()>` and is scheduled immediately. A successful return only means the work was accepted, not that it finished. Because there's no response to render into, returned errors and panics go to the application's [exception reporting](errors.md#reporting-errors), following its usual ignore and status rules.

During graceful shutdown, the server waits for accepted background work up to its deadline, then cancels what remains. Console commands run by `Application::run` do the same once the command finishes, so work started in a command or a [scheduled](scheduling.md) callback can finish before the process exits. Both wait up to `SERVER_SHUTDOWN_TIMEOUT`, and a signal during a command's wait cuts the work off immediately. See [Background Work](console.md#background-work) for commands.

Scheduling fails without a Tokio runtime or once shutdown has begun. Blocking or non-yielding code can't be interrupted by cancellation.

> [!WARNING]
> Background work isn't a durable queue. There are no retries, and nothing survives the process exiting. Nested and test command invocations, and custom runtimes, don't wait for it, so await any work that must complete.

<a name="context-and-shared-state"></a>
## Context and Shared State

`spawn`, `spawn_blocking` and `background` need an application context and panic, naming the helper, without one. The work shares the caller's context rather than an isolated copy: services, context values, view data and `once` memos are all shared. Rust prevents data races, but not logical races or duplicate side effects in your own mutable state.

A few things to keep in mind:

- A database pool can serve concurrent queries, but a single connection or transaction may need sequential access.
- Concurrency doesn't create a transaction or roll back completed writes.
- Don't touch the session or response from work that outlives the response. Capture IDs and owned values instead.
