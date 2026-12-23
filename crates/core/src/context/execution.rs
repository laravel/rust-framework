//! The command or job that a context runs, and the trace ID that Laravel Cloud knows it by.

use std::sync::{Arc, OnceLock};

use jiff::Timestamp;

use super::{Context, Internals as _};
use crate::config::Config;

/// What a context runs. Empty for a request, and for a job that runs inside the work that dispatched
/// it, whose errors report as that work.
#[derive(Debug, Default)]
pub struct Running(pub OnceLock<Arc<Execution>>);

#[derive(Debug)]
pub enum Execution {
    Command {
        trace_id: String,
        started_at: Timestamp,
        name: String,
        /// The command line, already redacted.
        line: String,
    },
    Job {
        trace_id: String,
        started_at: Timestamp,
        name: String,
        id: String,
        connection: String,
        queue: String,
        attempt: u32,
        attempt_id: String,
    },
}

impl Execution {
    pub fn command(config: &Config, name: String, line: String) -> Self {
        let id = config.cloud.command_uuid.as_deref();
        let id = id.and_then(|id| id.strip_prefix("comm-").unwrap_or(id).parse().ok());

        Self::Command {
            trace_id: id.unwrap_or_else(crate::str::uuid7).to_string(),
            started_at: crate::clock::system_timestamp(),
            name,
            line,
        }
    }

    pub fn current() -> Option<Arc<Self>> {
        Self::of(&Context::current()?)
    }

    pub(crate) fn of(context: &Context) -> Option<Arc<Self>> {
        context.local::<Running>().0.get().cloned()
    }

    pub(crate) fn trace_id(&self) -> &str {
        match self {
            Self::Command { trace_id, .. } | Self::Job { trace_id, .. } => trace_id,
        }
    }
}

/// The context of the request, command, or job that the current code runs for: the nearest that is a
/// request or has an [`Execution`], from the current one through its parents.
pub(crate) fn enclosing_context() -> Option<Context> {
    std::iter::successors(Context::current(), Context::parent)
        .find(|context| context.request().is_some() || Execution::of(context).is_some())
}

/// The trace ID of what is running, which the jobs it dispatches carry. `None` while Laravel Cloud's
/// error monitoring is off.
pub fn trace_id() -> Option<String> {
    let context = enclosing_context()?;
    context.config().cloud.error_monitoring.as_ref()?;

    match context.request() {
        Some(request) => request.cloud_request_id().map(str::to_owned),
        None => Execution::of(&context).map(|execution| execution.trace_id().to_owned()),
    }
}
