use super::QueueManagerInternals as _;
use std::future::IntoFuture;
use std::time::Duration;

use futures_util::future::BoxFuture;
use tokio::sync::watch;

use super::QueueManager;
use super::commands::{Options, run};
use super::worker::{AbortOnDrop, Worker};
use crate::Result;
use crate::context::{Context, Internals};

/// Run a queue worker in this process.
///
/// Await the returned [`PendingWork`] to process jobs from the default connection's queue, as
/// `queue:work` does. Before you await it, you may choose the connection and the queues. You may
/// also stop the worker once its queues are empty or after one job. Otherwise, it runs until the
/// application shuts down or `queue:restart` restarts the workers.
///
/// The worker processes one job at a time, outside the caller's request and database
/// transaction. It dispatches the queue [events](super::events) and reports job errors, but
/// writes nothing to the console. Once the application starts shutting down, the worker takes no
/// more jobs and waits for the one it's running.
///
/// Awaiting returns the number of jobs the worker processed.
///
/// This [background task](crate::task::background) processes every job that's ready, then stops:
///
/// ```no_run
/// use laravel::queue;
///
/// # fn example() -> laravel::Result<()> {
/// laravel::task::background(async {
///     queue::work().on_queues(["high", "default"]).stop_when_empty().await?;
///
///     Ok(())
/// })?;
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// Awaiting fails when the connection isn't defined, uses the `sync` or `discard` driver, or its
/// driver can't be created. A worker that stops when its queues are empty also fails when it
/// can't reserve a job. Any other worker reports the error and tries again.
///
/// # Panics
///
/// Panics outside a request, a command, or an [`Application::scope`](crate::Application::scope).
#[track_caller]
pub fn work() -> PendingWork {
    PendingWork {
        context: Context::expect("laravel::queue::work()"),
        connection: None,
        queues: Vec::new(),
        once: false,
        stop_when_empty: false,
    }
}

/// A queue worker waiting to run, which [`work`] returns. Await it to run the worker.
#[derive(Debug)]
#[must_use = "the worker runs only when it's awaited"]
pub struct PendingWork {
    context: Context,
    connection: Option<String>,
    queues: Vec<String>,
    once: bool,
    stop_when_empty: bool,
}

impl PendingWork {
    /// Process jobs from this connection instead of the default connection.
    pub fn on_connection(mut self, connection: impl Into<String>) -> Self {
        self.connection = Some(connection.into());
        self
    }

    /// Process jobs from these queues in priority order, instead of the connection's queue. The
    /// worker takes a job from a later queue only when the queues before it have no job ready.
    pub fn on_queues<Q: Into<String>>(mut self, queues: impl IntoIterator<Item = Q>) -> Self {
        self.queues = queues.into_iter().map(Into::into).collect();
        self
    }

    /// Process the next job if one is ready, then stop, as Laravel's `queue:work --once` does.
    pub const fn once(mut self) -> Self {
        self.once = true;
        self
    }

    /// Stop once no job is ready, as `queue:work --stop-when-empty` does.
    pub const fn stop_when_empty(mut self) -> Self {
        self.stop_when_empty = true;
        self
    }
}

impl IntoFuture for PendingWork {
    type Output = Result<u64>;
    type IntoFuture = BoxFuture<'static, Result<u64>>;

    fn into_future(self) -> Self::IntoFuture {
        let context = self.context.of_application();
        let shutdown = context.shutdown();
        let options = Options {
            concurrency: 1,
            sleep: Duration::from_secs(3),
            max_jobs: self.once.then_some(1),
            max_time: None,
            stop_when_empty: self.once || self.stop_when_empty,
        };

        Box::pin(context.clone().scope(async move {
            let manager = QueueManager::of(context.services());
            let (connection, queue) = manager.route(self.connection.as_deref(), None)?;
            let worker = Worker::new(&manager, &connection, false).await?;
            let queues = if self.queues.is_empty() {
                vec![queue]
            } else {
                self.queues
            };
            let (stop, stopping) = watch::channel(false);
            let _shutdown = AbortOnDrop(tokio::spawn(async move {
                shutdown.await;
                stop.send_replace(true);
            }));

            run(worker, &queues, &options, stopping, None).await
        }))
    }
}
