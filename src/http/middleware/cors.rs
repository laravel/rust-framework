//! Cross-origin resource sharing.

use std::convert::Infallible;
use std::sync::OnceLock;

use tower::{Layer as _, ServiceExt};
use tower_http::cors::{AllowHeaders, AllowMethods, AllowOrigin, CorsLayer};

use super::{Middleware, Next};
use crate::config::cors::{Allowed, Cors, OriginPattern};
use crate::error::Result;
use crate::http::{Request, Response};

/// Answers cross-origin requests to the paths in the `cors` [config
/// section](crate::config::cors::Cors), `api/*` by default, including
/// preflight `OPTIONS` requests. Other paths are left alone.
///
/// It runs on every request, before routing, so preflight requests are
/// answered even though no route handles `OPTIONS`.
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

        // A preflight is answered without calling the application at all...
        let mut next = Some(next);
        let application = tower::service_fn(move |request| {
            let next = next.take().expect("CORS calls the application at most once");
            async move { Ok::<_, Infallible>(next.run(Request::from_http(request)).await.into_http()) }
        });

        let response = self.layer(config).layer(application).oneshot(request.into_http()).await;

        Ok(Response::from_http(response.unwrap_or_else(|never| match never {})))
    }
}

/// The CORS layer for the configuration. Browsers refuse a wildcard origin
/// alongside credentials, so "any" origin mirrors the request then. Any
/// method or header always mirrors the request: a
/// wildcard never covers `Authorization`, so a request with a bearer token
/// would fail its preflight.
fn layer(config: &Cors) -> CorsLayer {
    let origins = match &config.origins {
        Allowed::Any if config.credentials => AllowOrigin::mirror_request(),
        Allowed::Any => AllowOrigin::any(),
        Allowed::Only(origins) => {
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
                AllowOrigin::list(exact)
            } else {
                AllowOrigin::predicate(move |origin, _| {
                    exact.contains(origin)
                        || origin
                            .to_str()
                            .is_ok_and(|origin| patterns.iter().any(|pattern| pattern.matches(origin)))
                })
            }
        }
    };
    let methods = match &config.methods {
        Allowed::Any => AllowMethods::mirror_request(),
        Allowed::Only(methods) => AllowMethods::list(methods.iter().cloned()),
    };
    let headers = match &config.headers {
        Allowed::Any => AllowHeaders::mirror_request(),
        Allowed::Only(headers) => AllowHeaders::list(headers.iter().cloned()),
    };

    let layer = CorsLayer::new()
        .allow_origin(origins)
        .allow_methods(methods)
        .allow_headers(headers)
        .expose_headers(config.exposed_headers.clone())
        .allow_credentials(config.credentials);

    match config.max_age {
        Some(max_age) => layer.max_age(max_age),
        None => layer,
    }
}
