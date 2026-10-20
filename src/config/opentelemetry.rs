//! The `opentelemetry` configuration section.

use super::{Env, Section};

/// Exporting traces to OpenTelemetry, read from the environment by [`OpenTelemetry::from_env`].
///
/// Laravel Omega exports traces over OTLP, as HTTP with protobuf, once an endpoint is set:
///
/// ```ini
/// OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318
/// ```
///
/// The exporter reads the other standard variables itself, such as
/// `OTEL_EXPORTER_OTLP_HEADERS`, `OTEL_TRACES_SAMPLER` and
/// `OTEL_RESOURCE_ATTRIBUTES`, from the process's environment, which
/// [`Application::run`](crate::Application::run) loads `.env` into.
#[derive(Debug, Clone, PartialEq, Eq, Section)]
pub struct OpenTelemetry {
    /// Whether to export traces. It's `true` once `OTEL_EXPORTER_OTLP_ENDPOINT`
    /// or `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` is set, unless
    /// `OTEL_SDK_DISABLED` is `true` or `OTEL_TRACES_EXPORTER` is `none`.
    #[env(with = exports_traces)]
    pub enabled: bool,
    /// The service name to export traces under. The application's
    /// [name](super::App::name) when it's `None`.
    #[env("OTEL_SERVICE_NAME")]
    pub service_name: Option<String>,
}

fn exports_traces(env: &Env) -> Option<bool> {
    env.get::<String>("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT")
        .or_else(|| env.get("OTEL_EXPORTER_OTLP_ENDPOINT"))?;
    let disabled = env.get("OTEL_SDK_DISABLED").unwrap_or(false)
        || env
            .get::<String>("OTEL_TRACES_EXPORTER")
            .is_some_and(|exporter| exporter == "none");

    Some(!disabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traces_are_exported_once_an_endpoint_is_set_unless_they_are_disabled() {
        let enabled = |vars: &[(&str, &str)]| OpenTelemetry::from_env(&Env::from_iter(vars.iter().copied())).enabled;
        let endpoint = ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://localhost:4318");

        assert!(!enabled(&[]));
        assert!(enabled(&[endpoint]));
        assert!(enabled(&[(
            "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
            "https://o1.ingest.sentry.io/api/2/integration/otlp/v1/traces"
        )]));
        assert!(!enabled(&[endpoint, ("OTEL_SDK_DISABLED", "true")]));
        assert!(!enabled(&[endpoint, ("OTEL_TRACES_EXPORTER", "none")]));
        assert!(enabled(&[endpoint, ("OTEL_TRACES_EXPORTER", "otlp")]));
    }
}
