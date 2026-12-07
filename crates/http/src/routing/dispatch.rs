use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::Request;
use axum::response::Response;
use http::{HeaderValue, Method, header};
use tower::ServiceExt;

use super::domain::Domain;
use super::table::{RouteIdentity, attach_current_route, method_not_allowed};
use crate::http::middleware::limits::Limits;

pub(super) struct MethodRoutes {
    pub(super) method: Method,
    pub(super) paths: matchit::Router<MethodMatch>,
    pub(super) router: axum::Router,
}

pub(super) struct MethodMatch {
    pub(super) order: usize,
    pub(super) api: Option<Arc<RouteIdentity>>,
}

pub(super) struct HostRoutes {
    pub(super) domain: Option<Domain>,
    pub(super) methods: Vec<MethodRoutes>,
    pub(super) fallbacks: matchit::Router<usize>,
    pub(super) root_fallback: Option<usize>,
    pub(super) fallback: axum::Router,
    pub(super) fast_router: Option<axum::Router>,
}

#[derive(Clone)]
pub(super) struct DomainParams(pub(super) Vec<(String, String)>);

pub(super) fn router(mut routes: Vec<HostRoutes>) -> axum::Router {
    if routes.len() == 1
        && let Some(router) = routes[0].fast_router.take()
    {
        return router;
    }
    let routes = Arc::new(routes);
    axum::Router::new().fallback_service(tower::service_fn(move |request| dispatch(request, Arc::clone(&routes))))
}

async fn dispatch(mut request: Request, routes: Arc<Vec<HostRoutes>>) -> Result<Response, Infallible> {
    let origin = crate::http::request::origin(request.headers(), request.uri());
    let host = crate::http::middleware::hosts::host_of(&origin);
    let path = request.uri().path().to_owned();
    let req_method = request.method().clone();
    let mut matching = Vec::new();
    let mut fallback = None;
    let mut generic = None;
    let mut selected = None;
    for routes in routes.iter() {
        let params = if let Some(domain) = &routes.domain {
            match domain.captures(host) {
                Some(params) => params,
                None => continue,
            }
        } else {
            generic = Some(routes);
            Vec::new()
        };
        matching.push((routes, params.clone()));

        for entry in &routes.methods {
            let fallback_priority = if entry.method == req_method {
                0_u8
            } else if req_method == Method::HEAD && entry.method == Method::GET {
                1_u8
            } else {
                continue;
            };
            if let Ok(matched) = entry.paths.at(&path) {
                let priority = (routes.domain.is_none(), fallback_priority, matched.value.order);
                if selected.as_ref().is_none_or(|(current, _, _)| priority < *current) {
                    selected = Some((priority, &entry.router, params.clone()));
                }
            }
        }

        let fallback_order = routes
            .fallbacks
            .at(&path)
            .ok()
            .map(|matched| *matched.value)
            .or(routes.root_fallback);
        if let Some(order) = fallback_order {
            let priority = (routes.domain.is_none(), order);
            if fallback.as_ref().is_none_or(|(current, _, _)| priority < *current) {
                fallback = Some((priority, routes, params));
            }
        }
    }

    if let Some((_, selected, params)) = selected {
        request.extensions_mut().insert(DomainParams(params));
        return selected.clone().oneshot(request).await;
    }

    let mut allowed = Vec::new();
    let mut refused = None;
    for (routes, params) in matching {
        for entry in &routes.methods {
            if let Ok(matched) = entry.paths.at(&path) {
                allowed.push(entry.method.clone());
                if entry.method == Method::GET {
                    allowed.push(Method::HEAD);
                }
                let priority = (
                    routes.domain.is_none(),
                    matched.value.api.is_none(),
                    matched.value.order,
                );
                if refused.as_ref().is_none_or(|(current, _, _)| priority < *current) {
                    refused = Some((priority, matched.value.api.clone(), params.clone()));
                }
            }
        }
    }

    // The host whose route refused the method answers, so an API route's `405` is JSON while the
    // `Allow` header still lists the methods of every host.
    if let Some((_, api, params)) = refused {
        if let Some(route) = api {
            let (mut parts, _body) = request.into_parts();
            let _ = attach_current_route(&mut parts, route, params, None, Limits::default());
        }
        let mut response = method_not_allowed(req_method).await;
        response.headers_mut().insert(header::ALLOW, allow(allowed));
        return Ok(response);
    }

    let (selected, params) = fallback.map_or_else(
        || (generic.expect("a generic router is always compiled"), Vec::new()),
        |(_, selected, params)| (selected, params),
    );
    request.extensions_mut().insert(DomainParams(params));
    selected.fallback.clone().oneshot(request).await
}

fn allow(mut allowed: Vec<Method>) -> HeaderValue {
    allowed.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    allowed.dedup();
    let allowed = allowed.iter().map(Method::as_str).collect::<Vec<_>>().join(", ");

    allowed.parse().expect("HTTP methods form a valid header")
}
