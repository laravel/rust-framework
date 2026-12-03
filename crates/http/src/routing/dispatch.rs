use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use http::{Method, StatusCode, header};
use tower::ServiceExt;

use super::domain::Domain;

pub(super) struct HostRoutes {
    pub(super) paths: matchit::Router<Vec<(Method, usize)>>,
    pub(super) fallbacks: matchit::Router<usize>,
    pub(super) root_fallback: Option<usize>,
    pub(super) router: axum::Router,
}

#[derive(Clone)]
pub(super) struct DomainParams(pub(super) Vec<(String, String)>);

struct Routes {
    generic: HostRoutes,
    fixed: HashMap<String, HostRoutes>,
    patterns: Vec<(Domain, HostRoutes)>,
}

pub(super) fn router(hosts: Vec<(Option<Domain>, HostRoutes)>) -> axum::Router {
    let mut generic = None;
    let mut fixed = HashMap::new();
    let mut patterns = Vec::new();
    for (domain, routes) in hosts {
        match domain {
            None => generic = Some(routes),
            Some(domain) => {
                if let Some(host) = domain.literal_host() {
                    fixed.insert(host, routes);
                } else {
                    patterns.push((domain, routes));
                }
            }
        }
    }
    let generic = generic.expect("a generic router is always compiled");
    if fixed.is_empty() && patterns.is_empty() {
        return generic.router;
    }
    let routes = Arc::new(Routes {
        generic,
        fixed,
        patterns,
    });
    axum::Router::new().fallback_service(tower::service_fn(move |request| dispatch(request, Arc::clone(&routes))))
}

async fn dispatch(mut request: Request, routes: Arc<Routes>) -> Result<Response, Infallible> {
    let origin = crate::http::request::lazy_origin(request.headers(), request.uri());
    let host = crate::http::middleware::hosts::host_of(origin.host_str()).to_ascii_lowercase();
    let fixed = routes.fixed.get(&host).map(|routes| (false, routes, Vec::new()));
    let labels: Vec<_> = if routes.patterns.is_empty() {
        Vec::new()
    } else {
        host.split('.').collect()
    };
    let patterns = routes
        .patterns
        .iter()
        .filter_map(|(domain, routes)| domain.captures(&labels).map(|params| (false, routes, params)));
    let generic = (true, &routes.generic, Vec::new());

    let mut allowed = Vec::new();
    let mut fallback = None;
    let mut selected = None;
    for (is_generic, routes, params) in fixed.into_iter().chain(patterns).chain([generic]) {
        if let Ok(matched) = routes.paths.at(request.uri().path()) {
            let methods = matched.value;
            let matched_method = methods
                .iter()
                .find(|(method, _)| method == request.method())
                .or_else(|| {
                    (request.method() == Method::HEAD)
                        .then(|| methods.iter().find(|(method, _)| method == Method::GET))
                        .flatten()
                });
            if let Some((_, order)) = matched_method {
                let priority = (is_generic, *order);
                if selected.as_ref().is_none_or(|(current, _, _)| priority < *current) {
                    selected = Some((priority, routes, params));
                }
                continue;
            }
            allowed.extend(methods.iter().map(|(method, _)| method.clone()));
            if methods.iter().any(|(method, _)| method == Method::GET) {
                allowed.push(Method::HEAD);
            }
        }
        let fallback_order = routes
            .fallbacks
            .at(request.uri().path())
            .ok()
            .map(|matched| *matched.value)
            .or(routes.root_fallback);
        if let Some(order) = fallback_order {
            let priority = (is_generic, order);
            if fallback.as_ref().is_none_or(|(current, _, _)| priority < *current) {
                fallback = Some((priority, routes, params));
            }
        }
    }

    if let Some((_, selected, params)) = selected {
        request.extensions_mut().insert(DomainParams(params));
        return selected.router.clone().oneshot(request).await;
    }

    if !allowed.is_empty() {
        return Ok(method_not_allowed(request.method(), allowed));
    }

    let (selected, params) = fallback.map_or_else(
        || (&routes.generic, Vec::new()),
        |(_, selected, params)| (selected, params),
    );
    request.extensions_mut().insert(DomainParams(params));
    selected.router.clone().oneshot(request).await
}

fn method_not_allowed(method: &Method, mut allowed: Vec<Method>) -> Response {
    allowed.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    allowed.dedup();
    let allowed = allowed.iter().map(Method::as_str).collect::<Vec<_>>().join(", ");

    let mut response = if method == Method::OPTIONS {
        StatusCode::OK.into_response()
    } else {
        crate::abort(405).into_response()
    };
    response.headers_mut().insert(
        header::ALLOW,
        allowed.parse().expect("HTTP methods form a valid header"),
    );
    response
}
