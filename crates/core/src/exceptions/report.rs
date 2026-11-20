//! Reporting errors: the statuses that error types declare, the log line of a reported error, and
//! the reports a request records.

use std::error::Error as StdError;
use std::sync::Arc;

use axum::body::Body;
use axum::response::{IntoResponse, Response};
use http::StatusCode;

use super::panic;
use crate::error::Error;

#[doc(hidden)]
pub type Report = Arc<dyn Fn(&Error) + Send + Sync>;
/// Whether an error is of a type, as [`Error::is`] tells.
#[doc(hidden)]
pub type Matches = fn(&Error) -> bool;
/// The error of a type inside an error, as [`Error::downcast_ref`] finds it.
#[doc(hidden)]
pub type Find = fn(&Error) -> Option<&(dyn StdError + 'static)>;

#[doc(hidden)]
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

pub(crate) fn log(error: &Error, console_rendered: bool) {
    let causes: Vec<String> = error.chain().skip(1).map(crate::error::message).collect();
    tracing::error!(
        target: "laravel::exceptions",
        error = %error,
        r#type = error.type_name(),
        location = error.location().map(tracing::field::display),
        ?causes,
        console_rendered,
        "error reported"
    );
}

// Not `Debug`, since formatting the reports under their lock would format application errors...
#[derive(Debug, Clone, Default)]
#[doc(hidden)]
pub struct RecordReports(pub Arc<std::sync::Mutex<Vec<Arc<Error>>>>);

/// Reports errors: decides whether an error is a failure, passes it to the application's
/// reporters, and logs it.
#[doc(hidden)]
pub struct Reporter {
    statuses: Vec<(Find, StatusCode)>,
    ignored: Vec<Matches>,
    reporters: Vec<Report>,
}

impl Reporter {
    #[doc(hidden)]
    pub const fn new(statuses: Vec<(Find, StatusCode)>, ignored: Vec<Matches>, reporters: Vec<Report>) -> Self {
        Self {
            statuses,
            ignored,
            reporters,
        }
    }

    /// The status the error responds with, and the error whose type gave it, when its type did.
    #[doc(hidden)]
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

    #[doc(hidden)]
    pub fn report_with(&self, error: &Error, status: StatusCode, console_rendered: bool) -> bool {
        if !status.is_server_error() || self.ignored.iter().any(|ignored| ignored(error)) {
            return false;
        }

        for report in &self.reporters {
            // A reporter's panic would escape every error boundary, so log it instead...
            if let Err(panicked) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| report(error))) {
                log(&panic::into_error(&*panicked), false);
            }
        }
        log(error, console_rendered);

        true
    }

    pub(crate) fn report(&self, error: &Error) -> bool {
        self.report_with(error, self.status_of(error).0, false)
    }

    #[doc(hidden)]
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
