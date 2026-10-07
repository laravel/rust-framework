//! The HTTP kernel: what wraps every request.

use std::any::Any;
use std::sync::Arc;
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
        // Laravel Omega enforces its own body limit, for its input and Axum's
        // extractors alike: see `BodyLimit`.
        .layer(DefaultBodyLimit::disable())
        .layer(boundary)
        .layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: Next| handle(request, next, Arc::clone(&kernel)),
        ))
}

/// Give the request the application's services, booting it first if needed.
async fn with_services(mut request: axum::extract::Request, next: Next, app: Arc<Shared>) -> Response {
    match app.boot.services().await {
        Ok(services) => {
            request.extensions_mut().insert(services);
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

    let cloud_request_id = cloud_request_id(request.headers(), std::env::var("LARAVEL_CLOUD").ok().as_deref());

    // Every event while handling the request carries its ID, method and
    // path, and its route once one matches.
    let span = tracing::info_span!(
        target: "laravel::request",
        "request",
        id = %id,
        method = %method,
        path = %path,
        route = tracing::field::Empty,
        cloud_request_id = cloud_request_id,
    );

    let context = Context::new(
        Arc::clone(&kernel.app),
        Some(
            RequestState::new(
                root(request.headers(), request.uri()),
                request
                    .headers()
                    .get(header::REFERER)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned),
            )
            .recording_reports(request.extensions().get::<RecordReports>().cloned()),
        ),
    );

    // Health checks are answered here, before any middleware: a load
    // balancer probes by IP address, which `TrustHosts` would turn away.
    // `HEAD` too, as PHP Laravel's route answers it, since some probes use it.
    let is_health_check =
        (method == Method::GET || method == Method::HEAD) && kernel.health.as_deref() == Some(path.as_str());

    let mut response = if is_health_check {
        health(&kernel.app).instrument(span.clone()).await
    } else {
        // The server stops waiting for requests at the end of its grace
        // period, but they'd run on in their connections' tasks.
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
    let elapsed = started.elapsed();
    let duration_ms = (elapsed.as_secs_f64() * 1_000_000.0).round() / 1000.0;

    // A probe every few seconds would drown out everything else.
    if is_health_check {
        tracing::debug!(target: "laravel::request", status, duration_ms, "{method} {path} {status} {elapsed:.1?}");
    } else {
        tracing::info!(target: "laravel::request", status, duration_ms, "{method} {path} {status} {elapsed:.1?}");
    }

    response.map(|body| InContext::wrap(body, context, span.clone()))
}

/// Route `/users/` as `/users`, as PHP Laravel does, and everything after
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

    let path_and_query = match request.uri().query() {
        Some(query) => format!("{trimmed}?{query}"),
        None => trimmed.to_owned(),
    };
    let mut parts = request.uri().clone().into_parts();
    if let Ok(path_and_query) = path_and_query.parse() {
        parts.path_and_query = Some(path_and_query);
        if let Ok(uri) = http::Uri::from_parts(parts) {
            *request.uri_mut() = uri;
        }
    }
}

/// A health check's answer: up once the application has booted, as
/// PHP Laravel's `/up` is.
async fn health(app: &Shared) -> Response {
    match app.boot.services().await {
        Ok(_) => Html(HEALTHY).into_response(),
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

/// Only Cloud's own header is trusted, and only on Cloud.
fn cloud_request_id<'a>(headers: &'a http::HeaderMap, cloud: Option<&str>) -> Option<&'a str> {
    if cloud != Some("1") {
        return None;
    }
    let value = headers.get("cloud-request-id")?.to_str().ok()?;
    valid_cloud_request_id(value).then_some(value)
}

fn valid_cloud_request_id(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
}

#[cfg(test)]
mod cloud_request_tests {
    use super::*;

    #[test]
    fn cloud_request_ids_require_the_complete_allowlist_and_exact_cloud_environment() {
        for value in ["abc", "aA0._:-", &"a".repeat(128)] {
            assert!(valid_cloud_request_id(value));
        }
        for value in ["", "a\n", "a\r", "a b", "雪", "/id", &"a".repeat(129)] {
            assert!(!valid_cloud_request_id(value), "{value:?}");
        }
        let mut headers = http::HeaderMap::new();
        headers.insert("Cloud-Request-ID", HeaderValue::from_static("cloud-id"));
        headers.insert("X-Request-ID", HeaderValue::from_static("user-id"));
        assert_eq!(cloud_request_id(&headers, Some("1")), Some("cloud-id"));
        for cloud in [None, Some("0"), Some("true"), Some("01"), Some("1\n")] {
            assert_eq!(cloud_request_id(&headers, cloud), None);
        }
        headers.remove("Cloud-Request-ID");
        assert_eq!(cloud_request_id(&headers, Some("1")), None);
    }
}
