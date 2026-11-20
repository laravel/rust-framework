use opentelemetry::trace::TracerProvider;
use opentelemetry_otlp::WithExportConfig;
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::trace::SdkTracerProvider;
use tracing::Level;
use tracing_subscriber::Layer;
use tracing_subscriber::filter::{FilterExt, filter_fn};

use super::logging::{BoxedLayer, LoggingError};
use crate::config::Config;

/// The provider for the exporter that the `OTEL_*` variables configure, if they
/// set an endpoint. The SDK reads the variables that the framework doesn't handle
/// itself, such as the headers and sampler, from the process's environment.
pub(super) fn exporter(config: &Config) -> Result<Option<SdkTracerProvider>, LoggingError> {
    let Some(endpoint) = &config.opentelemetry.endpoint else {
        return Ok(None);
    };

    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .with_endpoint(endpoint)
        .build()
        .map_err(|error| LoggingError::OpenTelemetry(Box::new(error)))?;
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

pub(super) fn layer(provider: &SdkTracerProvider, config: &Config) -> BoxedLayer {
    let spans = filter_fn(|metadata| metadata.is_span() && *metadata.level() <= Level::DEBUG);
    let events = config
        .logging
        .level
        .filter()
        .and(filter_fn(|metadata| metadata.is_event()));
    // The SDK logs its own failures with `tracing`, so exporting those would loop...
    let not_the_sdk = filter_fn(|metadata| !metadata.target().starts_with("opentelemetry"));

    tracing_opentelemetry::layer()
        .with_tracer(provider.tracer("laravel"))
        .with_threads(false)
        .with_tracked_inactivity(false)
        .with_filter(spans.or(events).and(not_the_sdk))
        .boxed()
}

pub(super) fn shut_down(provider: &SdkTracerProvider) {
    if let Err(error) = provider.shutdown() {
        tracing::warn!(target: "laravel::opentelemetry", %error, "Spans couldn't be exported before exiting");
    }
}
