//! Cross-origin resource sharing.

use std::convert::Infallible;
use std::sync::OnceLock;

use http::{Method, header};
use tower::{Layer as _, ServiceExt};
use tower_http::cors::{AllowHeaders, AllowMethods, AllowOrigin, CorsLayer, ExposeHeaders};

use super::{Middleware, Next};
use crate::config::cors::{Allowed, Cors, OriginPattern};
use crate::error::Result;
use crate::http::{Request, Response};

/// Answers cross-origin requests to the paths in the `cors` [config
/// section](crate::config::cors::Cors), `api/*` by default, including
/// preflight requests. Other paths are left alone.
///
/// It runs on every request, before routing, so preflight requests are
/// answered even though no route handles `OPTIONS`. A preflight is an
/// `OPTIONS` request with an `Access-Control-Request-Method` header; any
/// other `OPTIONS` request reaches its route, like other requests do.
#[derive(Debug, Default)]
pub struct HandleCors {
    /// Built from the application's configuration on the first request.
    layer: OnceLock<CorsLayer>,
}

impl HandleCors {
    fn layer(&self, config: &Cors) -> &CorsLayer {
        self.layer.get_or_init(|| layer(config))
    }
}

impl Middleware for HandleCors {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let shared = request.shared_config();
        let config = &shared.cors;
        if !config.paths.iter().any(|path| request.is(path)) {
            return Ok(next.run(request).await);
        }

        // The layer takes every `OPTIONS` for a preflight, so other requests pass through it as a `GET`...
        let mut request = request.into_http();
        let method = request.method().clone();
        if !is_preflight(&request) {
            *request.method_mut() = Method::GET;
        }

        // A preflight is answered without calling the application at all...
        let mut next = Some(next);
        let application = tower::service_fn(move |mut request: http::Request<_>| {
            let next = next.take().expect("CORS calls the application at most once");
            *request.method_mut() = method.clone();
            async move { Ok::<_, Infallible>(next.run(Request::from_http(request)).await.into_http()) }
        });

        let response = self.layer(config).layer(application).oneshot(request).await;

        Ok(Response::from_http(response.unwrap_or_else(|never| match never {})))
    }
}

/// Whether the request asks which cross-origin requests are allowed, rather
/// than being one.
fn is_preflight<B>(request: &http::Request<B>) -> bool {
    request.method() == Method::OPTIONS && request.headers().contains_key(header::ACCESS_CONTROL_REQUEST_METHOD)
}

/// The CORS layer for the configuration. Any method or header, listed as
/// `*` or not, always mirrors the request: a wildcard never covers
/// `Authorization`, so a request with a bearer token would fail its
/// preflight.
fn layer(config: &Cors) -> CorsLayer {
    let origins = allowed_origins(config);
    let methods = match &config.methods {
        Allowed::Only(methods) if !has_wildcard(methods) => AllowMethods::list(methods.iter().cloned()),
        _ => AllowMethods::mirror_request(),
    };
    let headers = match &config.headers {
        Allowed::Only(headers) if !has_wildcard(headers) => AllowHeaders::list(headers.iter().cloned()),
        _ => AllowHeaders::mirror_request(),
    };
    // With credentials, browsers read an exposed `*` as a header's name, so it exposes nothing...
    let exposed_headers = ExposeHeaders::list(
        config
            .exposed_headers
            .iter()
            .filter(|header| !(config.credentials && header.as_str() == "*"))
            .cloned(),
    );

    let layer = CorsLayer::new()
        .allow_origin(origins)
        .allow_methods(methods)
        .allow_headers(headers)
        .expose_headers(exposed_headers)
        .allow_credentials(config.credentials);

    match config.max_age {
        Some(max_age) => layer.max_age(max_age),
        None => layer,
    }
}

/// The origins the configuration allows. Browsers refuse a wildcard origin
/// alongside credentials, so "any" origin mirrors the request then.
fn allowed_origins(config: &Cors) -> AllowOrigin {
    let origins = match &config.origins {
        Allowed::Any if config.credentials => return AllowOrigin::mirror_request(),
        Allowed::Any => return AllowOrigin::any(),
        Allowed::Only(origins) => origins,
    };

    let (wildcards, exact): (Vec<_>, Vec<_>) = origins
        .iter()
        .cloned()
        .partition(|origin| origin.as_bytes().contains(&b'*'));
    let mut patterns = config.origin_patterns.clone();
    patterns.extend(
        wildcards
            .iter()
            .filter_map(|origin| origin.to_str().ok())
            .map(OriginPattern::wildcard),
    );

    if patterns.is_empty() {
        return AllowOrigin::list(exact);
    }

    AllowOrigin::predicate(move |origin, _| {
        exact.contains(origin)
            || origin
                .to_str()
                .is_ok_and(|origin| patterns.iter().any(|pattern| pattern.matches(origin)))
    })
}

/// Whether a list allows anything, by listing `*`.
fn has_wildcard<T: AsRef<str>>(values: &[T]) -> bool {
    values.iter().any(|value| value.as_ref() == "*")
}
