//! The HTTP kernel: what wraps every request.

use std::any::Any;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use axum::extract::DefaultBodyLimit;
use axum::middleware::Next;
use axum::response::Html;
use axum::response::{IntoResponse, Response};
use http::{HeaderValue, Method, StatusCode, header};
use tower_http::catch_panic::CatchPanicLayer;
use tracing::Instrument;

use crate::context::{Context, InContext, RequestState, Shared};
use crate::exceptions::{RecordReports, ResponseBoundary};
use crate::http::RequestId;
use crate::http::middleware::TrustProxies;
use crate::http::request::root;
use crate::http::request_id;
use crate::session::Flash;

/// What the kernel gives every request.
pub(super) struct Kernel {
    pub(super) app: Arc<Shared>,
    pub(super) proxies: TrustProxies,
    /// The path health checks are answered at, if any.
    pub(super) health: Option<String>,
}

/// Wrap the router in the kernel, from the inside out: requests get the
/// application's services, panics become errors, errors are rendered, and
/// every request first has its proxies checked, then gets the
/// application's context and a log line.
pub(super) fn wrap(router: axum::Router, kernel: Kernel, boundary: ResponseBoundary) -> axum::Router {
    let kernel = Arc::new(kernel);
    let app = Arc::clone(&kernel.app);

    router
        .layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: Next| with_services(request, next, Arc::clone(&app)),
        ))
        .layer(CatchPanicLayer::custom(panic_response))
        // Enforce LimitBody and LimitUploads for framework input and Axum extractors, not Axum's default limit...
        .layer(DefaultBodyLimit::disable())
        .layer(boundary)
        .layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: Next| handle(request, next, Arc::clone(&kernel)),
        ))
}

/// Give the request the application's services, booting it first if needed.
async fn with_services(mut request: axum::extract::Request, next: Next, app: Arc<Shared>) -> Response {
    match app.boot.run().await {
        Ok(()) => {
            request.extensions_mut().insert(app.services.clone());
            next.run(request).await
        }
        Err(error) => error.into_response(),
    }
}

async fn handle(mut request: axum::extract::Request, next: Next, kernel: Arc<Kernel>) -> Response {
    kernel.proxies.apply(&mut request);
    trim_trailing_slashes(&mut request, &kernel.app.config).await;
    request.extensions_mut().insert(Arc::clone(&kernel.app.config));
    request.extensions_mut().insert(kernel.app.encrypter.clone());

    let started = Instant::now();
    let method = request.method().clone();
    let path = request.uri().path().to_owned();

    let id = RequestId::of(request.headers());
    request.extensions_mut().insert(id.clone());

    // Answer GET and HEAD probes before middleware so TrustHosts cannot reject probes by IP address...
    let is_health_check =
        (method == Method::GET || method == Method::HEAD) && kernel.health.as_deref() == Some(path.as_str());

    // Attach request fields to every log event, including the route once routing records it...
    let span = if is_health_check {
        tracing::info_span!(target: "laravel::health", parent: None, "request", id = %id, method = %method, path = %path)
    } else {
        tracing::info_span!(
            target: "laravel::request",
            parent: None,
            "request",
            id = %id,
            method = %method,
            path = %path,
            route = tracing::field::Empty,
        )
    };

    #[cfg(feature = "otel")]
    let span = if kernel.app.config.telemetry.enabled && !is_health_check {
        use tracing_opentelemetry::OpenTelemetrySpanExt;

        let known = kernel.app.config.telemetry.known_methods.contains(&method);
        let name = if known { method.as_str() } else { "HTTP" };

        // Keep logging fields separate from the HTTP attributes selected for export...
        let server = tracing::info_span!(
            target: "laravel::telemetry",
            parent: &span,
            "http.server",
            otel.name = name,
            otel.kind = "server",
            route = tracing::field::Empty,
        );
        server.set_attribute(
            "http.request.method",
            if known { method.as_str() } else { "_OTHER" }.to_owned(),
        );
        if !known {
            server.set_attribute("http.request.method_original", method.to_string());
        }
        server.set_attribute(
            "url.scheme",
            crate::http::request::scheme(request.headers(), request.uri()),
        );
        let version = match request.version() {
            http::Version::HTTP_09 => Some("0.9"),
            http::Version::HTTP_10 => Some("1.0"),
            http::Version::HTTP_11 => Some("1.1"),
            http::Version::HTTP_2 => Some("2"),
            http::Version::HTTP_3 => Some("3"),
            _ => None,
        };
        if let Some(version) = version {
            server.set_attribute("network.protocol.version", version);
        }
        if let Some(path) = (kernel.app.config.telemetry.path_filter)(&path) {
            server.set_attribute("url.path", path);
        }
        crate::telemetry::parent(&server, request.headers());
        request.extensions_mut().insert(RequestSpan {
            span: server.clone(),
            method: name.to_owned(),
        });
        server
    } else {
        span
    };

    let root = root(request.headers(), request.uri());
    if let Some(RecordRoot(recorded)) = request.extensions().get::<RecordRoot>() {
        let _ = recorded.set(root.clone());
    }

    let referer = request
        .headers()
        .get(header::REFERER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let state =
        RequestState::new(root, referer).recording_reports(request.extensions().get::<RecordReports>().cloned());
    let context = Context::new(Arc::clone(&kernel.app), Some(state));

    let mut response = if is_health_check {
        health(&kernel.app).instrument(span.clone()).await
    } else {
        // Cancel request work at the deadline even though connection tasks can outlive the server...
        let cut_off = context.cutting_off();
        let handled = context.clone().scope(next.run(request)).instrument(span.clone());

        tokio::select! {
            response = handled => response,
            () = cut_off => (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::CONNECTION, "close")],
                "The server stopped before the request finished.",
            )
                .into_response(),
        }
    };

    if let Ok(value) = HeaderValue::try_from(id.as_str()) {
        response.headers_mut().entry(request_id::HEADER).or_insert(value);
    }

    let _entered = span.enter();

    if response.extensions_mut().remove::<Flash>().is_some() {
        tracing::warn!(
            target: "laravel::request",
            "data flashed with a redirect was dropped, since the route has no session; \
             flash data needs the `web` middleware group"
        );
    }

    let status = response.status().as_u16();
    #[cfg(feature = "otel")]
    crate::telemetry::response(&span, status);
    let elapsed = started.elapsed();
    let duration_ms = (elapsed.as_secs_f64() * 1_000_000.0).round() / 1000.0;

    // Frequent health probes should not drown out other request logs...
    if is_health_check {
        tracing::debug!(target: "laravel::request", status, duration_ms, "{method} {path} {status} {elapsed:.1?}");
    } else {
        tracing::info!(target: "laravel::request", status, duration_ms, "{method} {path} {status} {elapsed:.1?}");
    }

    response.map(|body| InContext::wrap(body, context, span.clone()))
}

#[cfg(feature = "otel")]
#[derive(Clone)]
pub(crate) struct RequestSpan {
    pub(crate) span: tracing::Span,
    pub(crate) method: String,
}

/// Marks a test request, whose scheme and host, as the application sees
/// them behind trusted proxies, are kept for the test client's redirect assertions.
#[derive(Debug, Clone, Default)]
pub(crate) struct RecordRoot(pub(crate) Arc<OnceLock<String>>);

/// Route `/users/` as `/users`, and everything after
/// routing sees the path without the slash. A directory in `public/` keeps
/// its slash: the file server sends `/docs` to `/docs/`, to serve its
/// `index.html`, so trimming it would go round in circles.
async fn trim_trailing_slashes(request: &mut axum::extract::Request, config: &crate::config::Config) {
    let path = request.uri().path();
    if path.len() <= 1 || !path.ends_with('/') {
        return;
    }

    let trimmed = path.trim_end_matches('/');
    let trimmed = if trimmed.is_empty() { "/" } else { trimmed };

    let decoded = percent_encoding::percent_decode_str(path).decode_utf8_lossy();
    let in_public = config.app.public_path(decoded.trim_start_matches('/'));
    if !decoded.contains("..")
        && tokio::fs::metadata(&in_public)
            .await
            .is_ok_and(|metadata| metadata.is_dir())
    {
        return;
    }

    let path_and_query = request
        .uri()
        .query()
        .map_or_else(|| trimmed.to_owned(), |query| format!("{trimmed}?{query}"));
    let mut parts = request.uri().clone().into_parts();
    if let Ok(path_and_query) = path_and_query.parse() {
        parts.path_and_query = Some(path_and_query);
        if let Ok(uri) = http::Uri::from_parts(parts) {
            *request.uri_mut() = uri;
        }
    }
}

/// A health check's answer: up once the application has booted.
async fn health(app: &Shared) -> Response {
    match app.boot.run().await {
        Ok(()) => Html(HEALTHY).into_response(),
        Err(error) => {
            tracing::error!(target: "laravel::request", %error, "the health check failed: the application can't boot");
            (StatusCode::SERVICE_UNAVAILABLE, Html(UNHEALTHY)).into_response()
        }
    }
}

/// A blank page, fading from Tailwind's `emerald-300` to white: the title
/// says the application is up, for anyone who opens it in a browser.
const HEALTHY: &str = r#"<!DOCTYPE html><html lang="en"><head><meta charset="utf-8"><title>Application up</title>
<style>html{min-height:100%;background:linear-gradient(oklch(84.5% 0.143 164.978),#fff)}</style></head><body></body></html>"#;

/// The same page, fading from Tailwind's `red-400`.
const UNHEALTHY: &str = r#"<!DOCTYPE html><html lang="en"><head><meta charset="utf-8"><title>Application down</title>
<style>html{min-height:100%;background:linear-gradient(oklch(70.4% 0.191 22.216),#fff)}</style></head><body></body></html>"#;

/// A panic outside every route's error boundary, such as in a global
/// middleware.
#[expect(
    clippy::needless_pass_by_value,
    reason = "`CatchPanicLayer` hands over the panic by value"
)]
fn panic_response(panic: Box<dyn Any + Send + 'static>) -> Response {
    crate::exceptions::panic::into_error(&*panic).into_response()
}
