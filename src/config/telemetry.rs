//! Opt-in OpenTelemetry tracing configuration.

use std::fmt;
use std::str::FromStr;

use super::Env;

/// Request and command traces exported over OTLP HTTP/protobuf.
///
/// Tracing is disabled by default. The endpoint is the complete traces URL, including
/// `/v1/traces`. Exporter headers are omitted from debug output.
///
/// ```
/// use laravel::config::{Env, telemetry::Telemetry};
///
/// let config = Telemetry::from_env(&Env::from_iter([
///     ("OTEL_ENABLED", "true"),
///     ("OTEL_SERVICE_NAME", "storefront"),
/// ]));
/// assert!(config.enabled);
/// assert_eq!(config.service_name.as_deref(), Some("storefront"));
/// ```
#[derive(Clone)]
pub struct Telemetry {
    /// Whether the application's logger installs the OpenTelemetry layer.
    pub enabled: bool,
    /// Service identity, falling back to the application's name.
    pub service_name: Option<String>,
    /// Complete OTLP traces endpoint. Only HTTP and HTTPS are supported.
    pub endpoint: url::Url,
    /// Comma-separated, percent-encoded `key=value` exporter headers, such as authorization.
    pub headers: String,
    /// Fraction of new traces to sample, from zero to one. Incoming sampling decisions win.
    pub sample_ratio: f64,
    /// Methods reported verbatim in HTTP spans; others become `_OTHER` with the original recorded separately.
    /// Defaults to the standard methods, including `PATCH` and `QUERY`. The environment variable
    /// `OTEL_INSTRUMENTATION_HTTP_KNOWN_METHODS` replaces this list, rather than extending it.
    ///
    /// ```
    /// use laravel::config::{Env, telemetry::Telemetry};
    ///
    /// let config = Telemetry::from_env(&Env::from_iter([
    ///     ("OTEL_INSTRUMENTATION_HTTP_KNOWN_METHODS", "GET,POST,PURGE"),
    /// ]));
    /// assert_eq!(config.known_methods.len(), 3);
    /// ```
    pub known_methods: Vec<http::Method>,
    /// Transform HTTP paths before exporting `url.path`. Defaults to the concrete request path.
    /// Return `None` to omit the attribute. Routing, span names and ordinary logs are unaffected.
    ///
    /// ```
    /// use laravel::config::telemetry::Telemetry;
    ///
    /// let mut telemetry = Telemetry::default();
    /// telemetry.path_filter = |path| {
    ///     if path.starts_with("/reset-password/") {
    ///         Some("/reset-password/REDACTED".into())
    ///     } else {
    ///         Some(path.to_owned())
    ///     }
    /// };
    /// assert_eq!((telemetry.path_filter)("/reset-password/secret"), Some("/reset-password/REDACTED".into()));
    /// ```
    pub path_filter: fn(&str) -> Option<String>,
}

impl Default for Telemetry {
    fn default() -> Self {
        Self {
            enabled: false,
            service_name: None,
            endpoint: url::Url::parse("http://localhost:4318/v1/traces").expect("a valid OTLP endpoint"),
            headers: String::new(),
            sample_ratio: 1.0,
            known_methods: vec![
                http::Method::GET,
                http::Method::HEAD,
                http::Method::POST,
                http::Method::PUT,
                http::Method::DELETE,
                http::Method::CONNECT,
                http::Method::OPTIONS,
                http::Method::TRACE,
                http::Method::PATCH,
                http::Method::from_bytes(b"QUERY").expect("a valid HTTP method"),
            ],
            path_filter: |path| Some(path.to_owned()),
        }
    }
}

impl Telemetry {
    /// Read the section from the environment, over its defaults.
    ///
    /// Signal-specific endpoint and headers take precedence over generic OTLP settings.
    /// Only `http/protobuf` and `parentbased_traceidratio` are supported in this slice.
    pub fn from_env(env: &Env) -> Self {
        let default = Self::default();
        let endpoint = env.get("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT").unwrap_or_else(|| {
            env.get::<url::Url>("OTEL_EXPORTER_OTLP_ENDPOINT")
                .map(|url| {
                    let mut url = url;
                    url.set_path(&format!("{}/v1/traces", url.path().trim_end_matches('/')));
                    url
                })
                .unwrap_or(default.endpoint)
        });

        let _: Option<HttpProtobuf> = env
            .get("OTEL_EXPORTER_OTLP_TRACES_PROTOCOL")
            .or_else(|| env.get("OTEL_EXPORTER_OTLP_PROTOCOL"));
        let _: Option<ParentBasedRatio> = env.get("OTEL_TRACES_SAMPLER");

        Self {
            enabled: env.get("OTEL_ENABLED").unwrap_or(default.enabled),
            service_name: env.get("OTEL_SERVICE_NAME"),
            endpoint,
            headers: env
                .get("OTEL_EXPORTER_OTLP_TRACES_HEADERS")
                .or_else(|| env.get("OTEL_EXPORTER_OTLP_HEADERS"))
                .unwrap_or_default(),
            sample_ratio: env
                .get::<SampleRatio>("OTEL_TRACES_SAMPLER_ARG")
                .map_or(default.sample_ratio, |ratio| ratio.0),
            known_methods: env
                .get::<KnownMethods>("OTEL_INSTRUMENTATION_HTTP_KNOWN_METHODS")
                .map_or(default.known_methods, |methods| methods.0),
            path_filter: default.path_filter,
        }
    }
}

impl fmt::Debug for Telemetry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Telemetry")
            .field("enabled", &self.enabled)
            .field("service_name", &self.service_name)
            .field("sample_ratio", &self.sample_ratio)
            .finish_non_exhaustive()
    }
}

struct SampleRatio(f64);

struct KnownMethods(Vec<http::Method>);

impl FromStr for KnownMethods {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value
            .split(',')
            .map(|method| {
                method
                    .trim()
                    .parse()
                    .map_err(|_| "expected comma-separated HTTP methods")
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Self)
    }
}

impl FromStr for SampleRatio {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let ratio = value
            .parse::<f64>()
            .map_err(|_| "expected a sampling ratio from 0 to 1")?;
        if !(0.0..=1.0).contains(&ratio) {
            return Err("expected a sampling ratio from 0 to 1");
        }
        Ok(Self(ratio))
    }
}

struct HttpProtobuf;

impl FromStr for HttpProtobuf {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "http/protobuf" => Ok(Self),
            _ => Err("only http/protobuf is supported"),
        }
    }
}

struct ParentBasedRatio;

impl FromStr for ParentBasedRatio {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "parentbased_traceidratio" => Ok(Self),
            _ => Err("only parentbased_traceidratio is supported"),
        }
    }
}
