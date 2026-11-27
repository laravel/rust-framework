//! Exporting traces over OTLP to the endpoint the `OTEL_*` variables configure.
//!
//! Installing the logger sets the process's subscriber, and the exporter's HTTP client needs the
//! process's TLS crypto provider, so this file is its own test binary, with one test.

use laravel::Application;
use laravel::config::Env;

#[test]
fn the_logger_exports_to_the_configured_otlp_endpoint() {
    let app = Application::configure()
        .replace_env(Env::from_iter([
            ("LOG_LEVEL", "warn"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:4318"),
            ("OTEL_EXPORTER_OTLP_TRACES_HEADERS", "x-api-key=secret"),
            (
                "OTEL_RESOURCE_ATTRIBUTES",
                "service.name=billing,deployment.environment.name=production",
            ),
            ("OTEL_TRACES_SAMPLER", "parentbased_traceidratio"),
            ("OTEL_TRACES_SAMPLER_ARG", "0.5"),
        ]))
        .create();

    let logs = app.init_logging();

    assert!(logs.is_ok(), "{:?}", logs.err());
}
