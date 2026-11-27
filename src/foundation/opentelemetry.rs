use std::collections::HashMap;

use opentelemetry::KeyValue;
use opentelemetry::trace::TracerProvider;
use opentelemetry_otlp::{WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::trace::{Sampler, SdkTracerProvider};
use tracing::Level;
use tracing_subscriber::Layer;
use tracing_subscriber::filter::{FilterExt, filter_fn};

use super::logging::{BoxedLayer, LoggingError};
use crate::config::Config;

/// The provider for the exporter that the `OTEL_*` variables configure, if they
/// set an endpoint. Transport variables that the framework doesn't model itself,
/// such as `OTEL_EXPORTER_OTLP_TIMEOUT`, are read by the SDK from the process's
/// environment.
pub(super) fn exporter(config: &Config) -> Result<Option<SdkTracerProvider>, LoggingError> {
    let Some(endpoint) = &config.opentelemetry.endpoint else {
        return Ok(None);
    };

    let mut builder = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .with_endpoint(endpoint);
    if !config.opentelemetry.headers.is_empty() {
        let headers: HashMap<String, String> = config
            .opentelemetry
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        builder = builder.with_headers(headers);
    }
    let exporter = builder
        .build()
        .map_err(|error| LoggingError::OpenTelemetry(Box::new(error)))?;

    let mut provider = SdkTracerProvider::builder()
        .with_batch_exporter(exporter)
        .with_resource(service_resource(config));
    if let Some(sampler) = configured_sampler(config)? {
        provider = provider.with_sampler(sampler);
    }

    Ok(Some(provider.build()))
}

fn service_resource(config: &Config) -> Resource {
    let otel = &config.opentelemetry;
    let service_name = otel
        .service_name
        .as_deref()
        .filter(|name| !name.is_empty())
        .or_else(|| {
            otel.resource_attributes
                .get("service.name")
                .map(String::as_str)
                .filter(|name| !name.is_empty())
        })
        .unwrap_or(&config.app.name)
        .to_owned();

    let attrs = otel
        .resource_attributes
        .iter()
        .map(|(key, value)| KeyValue::new(key.clone(), value.clone()));

    Resource::builder()
        .with_attributes(attrs)
        .with_service_name(service_name)
        .build()
}

fn configured_sampler(config: &Config) -> Result<Option<Sampler>, LoggingError> {
    let Some(name) = config.opentelemetry.sampler.as_deref() else {
        return Ok(None);
    };
    let ratio = config.opentelemetry.sampler_arg.unwrap_or(1.0);
    if !(0.0..=1.0).contains(&ratio) {
        return Err(LoggingError::OpenTelemetry(
            format!("OTEL_TRACES_SAMPLER_ARG ({ratio}) must be a number from 0.0 to 1.0").into(),
        ));
    }

    let sampler = match name.to_ascii_lowercase().as_str() {
        "always_on" => Sampler::AlwaysOn,
        "always_off" => Sampler::AlwaysOff,
        "traceidratio" => Sampler::TraceIdRatioBased(ratio),
        "parentbased_always_on" => Sampler::ParentBased(Box::new(Sampler::AlwaysOn)),
        "parentbased_always_off" => Sampler::ParentBased(Box::new(Sampler::AlwaysOff)),
        "parentbased_traceidratio" => Sampler::ParentBased(Box::new(Sampler::TraceIdRatioBased(ratio))),
        other => {
            return Err(LoggingError::OpenTelemetry(
                format!(
                    "OTEL_TRACES_SAMPLER (`{other}`) isn't a supported sampler: \
                     always_on, always_off, traceidratio, parentbased_always_on, \
                     parentbased_always_off, or parentbased_traceidratio"
                )
                .into(),
            ));
        }
    };

    Ok(Some(sampler))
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
