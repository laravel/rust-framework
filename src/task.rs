//! Concurrent operations and tasks that keep the application's context and tracing span.
//!
//! Use [`join!`] or [`try_join!`] for concurrent work within the calling task,
//! [`spawn`] for an independently scheduled task, [`background`] for
//! best-effort work managed by the application's shutdown lifecycle, and
//! [`Ticks`] for work that repeats while the server runs.

pub(crate) mod ticks;

use std::panic::AssertUnwindSafe;

use futures_util::FutureExt;
use tokio::runtime::Handle;
use tokio::task::JoinHandle;
use tracing::Instrument;

use crate::Result;
use crate::context::Context;
use crate::foundation::Background;

pub use self::ticks::{Tick, Ticks};
pub use tokio::{join, try_join};

/// Spawn an async task with the caller's context and tracing span.
///
/// The task shares the context, including values and `once` memos, rather than
/// copying it. Errors and unwind panics come back through Tokio's handle, and
/// nothing reports them automatically. Dropping the handle detaches the task
/// but does not cancel it. The server's graceful shutdown does not track this
/// task. Use [`background`] for managed fire-and-forget work.
///
/// # Panics
///
/// Panics outside the application or without a Tokio runtime.
///
/// ```no_run
/// async fn example() -> laravel::Result<String> {
///     let handle = laravel::task::spawn(async { laravel::url::to("/users") });
///     Ok(handle.await?)
/// }
/// ```
#[track_caller]
pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let context = Context::expect("laravel::task::spawn()");

    tokio::spawn(context.scope(future).instrument(tracing::Span::current()))
}

/// Run a synchronous closure on Tokio's blocking pool, keeping context and tracing.
///
/// The closure shares the caller's context. Errors and unwind panics arrive
/// through the handle. Started blocking work cannot be aborted, even if the
/// caller times out or drops its handle. Limit concurrency for CPU-heavy
/// workloads, and use an async task for ordinary async I/O. Server shutdown
/// does not track this work.
///
/// # Panics
///
/// Panics outside the application or without a Tokio runtime.
///
/// ```no_run
/// async fn example() -> laravel::Result<String> {
///     let name = laravel::task::spawn_blocking(|| laravel::config().app.name.clone()).await?;
///     Ok(name)
/// }
/// ```
#[track_caller]
pub fn spawn_blocking<F, T>(function: F) -> JoinHandle<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let context = Context::expect("laravel::task::spawn_blocking()");
    let span = tracing::Span::current();

    tokio::task::spawn_blocking(move || span.in_scope(|| context.sync_scope(function)))
}

/// Schedule best-effort async work, reporting errors and unwind panics.
///
/// The work starts immediately with the caller's shared context and tracing
/// span. A successful return means admission, not completion. The server
/// waits for admitted work during graceful shutdown, and
/// [`Application::run`](crate::Application::run) waits once its console
/// command finishes. Both cancel the work at the deadline. Background work
/// is neither after-response deferral nor a durable queue. It has no retries
/// and no guarantees after the process exits. Nested command invocations,
/// test command invocations, and custom runtimes do not wait for it.
///
/// # Errors
///
/// Fails without a Tokio runtime or when the application has begun to shut down.
///
/// # Panics
///
/// Panics outside the application.
///
/// ```no_run
/// async fn example() -> laravel::Result<()> {
///     laravel::task::background(async {
///         let url = laravel::url::to("/users");
///         tracing::info!(%url, "background work");
///         Ok(())
///     })?;
///     Ok(())
/// }
/// ```
#[track_caller]
pub fn background(future: impl Future<Output = Result<()>> + Send + 'static) -> Result<()> {
    let context = Context::expect("laravel::task::background()");
    let runtime = Handle::try_current()
        .map_err(|error| crate::Error::msg(500, format!("Background tasks require a Tokio runtime: {error}")))?;
    let work = context.background().ok_or_else(|| {
        crate::Error::msg(
            503,
            "Background tasks cannot start while the application is shutting down",
        )
    })?;

    run_background(context, &runtime, work, future);

    Ok(())
}

pub(crate) fn run_background(
    context: Context,
    runtime: &Handle,
    work: Background,
    future: impl Future<Output = Result<()>> + Send + 'static,
) {
    // Nothing awaits background work, so it belongs to no factory and no transaction...
    let context = context.without_factory();
    #[cfg(feature = "database")]
    let context = context.without_database_transaction();
    let cut_off = context.cutting_off();
    runtime.spawn(
        context
            .clone()
            .scope(async move {
                let _work = work;
                let result = tokio::select! {
                    biased;
                    () = cut_off => return,
                    result = AssertUnwindSafe(future).catch_unwind() => result,
                };
                let result = result.unwrap_or_else(|panic| Err(crate::exceptions::panic::into_error(&*panic)));

                if let Err(error) = result {
                    context.report(error);
                }
            })
            .instrument(tracing::Span::current()),
    );
}
