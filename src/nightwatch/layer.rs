//! Log events, as Nightwatch log records: a `tracing` layer beside the application's channels.

use std::fmt;

use serde_json::{Map, Value};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::Context;

use crate::foundation::logging::{COMMAND_TARGET, REQUEST_TARGET};

/// Reports log events to the execution they happen in. Events outside one, such as at startup,
/// aren't reported, nor are the lines that end each request and command, which their own
/// records cover.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct LogLayer;

impl<S: Subscriber> tracing_subscriber::Layer<S> for LogLayer {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        let metadata = event.metadata();
        let target = metadata.target();
        // Nightwatch's own warnings would only add to what can't be sent...
        let is_summary = (target == REQUEST_TARGET || target == COMMAND_TARGET) && *metadata.level() > Level::WARN;
        if target == super::TARGET || is_summary {
            return;
        }

        let Some(execution) = super::log_target() else {
            return;
        };

        let mut fields = Fields::default();
        event.record(&mut fields);
        super::log(execution, level(*metadata.level()), fields.message, &fields.context);
    }
}

/// The level name Nightwatch expects.
fn level(level: Level) -> &'static str {
    match level {
        Level::ERROR => "error",
        Level::WARN => "warning",
        Level::INFO => "info",
        Level::DEBUG | Level::TRACE => "debug",
    }
}

/// An event's message, and its other fields as the record's context.
#[derive(Default)]
struct Fields {
    message: String,
    context: Map<String, Value>,
}

impl Fields {
    fn insert(&mut self, field: &Field, value: Value) {
        if field.name() == "message" {
            self.message = match value {
                Value::String(message) => message,
                other => other.to_string(),
            };
        } else {
            self.context.insert(field.name().to_owned(), value);
        }
    }
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.insert(field, Value::from(value));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.insert(field, Value::from(value));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.insert(field, Value::from(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.insert(field, Value::from(value));
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.insert(field, Value::from(value));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.insert(field, Value::from(format!("{value:?}")));
    }
}
