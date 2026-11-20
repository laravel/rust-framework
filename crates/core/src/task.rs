//! Concurrent operations and tasks that keep the application's context and tracing span.
//!
//! A handler that calls two services can wait for both at once, and a request that records
//! analytics doesn't need to wait for the write. A task started with Tokio directly loses the
//! application context, so `resolve`, `config` and `once` panic inside it. The functions here
//! carry the context and tracing span into the task. The
//! [concurrency guide](https://github.com/laravel/rust-framework/blob/1.x/docs/tasks.md) walks
//! through them.
//!
//! Use [`join!`] or [`try_join!`] for concurrent work within the calling task, [`select!`] to wait
//! for whichever of several operations finishes first, [`timeout`] to give an operation a time
//! limit, and [`sleep`] to pause. Use [`spawn`] for an independently scheduled task,
//! [`spawn_blocking`] for synchronous work, [`background`] for best-effort work that the
//! application's shutdown waits for, and [`Ticks`] for work that repeats while the server runs.
//!
//! ```no_run
//! use laravel::task;
//! # async fn profile(id: i64) -> laravel::Result<String> { Ok(String::new()) }
//! # async fn orders(id: i64) -> laravel::Result<Vec<i64>> { Ok(Vec::new()) }
//!
//! # async fn example(user_id: i64) -> laravel::Result<()> {
//! let (profile, orders) = task::try_join!(profile(user_id), orders(user_id))?;
//! # Ok(()) }
//! ```

#[doc(hidden)]
pub mod ticks;

use std::fmt;
use std::future::{Future, IntoFuture};
use std::time::Duration;

use jiff::ZonedDateTimeArithmetic;
use tokio::runtime::Handle;
use tokio::task::JoinHandle;
use tracing::Instrument;

use crate::context::Context;
use crate::exceptions::panic;
use crate::foundation::shutdown::Background;
use crate::{Error, Result};

pub use self::ticks::{Tick, Ticks};
pub use tokio::{join, select, try_join};

/// Runs `future` with a time limit, such as `3.seconds()`, and returns its output. `future` is
/// anything you can `.await`, such as a request builder.
///
/// The limit starts when you call `timeout`. When the future doesn't finish in time, `timeout`
/// drops it, which cancels the work at the `.await` it was waiting on.
///
/// The output is wrapped in a `Result`, so a fallible future needs two `?`. The first `?` handles
/// the time limit, and the second handles the future's own error.
///
/// ```no_run
/// use laravel::http::client;
/// use laravel::task;
/// use laravel::time::ToSpan;
///
/// # async fn example() -> laravel::Result<()> {
/// let response = task::timeout(3.seconds(), client::get("https://rates.example.com/latest")).await??;
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// Fails with [`TimedOut`], a `504 Gateway Timeout` error, when the future doesn't finish within
/// the limit.
pub fn timeout<F: IntoFuture>(
    limit: impl Into<ZonedDateTimeArithmetic>,
    future: F,
) -> impl Future<Output = Result<F::Output>> {
    let limit = crate::clock::exact_duration(limit);
    let limited = tokio::time::timeout(limit, future);

    async move { limited.await.map_err(|_| Error::new(504, TimedOut { limit })) }
}

/// Waits for `span`, such as `500.milliseconds()`, without blocking the thread, so other requests
/// and tasks keep running.
///
/// The wait starts when you call `sleep`.
///
/// ```no_run
/// use laravel::task;
/// use laravel::time::ToSpan;
///
/// # async fn example() {
/// task::sleep(500.milliseconds()).await;
/// # }
/// ```
pub fn sleep(span: impl Into<ZonedDateTimeArithmetic>) -> impl Future<Output = ()> + Send + Sync + 'static {
    tokio::time::sleep(crate::clock::exact_duration(span))
}

/// An operation that didn't finish within the limit [`timeout`] gave it. Match it with
/// `error.is::<TimedOut>()`.
///
/// When a handler returns it, the response is `504 Gateway Timeout`.
#[derive(Debug)]
pub struct TimedOut {
    limit: Duration,
}

impl TimedOut {
    /// The limit the operation exceeded.
    #[must_use]
    pub fn limit(&self) -> crate::time::ExactDuration {
        self.limit.into()
    }
}

impl fmt::Display for TimedOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the operation didn't finish within {:?}", self.limit)
    }
}

impl std::error::Error for TimedOut {}

/// Spawn an async task with the caller's context and tracing span.
///
/// Returns Tokio's [`JoinHandle`], which resolves to the task's output.
///
/// The task shares the context, including values and `once` memos, rather than copying it.
/// Errors and unwind panics come back through the handle, and nothing reports them. Dropping the
/// handle detaches the task but doesn't cancel it. The server's graceful shutdown doesn't wait
/// for the task. Use [`background`] for fire-and-forget work that shutdown waits for.
///
/// # Panics
///
/// Panics outside an application context, or without a Tokio runtime.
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
/// Returns Tokio's [`JoinHandle`], which resolves to the closure's return value.
///
/// The closure shares the caller's context. Unwind panics come back through the handle. Started
/// blocking work can't be aborted, even if the caller times out or drops its handle. Limit how
/// many run at once for CPU-heavy work, and use an async task for ordinary async I/O. Server
/// shutdown doesn't wait for this work.
///
/// # Panics
///
/// Panics outside an application context, or without a Tokio runtime.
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
/// The work starts straight away, with the caller's shared context and tracing span. `Ok` means
/// the work started, not that it finished. The exception handler reports its error or panic.
///
/// The server waits for started work during graceful shutdown, and
/// [`Application::run`](crate::Application::run) waits once its console command finishes. Both
/// cancel the work at the deadline. Nested command invocations, test command invocations, and
/// custom runtimes don't wait for it. The work isn't deferred until after the response, and it
/// isn't durable. It has no retries and nothing runs it after the process exits. Use a
/// [queued job](crate::queue) for work that must happen.
///
/// # Errors
///
/// Fails without a Tokio runtime, or when the application has begun to shut down.
///
/// # Panics
///
/// Panics outside an application context.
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
    let (runtime, work) = admit(&context, Context::background, "background tasks")?;

    run_background(context, &runtime, work, future);

    Ok(())
}

/// Find the runtime and admit background work with `admission`: `Context::background` for work
/// that starts now, or `Context::committed_work` for work held until its transaction commits.
#[doc(hidden)]
pub fn admit(
    context: &Context,
    admission: fn(&Context) -> Option<Background>,
    work: &str,
) -> Result<(Handle, Background)> {
    let runtime = Handle::try_current()
        .map_err(|error| crate::error::fail(format!("{work} can't run without a Tokio runtime: {error}")))?;
    let admitted = admission(context).ok_or_else(|| {
        crate::abort_with(
            503,
            format!("{work} can't start while the application is shutting down"),
        )
    })?;

    Ok((runtime, admitted))
}

#[doc(hidden)]
pub fn run_background(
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
                    result = panic::catch(future) => result,
                };

                if let Err(error) = result {
                    context.report(error);
                }
            })
            .instrument(tracing::Span::current()),
    );
}
