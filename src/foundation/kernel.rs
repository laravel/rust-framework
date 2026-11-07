use std::sync::{Arc, OnceLock};
use std::time::Instant;

use axum::extract::DefaultBodyLimit;
use axum::middleware::Next;
use axum::response::Html;
use axum::response::{IntoResponse, Response};
use http::{HeaderValue, Method, StatusCode, header};
use tracing::Instrument;

use super::logging::REQUEST_TARGET;
use crate::context::{App, Context, InContext, RequestState};
use crate::exceptions::{RecordReports, ResponseBoundary};
use crate::http::RequestId;
use crate::http::middleware::TrustProxies;
use crate::http::request::root;
use crate::http::request_id;
use crate::session::Flash;

pub(super) struct Kernel {
    pub(super) app: Arc<App>,
    pub(super) proxies: TrustProxies,
    pub(super) health: Option<String>,
    pub(super) ready: Option<String>,
}

pub(super) fn wrap(router: axum::Router, kernel: Kernel, boundary: ResponseBoundary) -> axum::Router {
    let kernel = Arc::new(kernel);
    let app = Arc::clone(&kernel.app);

    router
        .layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: Next| with_services(request, next, Arc::clone(&app)),
        ))
        // Enforce LimitBody and LimitUploads for framework input and Axum extractors, not Axum's default limit...
        .layer(DefaultBodyLimit::disable())
        .layer(boundary)
        .layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: Next| handle(request, next, Arc::clone(&kernel)),
        ))
}

async fn with_services(mut request: axum::extract::Request, next: Next, app: Arc<App>) -> Response {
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
    request.extensions_mut().insert(crate::auth::AuthCache::default());

    let started = Instant::now();
    let method = request.method().clone();
    let path = request.uri().path().to_owned();

    let id = RequestId::of(request.headers());
    request.extensions_mut().insert(id.clone());

    let root = root(request.headers(), request.uri());

    let span = tracing::info_span!(
        target: REQUEST_TARGET,
        "request",
        id = %id,
        method = %method,
        path = %path,
        route = tracing::field::Empty,
        otel.name = %method,
        otel.kind = "server",
        otel.status_code = tracing::field::Empty,
        http.request.method = %method,
        http.route = tracing::field::Empty,
        http.response.status_code = tracing::field::Empty,
        url.path = %path,
        url.scheme = root.split_once("://").map(|(scheme, _)| scheme),
    );
    #[cfg(feature = "opentelemetry")]
    super::opentelemetry::continue_trace(&span, request.headers());

    if let Some(RecordRoot(recorded)) = request.extensions().get::<RecordRoot>() {
        let _ = recorded.set(root.clone());
    }

    let referer = request
        .headers()
        .get(header::REFERER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let socket = request
        .headers()
        .get("x-socket-id")
        .map(|value| value.to_str().unwrap_or_default().to_owned());
    let query = request.uri().query().unwrap_or_default().to_owned();
    let state = RequestState::new(root, path.clone(), query, referer)
        .recording_reports(request.extensions().get::<RecordReports>().cloned())
        .with_broadcast_socket(socket)
        .inertia_visit(request.headers().contains_key("x-inertia"));
    let context = Context::new(Arc::clone(&kernel.app), Some(state));

    let is_probe = method == Method::GET || method == Method::HEAD;
    let is_health_check = is_probe && kernel.health.as_deref() == Some(path.as_str());
    let is_readiness_check = is_probe && kernel.ready.as_deref() == Some(path.as_str());

    let is_reload_stream = kernel.app.config.app.debug && method == Method::GET && path == super::reload::PATH;

    let mut response = if is_health_check {
        health(&kernel.app).instrument(span.clone()).await
    } else if is_readiness_check {
        let ready = crate::health::ready(&kernel.app);
        context.clone().scope(ready).instrument(span.clone()).await
    } else if is_reload_stream {
        super::reload::stream(&context)
    } else {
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
            target: REQUEST_TARGET,
            "data flashed with a redirect was dropped, since the route has no session; \
             flash data needs the `web` middleware group"
        );
    }

    let status = response.status().as_u16();
    span.record("http.response.status_code", i64::from(status));
    if response.status().is_server_error() {
        span.record("otel.status_code", "error");
    }

    let elapsed = started.elapsed();
    let duration_ms = crate::foundation::logging::duration_ms(elapsed);
    let elapsed = crate::console::theme::elapsed(elapsed);

    if is_health_check || is_readiness_check || is_reload_stream {
        tracing::debug!(target: REQUEST_TARGET, status, duration_ms, "{method} {path} {status} {elapsed}");
    } else {
        tracing::info!(target: REQUEST_TARGET, status, duration_ms, "{method} {path} {status} {elapsed}");
    }

    response.map(|body| InContext::wrap(body, context, span.clone()))
}

#[derive(Debug, Clone, Default)]
pub(crate) struct RecordRoot(pub(crate) Arc<OnceLock<String>>);

/// Route `/users/` as `/users`, so routing and everything after it sees
/// the path without the slash. A directory in `public/` keeps its slash.
/// The file server redirects `/docs` to `/docs/` to serve its `index.html`,
/// so trimming the slash would cause a redirect loop.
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

async fn health(app: &App) -> Response {
    match app.boot.run().await {
        Ok(()) => Html(HEALTHY).into_response(),
        Err(error) => {
            tracing::error!(target: REQUEST_TARGET, %error, "the health check failed: the application can't boot");
            (StatusCode::SERVICE_UNAVAILABLE, Html(UNHEALTHY)).into_response()
        }
    }
}

const HEALTHY: &str = r#"<!DOCTYPE html><html lang="en"><head><meta charset="utf-8"><title>Application up</title>
<style>html{min-height:100%;background:linear-gradient(oklch(84.5% 0.143 164.978),#fff)}</style></head><body></body></html>"#;

const UNHEALTHY: &str = r#"<!DOCTYPE html><html lang="en"><head><meta charset="utf-8"><title>Application down</title>
<style>html{min-height:100%;background:linear-gradient(oklch(70.4% 0.191 22.216),#fff)}</style></head><body></body></html>"#;
