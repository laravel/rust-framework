use super::QueueManagerInternals as _;
use std::future::IntoFuture;

use futures_util::future::BoxFuture;
use jiff::Timestamp;
use serde::Serialize;

use super::{JobId, QueueManager};
use crate::Result;
use crate::context::{Context, Internals};

#[cfg(not(feature = "database"))]
use self::unsupported::Store;
#[cfg(feature = "database")]
use super::database::Failed as Store;

/// A job that failed for good, as the failed jobs table keeps it.
///
/// `FailedJob` serializes to JSON, so a route can return it to show the failed jobs. The job's
/// payload stays in the table, and [`retry_failed_job`] pushes it back onto its queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct FailedJob {
    /// The ID that the job's dispatch returned.
    pub id: JobId,
    /// The connection the job failed on.
    pub connection: String,
    /// The queue the job failed on.
    pub queue: String,
    /// The job's name, as `queue:work` and `queue:failed` show it, or `None` when the job can't be
    /// read.
    pub name: Option<String>,
    /// The error the job failed with.
    pub error: String,
    /// When the job failed for good.
    pub failed_at: Timestamp,
}

/// List failed jobs, most recently failed first, matching the `queue:failed` command.
///
/// Narrow the list to one [`queue`](PendingFailedJobs::queue) and set a
/// [`limit`](PendingFailedJobs::limit). Without a limit, the list holds every failed job:
///
/// ```no_run
/// use laravel::queue;
///
/// # async fn example() -> laravel::Result<()> {
/// let failed = queue::failed_jobs().queue("emails").limit(50).await?;
/// # Ok(()) }
/// ```
///
/// # Panics
///
/// Panics outside a request, a command, or an [`Application::scope`](crate::Application::scope).
#[track_caller]
pub fn failed_jobs() -> PendingFailedJobs {
    PendingFailedJobs {
        context: Context::expect("laravel::queue::failed_jobs()"),
        queue: None,
        limit: None,
    }
}

/// A list of failed jobs that [`failed_jobs`] builds. Await it to read the failed jobs.
///
/// # Errors
///
/// Awaiting the list fails when `config.queue.failed` is `FailedJobs::Discard`, or when the
/// failed jobs table can't be read.
#[derive(Debug)]
#[must_use = "failed jobs are read only when the list is awaited"]
pub struct PendingFailedJobs {
    context: Context,
    queue: Option<String>,
    limit: Option<usize>,
}

impl PendingFailedJobs {
    /// Only list jobs that failed on this queue, on any connection.
    pub fn queue(mut self, queue: impl Into<String>) -> Self {
        self.queue = Some(queue.into());
        self
    }

    /// List at most this many failed jobs.
    pub const fn limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }
}

impl IntoFuture for PendingFailedJobs {
    type Output = Result<Vec<FailedJob>>;
    type IntoFuture = BoxFuture<'static, Result<Vec<FailedJob>>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let limit = self.limit.map(|limit| u64::try_from(limit).unwrap_or(u64::MAX));

            store(&QueueManager::of(self.context.services()))?
                .list(self.queue.as_deref(), limit)
                .await
        })
    }
}

/// Find a failed job by its ID.
///
/// Returns `None` when no failed job has the ID, such as after the job was retried or
/// forgotten.
///
/// # Errors
///
/// Fails when `config.queue.failed` is `FailedJobs::Discard`, or when the failed jobs table can't
/// be read.
///
/// # Panics
///
/// Panics outside a request, a command, or an [`Application::scope`](crate::Application::scope).
pub async fn find_failed_job(id: JobId) -> Result<Option<FailedJob>> {
    let manager = crate::container::built::<QueueManager>("laravel::queue::find_failed_job()");

    store(&manager)?.find(id).await
}

/// Retry a failed job, matching the `queue:retry` command.
///
/// The job goes back onto its connection and queue with the same ID, all of its tries, and a
/// fresh `retry_for`, and leaves the failed jobs. Returns `false` when no failed job has the ID.
///
/// # Errors
///
/// Fails when `config.queue.failed` is `FailedJobs::Discard`, the failed jobs table can't be read
/// or written, the job can't be read, or its connection can't accept it. A job on the `sync`
/// connection runs as soon as it's pushed, so this also returns the job's own error.
///
/// # Panics
///
/// Panics outside a request, a command, or an [`Application::scope`](crate::Application::scope).
pub async fn retry_failed_job(id: JobId) -> Result<bool> {
    let manager = crate::container::built::<QueueManager>("laravel::queue::retry_failed_job()");

    store(&manager)?.retry(&manager, id).await
}

/// Delete a failed job, matching the `queue:forget` command.
///
/// Returns `false` when no failed job has the ID.
///
/// # Errors
///
/// Fails when `config.queue.failed` is `FailedJobs::Discard`, or when the failed jobs table can't
/// be written.
///
/// # Panics
///
/// Panics outside a request, a command, or an [`Application::scope`](crate::Application::scope).
pub async fn forget_failed_job(id: JobId) -> Result<bool> {
    let manager = crate::container::built::<QueueManager>("laravel::queue::forget_failed_job()");

    store(&manager)?.forget(id).await
}

fn store(manager: &QueueManager) -> Result<Store> {
    #[cfg(feature = "database")]
    return manager.failed()?.ok_or_else(not_kept);
    #[cfg(not(feature = "database"))]
    match manager.failed()? {
        Some(never) => match never {},
        None => Err(not_kept()),
    }
}

/// Push a failed job's payload back to its queue as though it were just dispatched.
#[cfg(feature = "database")]
pub(crate) async fn requeue(manager: &QueueManager, connection: &str, queue: &str, payload: &str) -> Result<()> {
    let mut payload = super::payload::Payload::decode(payload)?;
    payload.dispatched_at = super::payload::unix_now();
    payload.deduplication_id = None;

    manager
        .push(connection, queue, &payload, std::time::Duration::ZERO)
        .await
}

/// The error of reading or changing failed jobs when none are kept.
pub(crate) fn not_kept() -> crate::Error {
    crate::error::fail("failed jobs aren't kept; `config.queue.failed` is `FailedJobs::Discard`")
}

#[cfg(not(feature = "database"))]
mod unsupported {
    use std::convert::Infallible;

    use super::FailedJob;
    use crate::Result;
    use crate::queue::{JobId, QueueManager};

    pub(crate) struct Store(Infallible);

    impl Store {
        pub(crate) async fn list(&self, _queue: Option<&str>, _limit: Option<u64>) -> Result<Vec<FailedJob>> {
            match self.0 {}
        }

        pub(crate) async fn find(&self, _id: JobId) -> Result<Option<FailedJob>> {
            match self.0 {}
        }

        pub(crate) async fn retry(&self, _manager: &QueueManager, _id: JobId) -> Result<bool> {
            match self.0 {}
        }

        pub(crate) async fn forget(&self, _id: JobId) -> Result<bool> {
            match self.0 {}
        }
    }
}
