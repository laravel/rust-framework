//! The `opentelemetry` configuration section. Needs the `opentelemetry` feature.
//!
//! # Spans
//!
//! With the `opentelemetry` feature, Laravel exports these spans and follows OpenTelemetry's
//! semantic conventions for their attributes:
//!
//! | Span | Name | Attributes |
//! | --- | --- | --- |
//! | Each request | The method and route, or the method alone when no route matches. A non-standard method, such as `PURGE`, is named `HTTP` | `http.request.method`, `http.request.method_original` for non-standard methods, `http.route`, `url.path`, `url.scheme`, and `http.response.status_code`. A `5xx` response marks the span as failed |
//! | Each outgoing request, including its retries | The method, or `HTTP` for a non-standard method | `http.request.method`, `http.request.method_original` for non-standard methods, `http.request.resend_count` on retries, `url.full` without its query or credentials, `server.address`, `server.port`, and `http.response.status_code`. A `4xx` or `5xx` response, or no response, marks the span as failed |
//! | Each console command, except long-running ones such as `serve`, `schedule:work`, and `queue:work` | The command's name | `process.exit.code`. A nonzero exit code marks the span as failed |
//! | Each attempt of a queued job | The job's name | `messaging.system`, `messaging.operation.type`, `messaging.destination.name` for the queue, and `messaging.message.id` for the job's ID. `messaging.system` is `aws_sqs` on SQS and Laravel Cloud, and the connection's driver otherwise. A failed attempt marks the span as failed |
//! | Each scheduled task | The task's description | A failed task marks the span as failed |
//! | Each tick | The tick's name | A failed tick marks the span as failed |
//! | Each background task started with `task::background` | `background` | A failed background task marks the span as failed |
//! | Each advance of a workflow run | `workflow` and the workflow's name | `workflow.name` and `workflow.run`. A failed run marks the span as failed |
//! | Each attempt of a workflow step | `step` and the step's name | `workflow.name`, `workflow.run`, `workflow.step`, and `workflow.attempt`. A failed attempt marks the span as failed |
//! | Each database query | The SQL operation and table, such as `SELECT orders`, or the operation alone when no table applies | `db.system.name`, `db.operation.name`, `db.collection.name` when a table applies, and `db.query.text`, with placeholders rather than bound values. A failed query marks the span as failed |
//! | Each cache operation | `cache.get`, `cache.put`, `cache.remove`, `cache.increment`, or `cache.flush` | `cache.store`, `cache.key`, and `cache.hit` for a read. A failed operation marks the span as failed |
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

use std::collections::BTreeMap;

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
/// The endpoint, headers, service name, resource attributes, and sampler come from the
/// application's environment, which includes `.env` and any variables given to the builder. The
/// exporter reads its remaining transport variables, such as `OTEL_EXPORTER_OTLP_TIMEOUT`,
/// directly from the process's environment.
#[derive(Debug, Clone, PartialEq, Section)]
pub struct OpenTelemetry {
    /// The full URL to export traces to, or `None` to not export them.
    ///
    /// The URL comes from `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`. When that variable isn't set, it
    /// comes from `OTEL_EXPORTER_OTLP_ENDPOINT` with `/v1/traces` added. The field is `None` when
    /// `OTEL_SDK_DISABLED` is `true` or `OTEL_TRACES_EXPORTER` is `none`.
    #[env(with = traces_endpoint)]
    pub endpoint: Option<String>,
    /// HTTP headers sent with every trace export, merged from `OTEL_EXPORTER_OTLP_HEADERS` and
    /// `OTEL_EXPORTER_OTLP_TRACES_HEADERS` (for example, `x-api-key=secret,x-team=storefront`).
    #[env(with = traces_headers, default = BTreeMap::new())]
    pub headers: BTreeMap<String, String>,
    /// The service name to export traces under, read from `OTEL_SERVICE_NAME`. When `None`,
    /// Laravel uses `service.name` from [`resource_attributes`](Self::resource_attributes), or
    /// the application's [name](super::app::App::name) if that is also unset.
    #[env("OTEL_SERVICE_NAME")]
    pub service_name: Option<String>,
    /// Additional service attributes describing the service, read from
    /// `OTEL_RESOURCE_ATTRIBUTES` (for example, `deployment.environment.name=production`).
    #[env(with = resource_attributes, default = BTreeMap::new())]
    pub resource_attributes: BTreeMap<String, String>,
    /// The trace sampling strategy, read from `OTEL_TRACES_SAMPLER`: `always_on`, `always_off`,
    /// `traceidratio`, `parentbased_always_on`, `parentbased_always_off`, or
    /// `parentbased_traceidratio`. When `None`, the SDK's default applies.
    #[env("OTEL_TRACES_SAMPLER")]
    pub sampler: Option<String>,
    /// The fraction of traces kept by `traceidratio` samplers (from `0.0` to `1.0`), read from
    /// `OTEL_TRACES_SAMPLER_ARG`.
    #[env("OTEL_TRACES_SAMPLER_ARG")]
    pub sampler_arg: Option<f64>,
}

fn traces_endpoint(env: &Env) -> Option<String> {
    let disabled = env.get("OTEL_SDK_DISABLED").unwrap_or(false)
        || env
            .get::<String>("OTEL_TRACES_EXPORTER")
            .is_some_and(|exporter| exporter.eq_ignore_ascii_case("none"));
    if disabled {
        return None;
    }

    env.get("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT").or_else(|| {
        env.get::<String>("OTEL_EXPORTER_OTLP_ENDPOINT")
            .map(|base| format!("{}/v1/traces", base.trim_end_matches('/')))
    })
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "`#[env(with = ..)]` takes a function that returns an `Option`"
)]
fn traces_headers(env: &Env) -> Option<BTreeMap<String, String>> {
    let mut headers = BTreeMap::new();
    for variable in ["OTEL_EXPORTER_OTLP_HEADERS", "OTEL_EXPORTER_OTLP_TRACES_HEADERS"] {
        if let Some(raw) = env.get::<String>(variable) {
            headers.extend(parse_key_values(&raw));
        }
    }

    Some(headers)
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "`#[env(with = ..)]` takes a function that returns an `Option`"
)]
fn resource_attributes(env: &Env) -> Option<BTreeMap<String, String>> {
    let attrs = env
        .get::<String>("OTEL_RESOURCE_ATTRIBUTES")
        .map(|raw| parse_key_values(&raw))
        .unwrap_or_default();

    Some(attrs)
}

/// Parses OpenTelemetry comma-separated `key=value` lists with percent-encoded values.
fn parse_key_values(raw: &str) -> BTreeMap<String, String> {
    let mut pairs = BTreeMap::new();
    for pair in raw.split(',') {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let decoded = percent_decode(value.trim());
        pairs.insert(key.to_owned(), decoded);
    }

    pairs
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[index + 1]), hex(bytes[index + 2]))
        {
            out.push((hi << 4) | lo);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }

    String::from_utf8_lossy(&out).into_owned()
}

const fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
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
        assert_eq!(endpoint(&[base, ("OTEL_TRACES_EXPORTER", "NONE")]), None);
        assert!(endpoint(&[base, ("OTEL_TRACES_EXPORTER", "otlp")]).is_some());
    }

    #[test]
    fn headers_resource_attributes_and_sampler_are_read_from_env() {
        let cfg = OpenTelemetry::from_env(&Env::from_iter([
            ("OTEL_EXPORTER_OTLP_HEADERS", "x-api-key=base,x-team=core%20infra"),
            ("OTEL_EXPORTER_OTLP_TRACES_HEADERS", "x-api-key=override"),
            (
                "OTEL_RESOURCE_ATTRIBUTES",
                "service.name=billing,deployment.environment.name=production",
            ),
            ("OTEL_TRACES_SAMPLER", "parentbased_traceidratio"),
            ("OTEL_TRACES_SAMPLER_ARG", "0.25"),
        ]));

        assert_eq!(cfg.headers.get("x-api-key").map(String::as_str), Some("override"));
        assert_eq!(cfg.headers.get("x-team").map(String::as_str), Some("core infra"));
        assert_eq!(
            cfg.resource_attributes.get("service.name").map(String::as_str),
            Some("billing")
        );
        assert_eq!(
            cfg.resource_attributes
                .get("deployment.environment.name")
                .map(String::as_str),
            Some("production")
        );
        assert_eq!(cfg.sampler.as_deref(), Some("parentbased_traceidratio"));
        assert_eq!(cfg.sampler_arg, Some(0.25));
    }
}
