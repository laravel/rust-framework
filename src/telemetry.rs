//! The trace exporter and operation boundaries owned by the framework.

use std::time::Duration;

use http::HeaderMap;
use opentelemetry::propagation::TextMapPropagator;
use opentelemetry::trace::{TraceContextExt, TracerProvider};
use opentelemetry_http::{HeaderExtractor, HttpClient};
use opentelemetry_otlp::{Protocol, WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::{BatchConfigBuilder, BatchSpanProcessor, Sampler, SdkTracerProvider};
use tracing::Span;
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::{Layer, Registry};

use crate::config::Config;
use crate::foundation::LoggingError;

pub(crate) const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

pub(crate) fn layer(
    config: &Config,
) -> Result<(impl Layer<Registry> + Send + Sync + 'static, SdkTracerProvider), LoggingError> {
    let telemetry = &config.telemetry;
    if !matches!(telemetry.endpoint.scheme(), "http" | "https") || !(0.0..=1.0).contains(&telemetry.sample_ratio) {
        return Err(LoggingError::Telemetry("invalid endpoint or sampling ratio"));
    }

    let headers = telemetry
        .headers
        .split(',')
        .filter(|header| !header.trim().is_empty())
        .map(|header| {
            let (key, value) = header
                .trim()
                .split_once('=')
                .ok_or(LoggingError::Telemetry("invalid exporter headers"))?;
            let value = percent_encoding::percent_decode_str(value.trim())
                .decode_utf8()
                .map_err(|_| LoggingError::Telemetry("invalid exporter headers"))?;
            let key = http::header::HeaderName::from_bytes(key.trim().as_bytes())
                .map_err(|_| LoggingError::Telemetry("invalid exporter headers"))?;
            let mut value =
                http::HeaderValue::from_str(&value).map_err(|_| LoggingError::Telemetry("invalid exporter headers"))?;
            value.set_sensitive(true);
            Ok((key, value))
        })
        .collect::<Result<HeaderMap, LoggingError>>()?;

    // A blocking client keeps batch export independent of the application's runtime and Cargo feature unification...
    let client = std::thread::spawn(|| {
        reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(2))
            .redirect(reqwest::redirect::Policy::none())
            .build()
    })
    .join()
    .map_err(|_| LoggingError::Telemetry("could not initialize the OTLP client"))?
    .map_err(|_| LoggingError::Telemetry("could not initialize the OTLP client"))?;

    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .with_http_client(ExporterClient { client, headers })
        .with_protocol(Protocol::HttpBinary)
        .with_endpoint(telemetry.endpoint.as_str())
        .with_timeout(Duration::from_secs(2))
        .build()
        .map_err(|_| LoggingError::Telemetry("could not initialize the OTLP exporter"))?;
    let processor = BatchSpanProcessor::builder(exporter)
        .with_batch_config(
            BatchConfigBuilder::default()
                .with_max_queue_size(2048)
                .with_max_export_batch_size(512)
                .with_scheduled_delay(Duration::from_secs(5))
                .build(),
        )
        .build();
    let provider = SdkTracerProvider::builder()
        .with_span_processor(processor)
        .with_sampler(Sampler::ParentBased(Box::new(Sampler::TraceIdRatioBased(
            telemetry.sample_ratio,
        ))))
        .with_resource(
            Resource::builder_empty()
                .with_service_name(telemetry.service_name.as_deref().unwrap_or(&config.app.name).to_owned())
                .build(),
        )
        .build();

    // Log events stay in the logging channels; health probes and exporter internals are not traces...
    let layer = tracing_opentelemetry::layer()
        .with_tracer(provider.tracer("laravel-omega"))
        .with_filter(filter_fn(|metadata| {
            metadata.is_span()
                && metadata.target() != "laravel::health"
                && metadata.target() != "laravel::request"
                && !metadata.target().starts_with("opentelemetry")
                && !metadata.target().starts_with("reqwest")
                && !metadata.target().starts_with("hyper")
        }));

    Ok((layer, provider))
}

pub(crate) fn parent(span: &Span, headers: &HeaderMap) {
    let context =
        TraceContextPropagator::new().extract_with_context(&opentelemetry::Context::new(), &HeaderExtractor(headers));
    let _ = span.set_parent(context);
}

pub(crate) fn route(span: &Span, method: &http::Method, route: &str) {
    span.set_attribute("http.route", route.to_owned());
    span.context().span().update_name(format!("{method} {route}"));
}

pub(crate) fn response(span: &Span, status: u16) {
    span.set_attribute("http.response.status_code", i64::from(status));
    if status >= 500 {
        failure(span, &status.to_string());
    }
}

pub(crate) fn failure(span: &Span, kind: &str) {
    span.set_attribute("error.type", kind.to_owned());
    span.set_status(opentelemetry::trace::Status::error(""));
}

pub(crate) fn end(span: &Span) {
    // End the operation even when a spawned task retains a tracing span handle...
    span.context().span().end();
}

#[cfg(feature = "database")]
pub(crate) fn query(driver: &str, connection: &str, sql: &str) -> Span {
    let system = match driver {
        "SQLite" => "sqlite",
        "PostgreSQL" => "postgresql",
        "MySQL" => "mysql",
        _ => "other_sql",
    };
    // Only recognized verbs become attributes; SQL may contain literals, comments or credentials...
    let first = sql.split_whitespace().next().unwrap_or_default();
    let operation = [
        "SELECT", "INSERT", "UPDATE", "DELETE", "CREATE", "ALTER", "DROP", "TRUNCATE",
    ]
    .into_iter()
    .find(|operation| first.eq_ignore_ascii_case(operation));
    let span = tracing::debug_span!(
        target: "laravel::db",
        "database.query",
        otel.name = operation.unwrap_or("database.query"),
        otel.kind = "client",
        "db.system.name" = system,
        "db.connection.name" = connection,
    );
    if let Some(operation) = operation {
        span.set_attribute("db.operation.name", operation);
    }
    span
}

pub(crate) async fn command(name: &str, future: impl Future<Output = crate::Result<u8>>) -> crate::Result<u8> {
    use futures_util::FutureExt;
    use tracing::Instrument;

    if matches!(name, "serve" | "schedule:work") {
        return future.await;
    }

    let span = tracing::info_span!(
        target: "laravel::console",
        parent: None,
        "command",
        otel.name = %format!("command: {name}"),
        otel.kind = "internal",
        "command.name" = name,
    );
    let result = std::panic::AssertUnwindSafe(future)
        .catch_unwind()
        .instrument(span.clone())
        .await
        .unwrap_or_else(|panic| Err(crate::exceptions::panic::into_error(&*panic)));
    let code = match &result {
        Ok(code) => *code,
        Err(error) if matches!(error.downcast_ref(), Some(crate::console::PromptError::Cancelled)) => 130,
        Err(_) => 1,
    };
    span.set_attribute("command.exit_code", i64::from(code));
    if code != 0 {
        span.set_status(opentelemetry::trace::Status::error(""));
    }
    end(&span);
    result
}

#[derive(Debug)]
struct ExporterClient {
    client: reqwest::blocking::Client,
    headers: HeaderMap,
}

#[async_trait::async_trait]
impl HttpClient for ExporterClient {
    async fn send_bytes(
        &self,
        mut request: http::Request<bytes::Bytes>,
    ) -> Result<http::Response<bytes::Bytes>, opentelemetry_http::HttpError> {
        // The SDK merges process headers; final typed configuration must win, including removing credentials...
        *request.headers_mut() = self.headers.clone();
        request.headers_mut().insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("application/x-protobuf"),
        );
        self.client.send_bytes(request).await
    }
}
