//! Reporting errors: the statuses that error types declare, the log line of a reported error, and
//! the reports a request records.

use std::cell::Cell;
use std::error::Error as StdError;
use std::sync::Arc;

use axum_core::body::Body;
use axum_core::response::{IntoResponse, Response};
use http::StatusCode;
use serde_json::Value;

use super::cloud::CloudReporter;
use super::panic;
use crate::error::Error;

pub type Report = Arc<dyn Fn(&Error) + Send + Sync>;
/// Whether an error is of a type, as [`Error::is`] tells.
pub type Matches = fn(&Error) -> bool;
/// The error of a type inside an error, as [`Error::downcast_ref`] finds it.
pub type Find = fn(&Error) -> Option<&(dyn StdError + 'static)>;

#[derive(Debug)]
pub struct __Status {
    pub of: fn(&Error) -> Option<(StatusCode, &(dyn StdError + 'static))>,
}
inventory::collect!(__Status);

/// The status an error's type derives with `#[status(..)]`, and the error of that type.
pub(crate) fn derived_status(error: &Error) -> Option<(StatusCode, &(dyn StdError + 'static))> {
    inventory::iter::<__Status>
        .into_iter()
        .find_map(|status| (status.of)(error))
}

/// Logs a reported error with its message as the line's message, as Laravel Classic does, and its
/// type, location, and causes as the line's fields. The causes are a JSON list, which the JSON log
/// formats write as a list, and an error without causes has no `causes` field.
pub(crate) fn log(error: &Error, console_rendered: bool) {
    let causes: Vec<Value> = error
        .chain()
        .skip(1)
        .map(|cause| crate::error::message(cause).into())
        .collect();
    CONSOLE_RENDERED.set(console_rendered);
    tracing::error!(
        target: "laravel::exceptions",
        r#type = error.type_name(),
        location = error.location().map(tracing::field::display),
        causes = (!causes.is_empty()).then(|| tracing::field::display(serde_json::Value::Array(causes))),
        "{error}"
    );
    CONSOLE_RENDERED.set(false);
}

thread_local! {
    static CONSOLE_RENDERED: Cell<bool> = const { Cell::new(false) };
}

/// Whether the reported error that this thread is logging is one the console printed already, so
/// the stderr and stdout log channels leave its line out. Log formatters run on the thread that
/// logs the event, so the line needs no field of its own to say so.
pub fn console_rendered() -> bool {
    CONSOLE_RENDERED.get()
}

// Not `Debug`, since formatting the reports under their lock would format application errors...
#[derive(Debug, Clone, Default)]
pub struct RecordReports(pub Arc<std::sync::Mutex<Vec<Arc<Error>>>>);

/// Reports errors: decides whether an error is a failure, passes it to the application's
/// reporters, and logs it.
pub struct Reporter {
    statuses: Vec<(Find, StatusCode)>,
    ignored: Vec<Matches>,
    reporters: Vec<Report>,
    cloud: Option<CloudReporter>,
}

impl Reporter {
    pub const fn new(statuses: Vec<(Find, StatusCode)>, ignored: Vec<Matches>, reporters: Vec<Report>) -> Self {
        Self {
            statuses,
            ignored,
            reporters,
            cloud: None,
        }
    }

    /// Sends reported errors to Laravel Cloud too, when `cloud` is `Some`.
    #[must_use]
    pub fn with_cloud(mut self, cloud: Option<CloudReporter>) -> Self {
        self.cloud = cloud;
        self
    }

    /// The status the error responds with, and the error whose type gave it, when its type did.
    pub fn status_of<'e>(&self, error: &'e Error) -> (StatusCode, Option<&'e (dyn StdError + 'static)>) {
        if let Some(status) = error.given_status() {
            return (status, None);
        }

        self.statuses
            .iter()
            .rev()
            .find_map(|(find, status)| Some((*status, find(error)?)))
            .or_else(|| derived_status(error))
            .map_or((StatusCode::INTERNAL_SERVER_ERROR, None), |(status, cause)| {
                (status, Some(cause))
            })
    }

    pub fn report_with(&self, error: &Error, status: StatusCode, console_rendered: bool) -> bool {
        if !status.is_server_error() || self.ignored.iter().any(|ignored| ignored(error)) {
            return false;
        }

        for report in &self.reporters {
            // A reporter's panic would escape every error boundary, so log it instead...
            if let Err(panicked) = panic::catch_unwind_sync(|| report(error)) {
                log(&panic::into_error(&*panicked), false);
            }
        }
        // Laravel Cloud takes the place of the log line once it has the error, unless told not to...
        let sent_to_cloud = self.cloud.as_ref().is_some_and(|cloud| cloud.report(error));
        if !sent_to_cloud {
            log(error, console_rendered);
        }

        true
    }

    pub(crate) fn report(&self, error: &Error) -> bool {
        self.report_with(error, self.status_of(error).0, false)
    }

    pub fn report_for_console(&self, error: &Error) {
        self.report_with(error, self.status_of(error).0, true);
    }
}

impl Default for Reporter {
    fn default() -> Self {
        Self::new(Vec::new(), Vec::new(), Vec::new())
    }
}

impl std::fmt::Debug for Reporter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reporter")
            .field("statuses", &self.statuses.len())
            .field("ignored", &self.ignored.len())
            .field("reporters", &self.reporters.len())
            .field("cloud", &self.cloud.is_some())
            .finish()
    }
}

/// An error waiting to be rendered by the nearest response boundary.
#[derive(Debug, Clone)]
pub struct PendingError(pub Error);

/// Returning an error from a handler responds with its status. The error
/// boundary around the handler then reports and renders the error.
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let mut response = Response::new(Body::empty());
        *response.status_mut() = self.status();
        response.extensions_mut().insert(PendingError(self));
        response
    }
}
