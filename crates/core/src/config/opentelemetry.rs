//! The `opentelemetry` configuration section. Needs the `opentelemetry` feature.
//!
//! # Spans
//!
//! With the `opentelemetry` feature, Laravel exports these spans and follows OpenTelemetry's
//! semantic conventions for their attributes:
//!
//! | Span | Name | Attributes |
//! | --- | --- | --- |
//! | Each request | The method and route, or the method alone when no route matches | `http.request.method`, `http.route`, `url.path`, `url.scheme`, and `http.response.status_code`. A `5xx` response marks the span as failed |
//! | Each outgoing request, including its retries | The method | `http.request.method`, `url.full` without its query or credentials, `server.address`, `server.port`, and `http.response.status_code`. A `4xx` or `5xx` response, or no response, marks the span as failed |
//! | Each console command, except long-running ones such as `serve`, `schedule:work`, and `queue:work` | The command's name | `process.exit.code`. A nonzero exit code marks the span as failed |
//! | Each attempt of a queued job | The job's name | `messaging.system`, `messaging.operation.type`, `messaging.destination.name` for the queue, and `messaging.message.id` for the job's ID. `messaging.system` is `aws_sqs` on SQS and Laravel Cloud, and the connection's driver otherwise. A failed attempt marks the span as failed |
//! | Each scheduled task | The task's description | A failed task marks the span as failed |
//! | Each advance of a workflow run | `workflow` and the workflow's name | `workflow` and `run`. A failed run marks the span as failed |
//! | Each attempt of a workflow step | `step` and the step's name | `workflow`, `run`, `step`, and `attempt`. A failed attempt marks the span as failed |
//! | Each database query | The SQL operation and table, such as `SELECT orders`, or the operation alone when no table applies | `db.system.name`, `db.operation.name`, `db.collection.name` when a table applies, and `db.query.text`, with placeholders rather than bound values. A failed query marks the span as failed |
//! | Each cache operation | `cache.get`, `cache.put`, `cache.remove`, `cache.increment`, or `cache.flush` | `cache.store`, `cache.key`, and `cache.hit` for a read |
//! | Each Redis command or pipeline | The command, or `PIPELINE` | `db.system.name` and `db.operation.name`, without the arguments. A failed command marks the span as failed |
//! | Each mail render and transport call | `mail.render` or `mail.send` | `mail.mailer`, `mail.transport`, `mail.message.id`, `mail.recipients` as a count, and `mail.provider.message_id`, without addresses, subjects, or bodies |
//! | Each SMS send | `sms.send` | `sms.sender`, `sms.driver`, `sms.message.id`, and `sms.provider.message_id`, without phone numbers or bodies |
//!
//! Spans also keep the fields that log lines show, such as the request's `id`. A request's span
//! ends when the server has sent the whole response, including a streamed body. A queue worker
//! sends no spans for its own upkeep, so an idle worker sends nothing.
//!
//! # Trace context
//!
//! When a request has valid W3C Trace Context headers, `traceparent` and `tracestate`, its spans
//! continue the trace that the headers name and follow that trace's sampling decision. A request
//! without the headers, or with invalid headers, starts a new trace. Any client can send the
//! headers, but they change only how the tracing tool groups the request's spans. Outgoing
//! requests send the headers for their own spans.
//!
//! A queued job stores the trace context of the span that dispatched it, so each attempt,
//! including each retry, is a span in the dispatching trace. The next job in a chain continues
//! the trace of the job before it. A job dispatched outside any span starts a new trace on each
//! attempt.
//!
//! A scheduled task's process gets the task span's trace context in its `TRACEPARENT` and
//! `TRACESTATE` variables. A command that starts outside any span continues the trace those
//! variables name, so a scheduled command's span is a child of its task's span.
//!
//! # Shutdown
//!
//! By default, the exporter sends a batch of spans every five seconds. It also exports the
//! waiting spans when the server stops, and when [`Application::run`](crate::Application::run)
//! returns after the command and its background work finish. Each of these final exports waits
//! at most five seconds.
//!
//! If your application installs the logger itself, keep the logger's guard alive until the
//! application stops. Set the exporter's variables in the process's environment too, because
//! nothing loads `.env` into it in that case.

use super::{Env, Section};

/// Where and how the application exports traces to OpenTelemetry.
///
/// [`OpenTelemetry::from_env`] reads the section from the environment. Laravel exports traces
/// over OTLP, using HTTP with protobuf, once an endpoint is set:
///
/// ```ini
/// OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318
/// ```
///
/// The endpoint and service name come from the application's environment, which includes `.env`
/// and the variables given to the builder. The exporter reads the other standard variables
/// itself from the process's environment, such as `OTEL_EXPORTER_OTLP_HEADERS`,
/// `OTEL_TRACES_SAMPLER`, and `OTEL_RESOURCE_ATTRIBUTES`.
/// [`Application::run`](crate::Application::run) loads `.env` into the process's environment, so
/// those variables may be set in `.env` too.
#[derive(Debug, Clone, PartialEq, Eq, Section)]
pub struct OpenTelemetry {
    /// The full URL to export traces to, or `None` to not export them.
    ///
    /// The URL comes from `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`. When that variable isn't set, it
    /// comes from `OTEL_EXPORTER_OTLP_ENDPOINT` with `/v1/traces` added. The field is `None` when
    /// `OTEL_SDK_DISABLED` is `true` or `OTEL_TRACES_EXPORTER` is `none`.
    #[env(with = traces_endpoint)]
    pub endpoint: Option<String>,
    /// The service name to export traces under, read from `OTEL_SERVICE_NAME`. `None` uses the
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
