//! The tracing targets of the framework's own spans, and trace propagation between services.

/// Carries the active HTTP request's span in request extensions so route matching updates the
/// request span directly even when global middleware enters spans of its own.
#[derive(Clone, Debug)]
pub struct RequestSpan(pub tracing::Span);

/// An HTTP method as OpenTelemetry's semantic conventions record it.
#[derive(Debug)]
pub struct HttpMethod<'a> {
    /// `http.request.method`: the method, or `_OTHER` for a non-standard one.
    pub attribute: &'static str,
    /// `http.request.method_original`: a non-standard method as the request sent it.
    pub original: Option<&'a str>,
    /// The method in the span's name: the method, or `HTTP` for a non-standard one.
    pub name: &'static str,
}

pub fn http_method(raw: &str) -> HttpMethod<'_> {
    let standard = match raw {
        "GET" => "GET",
        "HEAD" => "HEAD",
        "POST" => "POST",
        "PUT" => "PUT",
        "PATCH" => "PATCH",
        "DELETE" => "DELETE",
        "OPTIONS" => "OPTIONS",
        "CONNECT" => "CONNECT",
        "TRACE" => "TRACE",
        other => {
            return HttpMethod {
                attribute: "_OTHER",
                original: Some(other),
                name: "HTTP",
            };
        }
    };

    HttpMethod {
        attribute: standard,
        original: None,
        name: standard,
    }
}

/// End `span`'s OpenTelemetry span immediately, so cloned handles held by detached background
/// tasks don't extend its duration. No-op when `opentelemetry` is disabled.
pub fn end_now(span: &tracing::Span) {
    #[cfg(feature = "opentelemetry")]
    propagation::end_now(span);
    #[cfg(not(feature = "opentelemetry"))]
    let _ = span;
}

pub fn untraced() -> tracing::Span {
    let span = tracing::debug_span!(target: UNTRACED_TARGET, "untraced");
    #[cfg(feature = "opentelemetry")]
    propagation::suppress(&span);

    span
}

pub fn duration_ms(elapsed: std::time::Duration) -> f64 {
    (elapsed.as_secs_f64() * 1_000_000.0).round() / 1000.0
}

/// The variables that carry `span`'s trace to a child process, `TRACEPARENT` and `TRACESTATE`, as
/// OpenTelemetry's environment carriers name them. Without the `opentelemetry` feature, there are
/// none.
pub fn trace_env(span: &tracing::Span) -> Vec<(String, String)> {
    #[cfg(feature = "opentelemetry")]
    return propagation::job_trace(span)
        .into_iter()
        .map(|(name, value)| (name.to_ascii_uppercase(), value))
        .collect();
    #[cfg(not(feature = "opentelemetry"))]
    {
        let _ = span;
        Vec::new()
    }
}

/// Continue the trace that the process's `TRACEPARENT` and `TRACESTATE` variables name, such as a
/// scheduled command's, when no span is active, so `span` is the root of the process's work.
pub fn continue_from_env(span: &tracing::Span) {
    #[cfg(feature = "opentelemetry")]
    if tracing::Span::current().is_none() {
        let carrier: std::collections::HashMap<String, String> = ["traceparent", "tracestate"]
            .into_iter()
            .filter_map(|name| Some((name.to_owned(), std::env::var(name.to_ascii_uppercase()).ok()?)))
            .collect();
        propagation::continue_from(span, &carrier);
    }
    #[cfg(not(feature = "opentelemetry"))]
    let _ = span;
}

/// Mark `span` as failed, with the error's message as the reason its trace shows.
pub fn fail(span: &tracing::Span, error: &dyn std::fmt::Display) {
    span.record("otel.status_code", "error");
    #[cfg(feature = "opentelemetry")]
    tracing_opentelemetry::OpenTelemetrySpanExt::set_status(
        span,
        opentelemetry::trace::Status::error(error.to_string()),
    );
    #[cfg(not(feature = "opentelemetry"))]
    let _ = error;
}

pub const REQUEST_TARGET: &str = "laravel::request";

pub const TICK_TARGET: &str = "laravel::tick";

pub const COMMAND_TARGET: &str = "laravel::console";

pub const SCHEDULE_TARGET: &str = "laravel::schedule";

pub const QUEUE_TARGET: &str = "laravel::queue";

pub const WORKFLOW_TARGET: &str = "laravel::workflow";

pub const DB_TARGET: &str = "laravel::db";

pub const CACHE_TARGET: &str = "laravel::cache";

pub const REDIS_TARGET: &str = "laravel::redis";

pub const MAIL_TARGET: &str = "laravel::mail";

pub const SMS_TARGET: &str = "laravel::sms";

pub const UNTRACED_TARGET: &str = "laravel::untraced";

#[cfg(feature = "opentelemetry")]
#[doc(hidden)]
pub use self::propagation::{continue_from, continue_trace, job_trace, propagate, rename};

#[cfg(feature = "opentelemetry")]
mod propagation {
    use std::collections::HashMap;

    use http::{HeaderMap, HeaderName, HeaderValue};
    use opentelemetry::propagation::{Extractor, Injector, TextMapPropagator};
    use opentelemetry::trace::TraceContextExt;
    use opentelemetry_sdk::propagation::TraceContextPropagator;
    use tracing::Span;
    use tracing_opentelemetry::OpenTelemetrySpanExt;

    pub fn rename(span: &Span, name: String) {
        span.context().span().update_name(name);
    }

    pub fn end_now(span: &Span) {
        let context = span.context();
        let otel_span = context.span();
        if otel_span.is_recording() {
            otel_span.end();
        }
    }

    pub fn continue_trace(span: &Span, headers: &HeaderMap) {
        continue_from(span, &Headers(headers));
    }

    pub fn propagate(span: &Span, headers: &mut HeaderMap) {
        TraceContextPropagator::new().inject_context(&span.context(), &mut OutgoingHeaders(headers));
    }

    pub fn job_trace(span: &Span) -> HashMap<String, String> {
        let mut trace = HashMap::new();
        TraceContextPropagator::new().inject_context(&span.context(), &mut trace);
        trace.retain(|_, value| !value.is_empty());

        trace
    }

    pub(crate) fn suppress(span: &Span) {
        let _ = span.set_parent(opentelemetry::Context::new().with_telemetry_suppressed());
    }

    pub fn continue_from(span: &Span, carrier: &dyn Extractor) {
        let parent = TraceContextPropagator::new().extract(carrier);
        if parent.span().span_context().is_valid() {
            let _ = span.set_parent(parent);
        }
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
            // A trace without vendor state has an empty `tracestate`, so leave the header out...
            if value.is_empty() {
                return;
            }
            if let (Ok(name), Ok(value)) = (HeaderName::try_from(key), HeaderValue::try_from(value)) {
                self.0.insert(name, value);
            }
        }
    }
}
