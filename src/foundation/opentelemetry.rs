use std::collections::HashMap;

use opentelemetry::KeyValue;
use opentelemetry::trace::TracerProvider;
use opentelemetry_otlp::{WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::resource::TelemetryResourceDetector;
use opentelemetry_sdk::trace::{Sampler, SdkTracerProvider};
use tracing::Level;
use tracing_subscriber::Layer;
use tracing_subscriber::filter::{FilterExt, filter_fn};

use super::logging::{BoxedLayer, LoggingError};
use crate::config::{self, Config};

/// The provider for the exporter that the `OTEL_*` variables configure, if they
/// set an endpoint. Transport variables that the framework doesn't model itself,
/// such as `OTEL_EXPORTER_OTLP_TIMEOUT`, are read by the SDK from the process's
/// environment.
pub(super) fn exporter(config: &Config) -> Result<Option<SdkTracerProvider>, LoggingError> {
    let otel = &config.opentelemetry;
    let Some(endpoint) = &otel.endpoint else {
        return Ok(None);
    };

    // The config holds decoded values, and `with_headers` decodes them again, so a value's `%`
    // stays literal only when it's encoded...
    let headers: HashMap<String, String> = otel
        .headers
        .iter()
        .map(|(name, value)| (name.clone(), value.replace('%', "%25")))
        .collect();
    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .with_endpoint(endpoint)
        .with_headers(headers)
        .build()
        .map_err(|error| LoggingError::OpenTelemetry(Box::new(error)))?;

    Ok(Some(
        SdkTracerProvider::builder()
            .with_batch_exporter(exporter)
            .with_resource(service_resource(config))
            .with_sampler(sampler(otel.sampler))
            .build(),
    ))
}

/// The service's resource, from the config alone, so the process's own `OTEL_*` variables can't
/// disagree with the application's environment.
fn service_resource(config: &Config) -> Resource {
    let otel = &config.opentelemetry;
    let service_name = otel
        .service_name
        .as_ref()
        .or_else(|| {
            otel.resource_attributes
                .get("service.name")
                .filter(|name| !name.is_empty())
        })
        .unwrap_or(&config.app.name)
        .clone();
    let attributes = otel
        .resource_attributes
        .iter()
        .map(|(key, value)| KeyValue::new(key.clone(), value.clone()));

    Resource::builder_empty()
        .with_detector(Box::new(TelemetryResourceDetector))
        .with_attributes(attributes)
        .with_service_name(service_name)
        .build()
}

fn sampler(sampler: config::opentelemetry::Sampler) -> Sampler {
    use config::opentelemetry::Sampler as Configured;

    match sampler {
        Configured::AlwaysOn => Sampler::AlwaysOn,
        Configured::AlwaysOff => Sampler::AlwaysOff,
        Configured::TraceIdRatio(ratio) => Sampler::TraceIdRatioBased(ratio),
        Configured::ParentBasedAlwaysOn => Sampler::ParentBased(Box::new(Sampler::AlwaysOn)),
        Configured::ParentBasedAlwaysOff => Sampler::ParentBased(Box::new(Sampler::AlwaysOff)),
        Configured::ParentBasedTraceIdRatio(ratio) => Sampler::ParentBased(Box::new(Sampler::TraceIdRatioBased(ratio))),
    }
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
