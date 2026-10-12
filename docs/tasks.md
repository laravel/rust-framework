# Concurrency and Tasks

Use `laravel::task` to run independent operations concurrently or move work into a task that keeps Laravel Omega's context and tracing span.

## Concurrent Operations

For a few independent async operations, prefer `join!` or `try_join!`. These are direct re-exports of Tokio's macros: they poll futures concurrently within the calling task, without spawning tasks or requiring owned, `'static` captures.

```rust
use laravel::task;

let (users, orders) = task::join!(count_users(), count_orders());
```

`join!` waits for every branch and returns its outputs in input order, even when branches finish in a different order. Output types can differ. If each operation returns a `Result`, the tuple contains separate results. For fail-fast operations with the same error type, use:

```rust
let (users, orders) = task::try_join!(count_users(), count_orders())?;
```

`try_join!` returns `Result<(Users, Orders), Error>`: all successful values or the first observed error. It drops unfinished branch futures on failure; it does not undo side effects. Neither macro catches panics. Calling an async function creates a future, so do not add `.await` to the arguments; the macros do the waiting. Inside each function, await its I/O normally.

These macros provide concurrent I/O, not CPU parallelism. Blocking one branch blocks the others. For collections, `futures_util::StreamExt::buffered(n)` bounds concurrency and preserves input order; `buffer_unordered(n)` yields completion order. Use a positive limit appropriate for the downstream service.

## Spawned Tasks

`spawn` schedules an async task independently, carrying the current context and tracing span:

```rust
let handle = task::spawn(async move {
    laravel::resolve::<Billing>().balance(user_id).await
});

let balance = handle.await??;
```

The return value is Tokio's `JoinHandle<T>`. Awaiting it returns `Result<T, JoinError>`; if your operation returns a `Result` too, `??` propagates both layers. Errors and unwind panics are not automatically reported by this helper. Propagate them out of a handler for normal HTTP error handling, or explicitly call `laravel::report`. A task panic propagated through the handle is a `JoinError`, not the original panic converted by the request boundary.

The future and its output must be `Send + 'static`: capture owned, thread-safe data with `async move`. Dropping the handle detaches the task, not cancels it. A timeout on the handle also does not stop the task. `try_join!` over spawned handles can detach remaining tasks on failure; use Tokio's `JoinSet` when one operation should own a group of spawned tasks. With `JoinSet`, explicitly scope each future using `Context::scope` and instrument its tracing span; raw Tokio spawning does not inherit them.

## Blocking Work

`spawn_blocking` runs a synchronous closure on Tokio's separate blocking pool with the caller's context and tracing span:

```rust
let thumbnail = task::spawn_blocking(move || generate_thumbnail(image)).await??;
```

Use this for blocking libraries or occasional expensive computation, not ordinary async database queries. The closure and output must be `Send + 'static`. Started blocking work cannot be aborted, even if its caller times out. Bound CPU-heavy concurrency with a semaphore or use a specialized executor such as Rayon for sustained CPU workloads. Neither `spawn` nor `spawn_blocking` participates in the server's background-work shutdown tracking.

## Managed Background Work

For best-effort work whose results are not needed, use `background`:

```rust
task::background(async move {
    laravel::resolve::<Metrics>().record_order(order_id).await?;
    Ok(())
})?;
```

It accepts a `Send + 'static` future returning `laravel::Result<()>` and schedules it immediately. A successful return means the work was admitted, not completed. Returned errors and unwind panics use the application's exception reporting, including its normal ignored-error and HTTP-status rules. There is no response to render an error into.

The server waits for admitted background work during graceful shutdown, up to its deadline, then cancels remaining async work. Console commands run by `Application::run` do the same once the command finishes, so work started in a command or a scheduled callback completes before the process exits; see [Background Work](console.md#background-work). Both wait up to `SERVER_SHUTDOWN_TIMEOUT`, and a signal during a command's wait cuts the work off immediately. Admission fails without a Tokio runtime or after shutdown begins. Blocking or non-yielding code cannot be interrupted by async cancellation.

This is not after-response deferral or a durable queue. There are no retries or guarantees after process exit. Nested and test command invocations, and custom runtimes, do not wait for background work; await work that must complete.

## Context and Shared State

The three task functions require an application context, naming the helper in a panic when it is missing. They share the caller's context, not an isolated copy: services, context values, view data and `once` memos remain shared. Config is shared and read-only; deliberately mutable state inside a service is visible to other users of that service. Rust prevents unsynchronized memory access, not logical races or duplicate side effects.

Services can perform async I/O normally. A database pool can support independent concurrent queries, but a single connection or transaction may need sequential access. Concurrency does not create a transaction or roll back completed writes. Do not mutate session or response state from work that outlives the response; capture IDs and owned inputs instead.

For ordinary request-level concurrency, prefer `join!` or `try_join!`. Use `spawn` only when independent scheduling is useful, `spawn_blocking` for synchronous work, and `background` for work owned by the application's shutdown lifecycle.
