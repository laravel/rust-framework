//! Cross-origin resource sharing (CORS).

use std::convert::Infallible;
use std::sync::OnceLock;

use http::{Method, header};
use tower::{Layer as _, ServiceExt};
use tower_http::cors::{AllowHeaders, AllowMethods, AllowOrigin, CorsLayer, ExposeHeaders};

use crate::config::cors::{Allowed, Cors, OriginPattern};
use crate::error::Result;
use crate::http::{Middleware, Next};
use crate::http::{Request, Response};

/// Adds CORS headers to the responses for the paths in the `cors`
/// [config section](crate::config::cors::Cors), which are `api/*` by default, and answers their
/// preflight requests. It leaves other paths alone.
///
/// `HandleCors` is global middleware, so it runs before routing and answers preflight requests
/// even though no route handles `OPTIONS`. A preflight is an `OPTIONS` request with an
/// `Access-Control-Request-Method` header. Any other `OPTIONS` request reaches its route.
///
/// When the config allows any method or header, the response allows the methods and headers that
/// the preflight asks for. With `credentials`, an allowed origin of "any" becomes the request's own
/// origin, because browsers refuse `*` with credentials.
#[derive(Debug, Default)]
pub struct HandleCors {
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
        if !config.paths.iter().any(|path| request.resembles(path)) {
            return Ok(next.run(request).await);
        }

        // The layer takes every `OPTIONS` for a preflight, so other requests pass through it as a `GET`...
        let mut request = request.into_http();
        let method = request.method().clone();
        if !is_preflight(&request) {
            *request.method_mut() = Method::GET;
        }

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

fn is_preflight<B>(request: &http::Request<B>) -> bool {
    request.method() == Method::OPTIONS && request.headers().contains_key(header::ACCESS_CONTROL_REQUEST_METHOD)
}

/// The CORS layer for the configuration. When the configuration allows any method or header,
/// either as "any" or by listing `*`, the layer mirrors the methods or headers that the request
/// asks for. A wildcard never covers `Authorization`, so a request with a bearer token would
/// otherwise fail its preflight.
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
    // With credentials, browsers read an exposed `*` as a literal header name, so drop it...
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
        Some(max_age) => layer.max_age(*max_age),
        None => layer,
    }
}

/// The origins the configuration allows. Browsers refuse a wildcard origin alongside credentials,
/// so with credentials, an allowed origin of "any" mirrors the request's origin.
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

fn has_wildcard<T: AsRef<str>>(values: &[T]) -> bool {
    values.iter().any(|value| value.as_ref() == "*")
}
