//! The tracing targets of the framework's own spans, and trace propagation between services.

pub(crate) fn untraced() -> tracing::Span {
    let span = tracing::debug_span!(target: UNTRACED_TARGET, "untraced");
    #[cfg(feature = "opentelemetry")]
    propagation::suppress(&span);

    span
}

pub(crate) fn duration_ms(elapsed: std::time::Duration) -> f64 {
    (elapsed.as_secs_f64() * 1_000_000.0).round() / 1000.0
}

pub(crate) const REQUEST_TARGET: &str = "laravel::request";

pub(crate) const TICK_TARGET: &str = "laravel::tick";

pub(crate) const COMMAND_TARGET: &str = "laravel::console";

pub(crate) const SCHEDULE_TARGET: &str = "laravel::schedule";

pub(crate) const DB_TARGET: &str = "laravel::db";

pub(crate) const CACHE_TARGET: &str = "laravel::cache";

pub(crate) const REDIS_TARGET: &str = "laravel::redis";

pub(crate) const MAIL_TARGET: &str = "laravel::mail";

pub(crate) const SMS_TARGET: &str = "laravel::sms";

pub(crate) const UNTRACED_TARGET: &str = "laravel::untraced";

#[cfg(feature = "opentelemetry")]
pub(crate) use self::propagation::{continue_from, continue_trace, job_trace, propagate, rename};

#[cfg(feature = "opentelemetry")]
mod propagation {
    use std::collections::HashMap;

    use http::{HeaderMap, HeaderName, HeaderValue};
    use opentelemetry::propagation::{Extractor, Injector, TextMapPropagator};
    use opentelemetry::trace::TraceContextExt;
    use opentelemetry_sdk::propagation::TraceContextPropagator;
    use tracing::Span;
    use tracing_opentelemetry::OpenTelemetrySpanExt;

    pub(crate) fn rename(span: &Span, name: String) {
        span.context().span().update_name(name);
    }

    pub(crate) fn continue_trace(span: &Span, headers: &HeaderMap) {
        continue_from(span, &Headers(headers));
    }

    pub(crate) fn propagate(span: &Span, headers: &mut HeaderMap) {
        TraceContextPropagator::new().inject_context(&span.context(), &mut OutgoingHeaders(headers));
    }

    pub(crate) fn job_trace(span: &Span) -> HashMap<String, String> {
        let mut trace = HashMap::new();
        TraceContextPropagator::new().inject_context(&span.context(), &mut trace);
        trace.retain(|_, value| !value.is_empty());

        trace
    }

    pub(crate) fn suppress(span: &Span) {
        let _ = span.set_parent(opentelemetry::Context::new().with_telemetry_suppressed());
    }

    pub(crate) fn continue_from(span: &Span, carrier: &dyn Extractor) {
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
