//! The request, command, or job that is running, and its Laravel Cloud trace ID.

use std::sync::{Arc, OnceLock};

use jiff::Timestamp;

use super::{Context, Internals as _};
use crate::config::Config;

/// The command or job that a context runs. Empty for a request, and for a job that runs inside the
/// work that dispatched it, which counts as part of that work.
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
}

impl Execution {
    pub fn command(config: &Config, name: String, line: String) -> Self {
        let id = config.cloud.command_uuid.as_deref();
        let id = id.and_then(|id| id.strip_prefix("comm-").unwrap_or(id).parse().ok());

        Self::Command {
            cloud_trace_id: id.unwrap_or_else(crate::str::uuid7).to_string(),
            started_at: crate::clock::system_timestamp(),
            name,
            line,
        }
    }

    /// The nearest execution that the current code runs for, from the current context through its
    /// parents.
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
            Self::Command { cloud_trace_id, .. } | Self::Job { cloud_trace_id, .. } => Some(cloud_trace_id),
        }
    }
}
