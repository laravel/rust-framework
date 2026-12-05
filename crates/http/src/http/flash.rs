//! Data a response asks the session to keep for the next request.

use serde::Serialize;
use serde_json::Value;

use crate::context::{Context, Internals as _};
use crate::session::{Session, SessionInternals as _};

/// The keys and values that a response flashes. `StartSession` writes them to the session as the response leaves.
#[derive(Debug, Clone, Default)]
pub struct Flash(pub(crate) Vec<(String, Value)>);

impl Flash {
    /// Flash a value for the next request, or log an error when it can't be serialized as JSON.
    /// During a request without a session, such as on an `api` route, the value is dropped with
    /// a warning, because nothing would save it.
    pub(crate) fn push(&mut self, key: impl Into<String>, value: impl Serialize) {
        let key = key.into();

        if let Some(context) = Context::current()
            && context.request().is_some()
            && Session::of(&context).is_none()
        {
            tracing::warn!(
                key,
                "data flashed with a response was dropped, because the route has no session: flash data on routes in the `web` group"
            );
            return;
        }

        match serde_json::to_value(value) {
            Ok(value) => self.0.push((key, value)),
            Err(error) => crate::foundation::telemetry::logging(
                &error,
                || tracing::error!(%error, key, "failed to serialize data flashed with a response"),
            ),
        }
    }
}
