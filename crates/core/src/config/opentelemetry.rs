//! The `opentelemetry` configuration section. Needs the `opentelemetry` feature.
//!
//! # Spans
//!
//! With the `opentelemetry` feature, Laravel exports these spans, with
//! OpenTelemetry's semantic conventions:
//!
//! | Span | Name | Attributes |
//! | --- | --- | --- |
//! | Each request | The method and route, or the method alone when no route matches | `http.request.method`, `http.route`, `url.path`, `url.scheme`, and `http.response.status_code`. A `5xx` response marks the span as failed |
//! | Each outgoing request, including its retries | The method | `http.request.method`, `url.full` without its query or credentials, `server.address`, `server.port`, and `http.response.status_code`. A `4xx` or `5xx` response, or no response, marks the span as failed |
//! | Each console command, except long-running ones such as `serve`, `schedule:work`, and `queue:work` | The command's name | `process.exit.code`. A nonzero exit code marks the span as failed |
//! | Each attempt of a queued job | The job's name | `messaging.system`, `messaging.operation.type`, `messaging.destination.name` for the queue, and `messaging.message.id` for the job's ID. `messaging.system` is `aws_sqs` on SQS and Laravel Cloud, and the connection's driver otherwise. A failed attempt marks the span as failed |
//! | Each scheduled task | The task's description | |
//! | Each database query | The statement, such as `SELECT` | `db.system.name`, `db.operation.name`, and `db.query.text`, with placeholders rather than bound values |
//! | Each cache operation | `cache.get`, `cache.put`, `cache.remove`, `cache.increment`, or `cache.flush` | `cache.store`, `cache.key`, and `cache.hit` for a read |
//! | Each Redis command or pipeline | The command, or `PIPELINE` | `db.system.name` and `db.operation.name`, without the arguments |
//! | Each mail render and transport call | `mail.render` or `mail.send` | `mail.mailer`, `mail.transport`, `mail.message.id`, `mail.recipients` as a count, and `mail.provider.message_id`, without addresses, subjects, or bodies |
//!
//! Spans also keep the fields that log lines show, such as the request's `id`.
//! A request's span ends when the server has sent the whole response,
//! including a streamed body. A queue worker sends no spans for its own
//! upkeep, so an idle worker sends nothing.
//!
//! # Trace context
//!
//! A request with valid W3C Trace Context headers, `traceparent` and
//! `tracestate`, continues the trace they name, and follows its decision on
//! whether to sample. A request without them, or with invalid ones, starts a
//! new trace. Any client can send the headers, which change only how the
//! tracing tool groups the request's spans. Outgoing requests send the headers
//! for their own spans.
//!
//! A queued job stores the trace context of the span that dispatched it, so
//! each attempt, including retries, is a span in the dispatching trace. The
//! next job in a chain continues the trace of the job before it. A job
//! dispatched outside any span starts a new trace on each attempt.
//!
//! # Shutdown
//!
//! The exporter sends a batch every five seconds by default. When
//! [`Application::run`](crate::Application::run) returns, after the command
//! and its background work finish, and when the server stops, it exports the
//! waiting spans, waiting at most five seconds. An application that installs
//! the logger itself keeps the logger's guard until it stops, and sets the
//! exporter's variables in the process's environment, since nothing loads
//! `.env` into it.

use super::{Env, Section};

/// Exporting traces to OpenTelemetry, read from the environment by [`OpenTelemetry::from_env`].
///
/// Laravel exports traces over OTLP, as HTTP with protobuf, once an endpoint is set:
///
/// ```ini
/// OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318
/// ```
///
/// The endpoint and service name come from the application's environment,
/// including its `.env` and variables given to the builder. The exporter
/// reads the other standard variables itself, such as
/// `OTEL_EXPORTER_OTLP_HEADERS`, `OTEL_TRACES_SAMPLER` and
/// `OTEL_RESOURCE_ATTRIBUTES`, from the process's environment, which
/// [`Application::run`](crate::Application::run) loads `.env` into.
#[derive(Debug, Clone, PartialEq, Eq, Section)]
pub struct OpenTelemetry {
    /// The full URL to export traces to, or `None` to not export them. It's
    /// `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`, or else `OTEL_EXPORTER_OTLP_ENDPOINT`
    /// with `/v1/traces` added. It's `None` when `OTEL_SDK_DISABLED` is `true`
    /// or `OTEL_TRACES_EXPORTER` is `none`.
    #[env(with = traces_endpoint)]
    pub endpoint: Option<String>,
    /// The service name to export traces under, from `OTEL_SERVICE_NAME`. `None` uses the
    /// application's [name](super::app::App::name).
    #[env("OTEL_SERVICE_NAME")]
    pub service_name: Option<String>,
}

fn traces_endpoint(env: &Env) -> Option<String> {
    let disabled = env.get("OTEL_SDK_DISABLED").unwrap_or(false)
        || env
            .get::<String>("OTEL_TRACES_EXPORTER")
            .is_some_and(|exporter| exporter == "none");
    if disabled {
        return None;
    }

    env.get("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT").or_else(|| {
        env.get::<String>("OTEL_EXPORTER_OTLP_ENDPOINT")
            .map(|base| format!("{}/v1/traces", base.trim_end_matches('/')))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traces_are_exported_to_the_configured_endpoint_unless_they_are_disabled() {
        let endpoint = |vars: &[(&str, &str)]| OpenTelemetry::from_env(&Env::from_iter(vars.iter().copied())).endpoint;
        let base = ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://localhost:4318/");
        let traces = "https://o1.ingest.sentry.io/api/2/integration/otlp/v1/traces";

        assert_eq!(endpoint(&[]), None);
        assert_eq!(endpoint(&[base]).as_deref(), Some("http://localhost:4318/v1/traces"));
        assert_eq!(
            endpoint(&[base, ("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", traces)]).as_deref(),
            Some(traces)
        );
        assert_eq!(endpoint(&[base, ("OTEL_SDK_DISABLED", "true")]), None);
        assert_eq!(endpoint(&[base, ("OTEL_TRACES_EXPORTER", "none")]), None);
        assert!(endpoint(&[base, ("OTEL_TRACES_EXPORTER", "otlp")]).is_some());
    }
}
