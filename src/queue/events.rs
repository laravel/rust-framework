//! Events the queue worker dispatches as it processes jobs. The `sync` connection and
//! `dispatch_sync` don't dispatch them.
//!
//! Listeners run in the job's context, so they see the context values it was dispatched with and
//! the values it added as it ran:
//!
//! ```
//! use laravel::Application;
//! use laravel::event::Event;
//! use laravel::queue::events::JobFailed;
//!
//! Application::configure().with_events(|events, _| {
//!     events.listen(|event: Event<JobFailed>| async move {
//!         tracing::error!(job = %event.job.name, error = %event.error, "A job failed for good");
//!     });
//! });
//! ```

use std::fmt;

use super::JobId;
use crate::time::ExactDuration;

/// Which job an event is about, and where it ran.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct JobInfo {
    /// The ID its dispatch returned.
    pub id: JobId,
    /// Its registered name.
    pub name: String,
    /// The connection it came from.
    pub connection: String,
    /// The queue it came from.
    pub queue: String,
    /// Which run this was, starting at 1.
    pub attempt: u32,
}

/// Dispatched after each attempt of a job, however it ended.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct JobProcessed {
    /// The job.
    pub job: JobInfo,
    /// How the attempt ended.
    pub outcome: JobOutcome,
    /// How long the attempt took, including its `failed` hook.
    pub duration: ExactDuration,
}

/// Dispatched when a job fails for good, after its `failed` hook.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct JobFailed {
    /// The job.
    pub job: JobInfo,
    /// The error it failed with.
    ///
    /// Check what failed with [`Error::is`](crate::Error::is), such as
    /// `error.is::<JobTimedOut>()` for [`JobTimedOut`](crate::queue::JobTimedOut).
    pub error: crate::Error,
}

/// How an attempt of a job ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum JobOutcome {
    /// It finished, and the job was removed from its queue.
    Succeeded,
    /// It released the job, to run again after a delay.
    Released,
    /// It deleted the job.
    Deleted,
    /// A later dispatch of the debounced job replaced it, so the job was removed without running.
    Debounced,
    /// It failed, and the job will be retried after its backoff.
    Retrying,
    /// It failed for good.
    Failed,
}

impl fmt::Display for JobOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Succeeded => "succeeded",
            Self::Released => "released",
            Self::Deleted => "deleted",
            Self::Debounced => "debounced",
            Self::Retrying => "retrying",
            Self::Failed => "failed",
        })
    }
}
