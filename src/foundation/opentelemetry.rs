//! Exporting the framework's spans to OpenTelemetry, and carrying traces
//! across services in W3C `traceparent` and `tracestate` headers.

use http::{HeaderMap, HeaderName, HeaderValue};
use opentelemetry::propagation::{Extractor, Injector, TextMapPropagator};
use opentelemetry::trace::{TraceContextExt, TracerProvider};
use opentelemetry_otlp::WithExportConfig;
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::SdkTracerProvider;
use tracing::{Level, Span};
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::Layer;
use tracing_subscriber::filter::{FilterExt, filter_fn};

use super::logging::{BoxedLayer, LoggingError};
use crate::config::Config;

/// The provider for the exporter the `OTEL_*` variables configure, if they
/// export traces. The SDK reads the variables the framework doesn't decide
/// on itself, such as the headers and sampler, from the process's environment.
pub(super) fn exporter(config: &Config) -> Result<Option<SdkTracerProvider>, LoggingError> {
    let Some(endpoint) = &config.opentelemetry.endpoint else {
        return Ok(None);
    };

    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .with_endpoint(endpoint)
        .build()
        .map_err(|error| LoggingError::OpenTelemetry(error.to_string()))?;
    let service_name = config
        .opentelemetry
        .service_name
        .clone()
        .unwrap_or_else(|| config.app.name.clone());

    Ok(Some(
        SdkTracerProvider::builder()
            .with_batch_exporter(exporter)
            .with_resource(Resource::builder().with_service_name(service_name).build())
            .build(),
    ))
}

/// The layer that turns spans into OpenTelemetry spans: every span up to
/// `debug`, including the framework's query, cache and Redis spans, and the
/// events the log level lets through, as the events of their spans.
pub(super) fn layer(provider: &SdkTracerProvider, config: &Config) -> BoxedLayer {
    let spans = filter_fn(|metadata| metadata.is_span() && *metadata.level() <= Level::DEBUG);
    let events = config
        .logging
        .level
        .filter()
        .and(filter_fn(|metadata| metadata.is_event()));
    // The SDK logs its own failures with `tracing`; exporting those would loop...
    let not_the_sdk = filter_fn(|metadata| !metadata.target().starts_with("opentelemetry"));

    tracing_opentelemetry::layer()
        .with_tracer(provider.tracer("laravel"))
        .with_threads(false)
        .with_tracked_inactivity(false)
        .with_filter(spans.or(events).and(not_the_sdk))
        .boxed()
}

/// Shut down the provider, exporting the spans it hasn't sent yet.
pub(super) fn shut_down(provider: &SdkTracerProvider) {
    if let Err(error) = provider.shutdown() {
        tracing::warn!(target: "laravel::opentelemetry", %error, "Spans couldn't be exported before exiting");
    }
}

/// Rename a span that has started, as a request is once routing names its route.
pub(crate) fn rename(span: &Span, name: String) {
    span.context().span().update_name(name);
}

/// Continue the trace an incoming request's `traceparent` header names, if it has a valid one.
pub(crate) fn continue_trace(span: &Span, headers: &HeaderMap) {
    let parent = TraceContextPropagator::new().extract(&Headers(headers));
    if parent.span().span_context().is_valid() {
        let _ = span.set_parent(parent);
    }
}

/// Name the span's trace in an outgoing request's `traceparent` and `tracestate` headers,
/// when the span is exported.
pub(crate) fn propagate(span: &Span, headers: &mut HeaderMap) {
    TraceContextPropagator::new().inject_context(&span.context(), &mut OutgoingHeaders(headers));
}

struct Headers<'a>(&'a HeaderMap);

impl Extractor for Headers<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).and_then(|value| value.to_str().ok())
    }

    fn keys(&self) -> Vec<&str> {
        self.0.keys().map(HeaderName::as_str).collect()
    }
}

struct OutgoingHeaders<'a>(&'a mut HeaderMap);

impl Injector for OutgoingHeaders<'_> {
    fn set(&mut self, key: &str, value: String) {
        // A trace without vendor state has an empty `tracestate`, which is better left out...
        if value.is_empty() {
            return;
        }
        if let (Ok(name), Ok(value)) = (HeaderName::try_from(key), HeaderValue::try_from(value)) {
            self.0.insert(name, value);
        }
    }
}
