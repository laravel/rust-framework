//! The request, command, job, or scheduled task that is running, and its Laravel Cloud trace ID.

use std::ffi::OsString;
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::{Context, Internals as _};

/// The command, job, or scheduled task that a context runs. Empty for a request, and for a job that
/// runs inside the work that dispatched it, which counts as part of that work.
#[derive(Debug, Default)]
pub struct Running(pub OnceLock<Arc<Execution>>);

#[derive(Debug)]
pub enum Execution {
    /// The request's context, which already holds the request. Recording this in that context's
    /// [`Running`] would keep the context alive forever.
    Request(Context),
    Command {
        cloud_trace_id: String,
        started_at: Timestamp,
        name: String,
        /// The command line, already redacted.
        line: String,
    },
    Job {
        cloud_trace_id: String,
        started_at: Timestamp,
        name: String,
        id: String,
        connection: String,
        queue: String,
        attempt: u32,
        attempt_id: String,
    },
    ScheduledTask(ScheduledTask),
}

/// A run of a scheduled task. The scheduler passes it to the process it starts for the task.
#[derive(Debug, Serialize, Deserialize)]
pub struct ScheduledTask {
    pub cloud_trace_id: String,
    pub started_at: Timestamp,
    pub name: String,
    pub cron: String,
    pub repeat_seconds: Option<u8>,
    pub without_overlapping: bool,
    pub on_one_runner: bool,
    #[serde(skip)]
    pub command_reported: AtomicBool,
}

impl Execution {
    /// The nearest execution that the current code runs for, from the current context through its
    /// parents. While Laravel Cloud's error monitoring is off, this finds only requests.
    pub fn enclosing() -> Option<Arc<Self>> {
        std::iter::successors(Context::current(), Context::parent).find_map(|context| {
            if context.request().is_some() {
                return Some(Arc::new(Self::Request(context)));
            }

            context.local::<Running>().0.get().cloned()
        })
    }

    /// `None` for a request without a `Cloud-Request-ID` header.
    pub fn cloud_trace_id(&self) -> Option<&str> {
        match self {
            Self::Request(context) => context.request()?.cloud_request_id(),
            Self::Command { cloud_trace_id, .. }
            | Self::Job { cloud_trace_id, .. }
            | Self::ScheduledTask(ScheduledTask { cloud_trace_id, .. }) => Some(cloud_trace_id),
        }
    }
}

/// Holds the [`ScheduledTask`] as JSON in a process that the scheduler started.
const TASK_ENV: &str = "LARAVEL_CLOUD_SCHEDULED_TASK";

/// Names the file that the process writes to once it reports why its command failed. The exit
/// status can't say so, because a command may also return a failing status without an error.
const REPORTED_ENV: &str = "LARAVEL_CLOUD_SCHEDULED_TASK_REPORTED";

impl ScheduledTask {
    /// Makes `context`, which is about to run a command, part of the scheduled task that runs the
    /// command: the caller's in tests, or else the one that the scheduler passed to this process.
    pub fn continue_in(context: &Context) {
        if context.config().cloud.error_monitoring.is_none() {
            return;
        }

        let task = Execution::enclosing()
            .filter(|execution| matches!(**execution, Execution::ScheduledTask(_)))
            .or_else(|| {
                let task = serde_json::from_str(&std::env::var(TASK_ENV).ok()?).ok()?;
                Some(Arc::new(Execution::ScheduledTask(task)))
            });
        if let Some(task) = task {
            let _ = context.local::<Running>().0.set(task);
        }
    }

    pub fn env(&self, reported: Option<&Path>) -> Vec<(&'static str, OsString)> {
        let task = serde_json::to_string(self).expect("a scheduled task serializes");
        let reported = reported.map(|path| (REPORTED_ENV, path.into()));

        std::iter::once((TASK_ENV, task.into())).chain(reported).collect()
    }

    /// Records that a command reported its own failure, so the scheduler doesn't report it again.
    pub fn mark_command_reported(&self) {
        self.command_reported.store(true, Ordering::Relaxed);
        if let Some(path) = std::env::var_os(REPORTED_ENV) {
            // Doesn't create the file, because the scheduler has deleted it if it's gone...
            let file = std::fs::OpenOptions::new().write(true).open(path);
            let _ = file.and_then(|mut file| file.write_all(b"1"));
        }
    }
}
