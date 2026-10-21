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
/// The endpoint and service name come from the application's environment,
/// including its `.env` and variables given to the builder. The exporter
/// reads the other standard variables itself, such as
/// `OTEL_EXPORTER_OTLP_HEADERS`, `OTEL_TRACES_SAMPLER` and
/// `OTEL_RESOURCE_ATTRIBUTES`, from the process's environment, which
/// [`Application::run`](crate::Application::run) loads `.env` into.
#[derive(Debug, Clone, PartialEq, Eq, Section)]
pub struct OpenTelemetry {
    /// The full URL to export traces to, or `None` to not export them:
    /// `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`, or else `OTEL_EXPORTER_OTLP_ENDPOINT`
    /// with `/v1/traces` added. It's `None` when `OTEL_SDK_DISABLED` is `true`
    /// or `OTEL_TRACES_EXPORTER` is `none`.
    #[env(with = traces_endpoint)]
    pub endpoint: Option<String>,
    /// The service name to export traces under. The application's
    /// [name](super::App::name) when it's `None`.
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
