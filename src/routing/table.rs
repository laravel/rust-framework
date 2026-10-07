//! The route table: validated at startup, compiled into an Axum router,
//! and used for introspection and URL generation.

use std::any::TypeId;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use axum::extract::{FromRequestParts, RawPathParams};
use axum::response::IntoResponse;
use axum::routing::{MethodFilter, MethodRouter};
use http::{Method, StatusCode};
use indexmap::IndexMap;
use serde::Serialize;
use tower_http::services::ServeDir;

use super::assets::{Assets, ServeAssets};
use super::domain::Domain;
use super::handler::{HandlerId, RouteHandler};
use super::router::{ANY, Route, method_filter};
use super::url::{Params, encode_segment};
use crate::error::{Error, Result, abort};
use crate::exceptions::ResponseBoundary;
use crate::http::middleware::limits::{self, RouteBodyLimit};
use crate::http::middleware::{MiddlewareConfig, MiddlewareGroup};

/// The middleware group a route file's routes belong to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Group {
    Web,
    Api,
}

/// The route that matched the current request, available to middleware
/// and handlers through [`Request::current_route`](crate::Request::current_route).
#[derive(Debug, Clone)]
pub struct CurrentRoute {
    route: Arc<RouteIdentity>,
    params: Vec<(String, String)>,
}

/// What identifies a route, shared by every request it handles.
#[derive(Debug)]
struct RouteIdentity {
    handler_type: Option<TypeId>,
    handler: String,
    uri: String,
    domain: Option<String>,
    group: Option<Group>,
}

impl CurrentRoute {
    /// The path of the route's handler, such as `app::http::handlers::users::show`.
    pub fn handler(&self) -> &str {
        &self.route.handler
    }

    /// Whether the route is handled by the given handler: `route.is(users::show)`.
    pub fn is<H, T>(&self, handler: H) -> bool
    where
        H: RouteHandler<T>,
    {
        self.route.handler_type == Some(HandlerId::of(handler).type_id)
    }

    /// The URI pattern, such as `/users/{user}`.
    pub fn uri(&self) -> &str {
        &self.route.uri
    }

    /// The domain pattern, if this route is restricted to a host.
    ///
    /// ```
    /// use laravel::Request;
    ///
    /// async fn show(request: Request) -> String {
    ///     request.current_route().and_then(|route| route.domain()).unwrap_or("any host").to_owned()
    /// }
    /// ```
    pub fn domain(&self) -> Option<&str> {
        self.route.domain.as_deref()
    }

    /// A parameter value.
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// All parameters, in order.
    pub fn params(&self) -> &[(String, String)] {
        &self.params
    }

    /// The middleware group of the route's file, if any.
    pub(crate) fn group(&self) -> Option<Group> {
        self.route.group
    }
}

/// A route, as listed by `route:list`.
#[derive(Debug, Clone, Serialize)]
pub struct RouteInfo {
    /// The HTTP methods, or `ANY`.
    pub methods: Vec<String>,
    /// The URI pattern.
    pub uri: String,
    /// The domain pattern, or `None` for routes on any host.
    pub domain: Option<String>,
    /// The path of the handler, such as `app::http::handlers::users::show`.
    pub handler: String,
    /// The type names of the route's middleware, outermost first.
    pub middleware: Vec<String>,
}

/// All of the application's routes.
#[derive(Debug, Default)]
pub struct RouteTable {
    routes: Vec<RouteInfo>,
    /// The routes of each handler, by its type.
    handlers: HashMap<TypeId, Vec<usize>>,
    /// The routes with a handler to link to, in registration order.
    links: Vec<Link>,
}

/// A route with a handler to link to, as URL generation sees it: for
/// describing it to the frontend.
#[derive(Debug, Clone)]
pub(crate) struct Link {
    pub(crate) handler: String,
    /// The methods as registered, rather than as `route:list` shows them.
    pub(crate) methods: Vec<Method>,
    pub(crate) uri: String,
    pub(crate) domain: Option<String>,
}

impl RouteTable {
    /// The routes, in registration order.
    pub fn iter(&self) -> impl Iterator<Item = &RouteInfo> {
        self.routes.iter()
    }

    /// The number of routes.
    pub fn len(&self) -> usize {
        self.routes.len()
    }

    /// Whether there are no routes.
    pub fn is_empty(&self) -> bool {
        self.routes.is_empty()
    }

    /// The routes with a handler to link to, in registration order.
    pub(crate) fn links(&self) -> &[Link] {
        &self.links
    }

    /// The routes a handler handles.
    pub fn handled_by<H, T>(&self, handler: H) -> impl Iterator<Item = &RouteInfo>
    where
        H: RouteHandler<T>,
    {
        self.indexes(HandlerId::of(handler).type_id)
            .map(|index| &self.routes[index])
    }

    fn indexes(&self, handler: TypeId) -> impl Iterator<Item = usize> {
        self.handlers.get(&handler).into_iter().flatten().copied()
    }

    /// The destination of the route a handler handles, with its parameters filled in.
    pub(crate) fn destination(&self, handler: HandlerId, params: Params, root: &str) -> Result<Destination> {
        self.handler_destination(handler.type_id, handler.name, params, root)
    }

    /// The destination of the route whose handler's path ends with `name`, such as
    /// `posts::show` for `app::http::handlers::posts::show`: how templates,
    /// which can't name a handler, link to its route.
    #[cfg(feature = "minijinja")]
    pub(crate) fn destination_named(&self, name: &str, params: Params, root: &str) -> Result<Destination> {
        let ends_with = |handler: &str, name: &str| {
            handler == name || handler.strip_suffix(name).is_some_and(|parent| parent.ends_with("::"))
        };
        let mut handlers: Vec<(&str, TypeId)> = self
            .handlers
            .iter()
            .map(|(type_id, indexes)| (self.routes[indexes[0]].handler.as_str(), *type_id))
            .collect();
        handlers.sort_unstable_by_key(|(handler, _)| *handler);

        let matches: Vec<_> = handlers
            .iter()
            .filter(|(handler, _)| ends_with(handler, name))
            .collect();
        match matches.as_slice() {
            [(handler, type_id)] => self.handler_destination(*type_id, handler, params, root),
            [] => {
                let last = name.rsplit("::").next().unwrap_or(name);
                let similar: Vec<String> = handlers
                    .iter()
                    .filter(|(handler, _)| ends_with(handler, last))
                    .map(|(handler, _)| format!("`{handler}`"))
                    .collect();
                let hint = if similar.is_empty() {
                    "`route:list` lists them".to_owned()
                } else {
                    format!("did you mean {}?", similar.join(", "))
                };

                Err(Error::msg(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("No route's handler is `{name}`: {hint}"),
                ))
            }
            _ => Err(Error::msg(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!(
                    "`{name}` could be the handler of more than one route: name more of its path, such as {}",
                    matches
                        .iter()
                        .map(|(handler, _)| format!("`{handler}`"))
                        .collect::<Vec<_>>()
                        .join(" or ")
                ),
            )),
        }
    }

    fn handler_destination(
        &self,
        handler: TypeId,
        handler_name: &str,
        mut params: Params,
        root: &str,
    ) -> Result<Destination> {
        let mut destinations: Vec<_> = self
            .indexes(handler)
            .map(|index| (&self.routes[index].uri, &self.routes[index].domain))
            .collect();
        destinations.sort_unstable();
        destinations.dedup();

        let (uri, domain) = match destinations.as_slice() {
            [(uri, domain)] => (*uri, *domain),
            [] => return Err(Error::msg(500, format!("`{handler_name}` doesn't handle any route"))),
            _ => {
                return Err(Error::msg(
                    500,
                    format!(
                        "`{handler_name}` handles more than one route ({}): give each its own handler, \
                 or make the others redirects with `route.redirect(..)`",
                        destinations
                            .iter()
                            .map(|(uri, domain)| match domain {
                                Some(domain) => format!("{domain}{uri}"),
                                None => (*uri).clone(),
                            })
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                ));
            }
        };
        let root = match domain {
            Some(pattern) => Domain::parse(pattern)
                .map_err(|error| Error::msg(500, error))?
                .root(root, &mut params)?,
            None => root.to_owned(),
        };
        let path = fill(uri, params)
            .map_err(|param| Error::msg(500, format!("Missing parameter `{param}` for `{handler_name}` ({uri})")))?;
        Ok(Destination { root, path })
    }
}

#[derive(Debug)]
pub(crate) struct Destination {
    pub(crate) root: String,
    pub(crate) path: String,
}

/// Fill a URI's parameters, by name, then in order. Named parameters that
/// aren't in the URI become the query string.
///
/// # Errors
///
/// Fails with the name of the first parameter without a value.
pub(crate) fn fill(uri: &str, params: Params) -> std::result::Result<String, &str> {
    let mut params = params;
    let mut path = String::new();
    let mut omitted = None;

    for segment in uri.split('/').filter(|segment| !segment.is_empty()) {
        let Segment { text, parameter } = Segment::parse(segment);
        let Some(parameter) = parameter else {
            path.push('/');
            path.push_str(&text);
            continue;
        };
        let Placeholder {
            name,
            optional,
            wildcard,
        } = Placeholder::parse(parameter);
        let value = params.take(name);
        if optional && (value.is_none() || value.as_deref() == Some("")) {
            omitted.get_or_insert(name);
            continue;
        }
        // An omitted segment cannot be skipped: `/a/{b?}/{c?}` cannot link to `c` alone.
        if let Some(name) = omitted {
            return Err(name);
        }
        let value = value.ok_or(name)?;
        path.push('/');
        path.push_str(&text);
        if wildcard {
            path.push_str(&value.split('/').map(encode_segment).collect::<Vec<_>>().join("/"));
        } else {
            path.push_str(&encode_segment(&value));
        }
    }

    if path.is_empty() {
        path.push('/');
    }

    if !params.named.is_empty() {
        path.push('?');
        path.push_str(&serde_urlencoded::to_string(&params.named).unwrap_or_default());
    }

    Ok(path)
}

/// A redirect route's destination, with the request's route parameters
/// filled in where it names them, as PHP Laravel's `Route::redirect` does:
/// `/old/{id}` to `/new/{id}`. Destinations with a scheme are left as they
/// are.
pub(crate) fn redirect_destination(destination: &str, params: &[(String, String)]) -> String {
    if destination.contains("://") || !destination.contains('{') {
        return destination.to_owned();
    }

    let named: Vec<(String, String)> = params
        .iter()
        .filter(|(name, _)| {
            destination.split('/').any(|segment| {
                Segment::parse(segment)
                    .parameter
                    .is_some_and(|parameter| parameter.trim_start_matches('*').trim_end_matches('?') == name)
            })
        })
        .cloned()
        .collect();

    fill(
        destination,
        Params {
            positional: Vec::new(),
            named,
        },
    )
    .unwrap_or_else(|_| destination.to_owned())
}

/// A segment of a route's URI, in the router's syntax: static text, with
/// `{{` and `}}` for braces, then perhaps a parameter, which runs to the
/// segment's end: `{user}`, `user-{id}`, or the wildcard `{*path}`.
pub(crate) struct Segment<'a> {
    /// The static text, with escaped braces unescaped.
    pub(crate) text: String,
    /// The parameter, such as `user`, `page?` or `*path`.
    pub(crate) parameter: Option<&'a str>,
}

impl<'a> Segment<'a> {
    pub(crate) fn parse(segment: &'a str) -> Self {
        let mut text = String::new();
        let mut characters = segment.char_indices().peekable();

        while let Some((index, character)) = characters.next() {
            match character {
                '{' | '}' if characters.next_if(|(_, next)| *next == character).is_some() => text.push(character),
                // The router only accepts a parameter at the segment's end.
                '{' => {
                    let parameter = segment[index + 1..].strip_suffix('}');
                    return Self { text, parameter };
                }
                _ => text.push(character),
            }
        }

        Self { text, parameter: None }
    }
}

/// A segment's parameter, as `url::route` fills it: `page?` is optional,
/// and `*path` is a wildcard, which keeps its slashes.
#[derive(Clone, Copy)]
pub(crate) struct Placeholder<'a> {
    pub(crate) name: &'a str,
    pub(crate) optional: bool,
    pub(crate) wildcard: bool,
}

impl<'a> Placeholder<'a> {
    pub(crate) fn parse(parameter: &'a str) -> Self {
        let (parameter, optional) = parameter
            .strip_suffix('?')
            .map_or((parameter, false), |name| (name, true));
        let (name, wildcard) = parameter
            .strip_prefix('*')
            .map_or((parameter, false), |name| (name, true));
        Self {
            name,
            optional,
            wildcard,
        }
    }
}

/// The routes of the application's route files.
#[derive(Default)]
pub(crate) struct RouteFiles {
    pub(crate) routes: Vec<(Option<Group>, Route)>,
    /// Fallback routes, at `{prefix}/{fallback}`, in the order they were added.
    pub(crate) fallbacks: Vec<(Option<Group>, Route)>,
}

#[derive(Default)]
struct DomainRoutes {
    files: RouteFiles,
    orders: Vec<usize>,
    fallback_orders: Vec<usize>,
}

/// Validate the routes and compile them into an Axum router.
pub(crate) fn compile(
    files: RouteFiles,
    middleware: &MiddlewareConfig,
    boundary: &ResponseBoundary,
    public_path: &Path,
    assets: Arc<Assets>,
) -> std::result::Result<(axum::Router, RouteTable), Vec<String>> {
    let mut problems = Vec::new();
    let mut partitions: IndexMap<Option<String>, DomainRoutes> = IndexMap::new();
    let mut table = RouteTable::default();
    let group_middleware = |group: Option<Group>| match group {
        Some(Group::Web) => middleware.web.clone(),
        Some(Group::Api) => middleware.api.clone(),
        None => MiddlewareGroup::new(),
    };
    let mut record = |group: Option<Group>, route: &Route| {
        let group_middleware = group_middleware(group).without(&route.excluded);
        let info = RouteInfo {
            methods: method_names(&route.methods),
            uri: route.uri.clone(),
            domain: route.domain.clone(),
            handler: route.handler_name.clone(),
            middleware: group_middleware
                .names()
                .chain(route.middleware.names())
                .map(str::to_owned)
                .collect(),
        };
        if let Some(handler) = route.handler_type {
            table.handlers.entry(handler).or_default().push(table.routes.len());
            table.links.push(Link {
                handler: route.handler_name.clone(),
                methods: route.methods.clone(),
                uri: route.uri.clone(),
                domain: route.domain.clone(),
            });
        }
        table.routes.push(info);
    };
    for (order, (group, route)) in files.routes.into_iter().enumerate() {
        record(group, &route);
        let partition = partitions.entry(route.domain.clone()).or_default();
        partition.files.routes.push((group, route));
        partition.orders.push(order);
    }
    let mut fallbacks = IndexMap::new();
    for (group, route) in files.fallbacks {
        fallbacks.insert((route.domain.clone(), route.uri.clone()), (group, route));
    }
    for (order, (_, (group, route))) in fallbacks.into_iter().enumerate() {
        record(group, &route);
        let partition = partitions.entry(route.domain.clone()).or_default();
        partition.files.fallbacks.push((group, route));
        partition.fallback_orders.push(order);
    }

    let mut compiled = Vec::new();
    for (pattern, partition) in partitions {
        let DomainRoutes {
            files,
            orders,
            fallback_orders,
        } = partition;
        let domain = match pattern.as_deref().map(Domain::parse).transpose() {
            Ok(domain) => domain,
            Err(error) => {
                problems.push(format!("domain `{}`: {error}", pattern.as_deref().unwrap_or_default()));
                continue;
            }
        };
        let mut validation = validate(&files.routes, domain.as_ref()).err().unwrap_or_default();
        validation.extend(validate(&files.fallbacks, domain.as_ref()).err().unwrap_or_default());
        if !validation.is_empty() {
            problems.extend(validation);
            continue;
        }
        let mut methods_by_path: IndexMap<String, Vec<(Method, usize)>> = IndexMap::new();
        for ((_, route), order) in files.routes.iter().zip(orders) {
            for uri in super::pattern::paths(&route.uri).expect("validated route") {
                methods_by_path
                    .entry(uri)
                    .or_default()
                    .extend(route.methods.iter().cloned().map(|method| (method, order)));
            }
        }
        let mut paths = matchit::Router::new();
        for (uri, methods) in methods_by_path {
            paths.insert(uri, methods).expect("validated route");
        }
        let mut fallbacks = matchit::Router::new();
        let mut root_fallback = None;
        let mut fallback_problems = Vec::new();
        for ((_, route), order) in files.fallbacks.iter().zip(fallback_orders) {
            match super::pattern::fallback_paths(&route.uri) {
                Ok(paths) => {
                    if paths.is_empty() {
                        root_fallback = Some(order);
                    }
                    for path in paths {
                        if let Err(error) = fallbacks.insert(path, order) {
                            fallback_problems.push(format!("fallback `{}` can't be registered: {error}", route.uri));
                        }
                    }
                }
                Err(error) => fallback_problems.push(format!("fallback `{}`: {error}", route.uri)),
            }
        }
        if !fallback_problems.is_empty() {
            problems.extend(fallback_problems);
            continue;
        }
        let router = compile_paths(files, middleware, boundary, public_path, Arc::clone(&assets));
        compiled.push(super::dispatch::HostRoutes {
            domain,
            paths,
            fallbacks,
            root_fallback,
            router,
        });
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    // The generic router also owns the final file/404 fallback when no domain applies.
    if compiled.iter().all(|routes| routes.domain.is_some()) {
        let router = compile_paths(RouteFiles::default(), middleware, boundary, public_path, assets);
        compiled.push(super::dispatch::HostRoutes {
            domain: None,
            paths: matchit::Router::new(),
            fallbacks: matchit::Router::new(),
            root_fallback: None,
            router,
        });
    }
    Ok((super::dispatch::router(compiled), table))
}

fn compile_paths(
    files: RouteFiles,
    middleware: &MiddlewareConfig,
    boundary: &ResponseBoundary,
    public_path: &Path,
    assets: Arc<Assets>,
) -> axum::Router {
    let group_middleware = |group: Option<Group>| match group {
        Some(Group::Web) => middleware.web.clone(),
        Some(Group::Api) => middleware.api.clone(),
        None => MiddlewareGroup::new(),
    };

    let mut by_uri: IndexMap<String, MethodRouter> = IndexMap::new();

    for (group, route) in files.routes {
        let group_middleware = group_middleware(group).without(&route.excluded);
        let uri = route.uri.clone();
        let compiled = compile_route(route, group, &group_middleware, boundary);

        // Routes for other methods on the same URI share one method router.
        for uri in super::pattern::paths(&uri).expect("validated route") {
            let method_router = by_uri.entry(uri).or_default();
            *method_router = std::mem::take(method_router).merge(compiled.clone());
        }
    }

    let mut router = axum::Router::new();
    for (uri, method_router) in by_uri {
        router = router.route(&uri, method_router);
    }

    // Unmatched requests are served from `public/`, then from packages'
    // assets, so a file in `public/vendor` takes the place of a package's,
    // then by the fallback route.
    // Each fallback handles the URIs under its prefix; a later one with the
    // same prefix, such as the application's after a package's, replaces it.
    let mut fallbacks: IndexMap<String, (Option<Group>, Route)> = IndexMap::new();
    for (group, route) in files.fallbacks {
        let prefix = route
            .uri
            .trim_end_matches("{fallback}")
            .trim_end_matches('/')
            .to_owned();
        fallbacks.insert(prefix, (group, route));
    }

    let mut fallback = axum::Router::new();
    let mut root_fallback = None;
    for (prefix, (group, route)) in fallbacks {
        let group_middleware = group_middleware(group).without(&route.excluded);
        let compiled = compile_route(route, group, &group_middleware, boundary);
        if prefix.is_empty() {
            root_fallback = Some(compiled);
        } else {
            fallback = fallback
                .route(&prefix, compiled.clone())
                .route(&format!("{prefix}/{{*fallback}}"), compiled);
        }
    }
    let fallback =
        fallback.fallback_service(root_fallback.unwrap_or_else(|| axum::routing::get(not_found).fallback(not_found)));

    router
        .fallback_service(
            ServeDir::new(public_path)
                .call_fallback_on_method_not_allowed(true)
                .fallback(ServeAssets { assets, fallback }),
        )
        // Axum adds the `Allow` header listing the route's methods. As in PHP
        // Laravel, an `OPTIONS` request is answered with it, rather than a 405.
        .method_not_allowed_fallback(|method: Method| async move {
            if method == Method::OPTIONS {
                StatusCode::OK.into_response()
            } else {
                abort(405).into_response()
            }
        })
}

async fn not_found() -> Error {
    abort(404)
}

/// Wrap a route's handler in an error boundary and its middleware, another
/// error boundary, its group's middleware and the route context, from the
/// inside out.
fn compile_route(
    route: Route,
    group: Option<Group>,
    group_middleware: &MiddlewareGroup,
    boundary: &ResponseBoundary,
) -> MethodRouter {
    let identity = Arc::new(RouteIdentity {
        handler_type: route.handler_type,
        handler: route.handler_name,
        uri: route.uri,
        domain: route.domain,
        group,
    });

    // Applied before any of the route's middleware run, so those that read
    // the body, such as `PreventRequestForgery`, read it under the route's
    // limit, not the default.
    let body_limit = route.middleware.body_limit().or_else(|| group_middleware.body_limit());

    // Finish handler errors and files before route middleware inspect them.
    // The outer boundary handles errors returned by that middleware; a route
    // without its own middleware needs only the outer boundary.
    let handler = route.handler.layer(axum::middleware::from_fn(limits::enforce));
    let handler = if route.middleware.is_empty() {
        handler
    } else {
        route.middleware.apply_to_route(handler.route_layer(boundary.clone()))
    };
    let handler = handler.route_layer(boundary.clone());

    group_middleware
        .apply_to_route(handler)
        .route_layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let route = Arc::clone(&identity);

                async move {
                    let (mut parts, body) = request.into_parts();
                    let mut params: Vec<_> = RawPathParams::from_request_parts(&mut parts, &())
                        .await
                        .map(|params| {
                            params
                                .iter()
                                .map(|(key, value)| (key.to_owned(), value.to_owned()))
                                .collect()
                        })
                        .unwrap_or_default();

                    if let Some(super::dispatch::DomainParams(domain)) =
                        parts.extensions.remove::<super::dispatch::DomainParams>()
                    {
                        let mut combined = domain;
                        combined.append(&mut params);
                        params = combined;
                    }
                    tracing::Span::current().record("route", route.uri.as_str());
                    parts.extensions.insert(CurrentRoute { route, params });
                    if let Some(body_limit) = body_limit {
                        parts.extensions.insert(RouteBodyLimit(body_limit));
                    }

                    next.run(axum::extract::Request::from_parts(parts, body)).await
                }
            },
        ))
}

/// Check every route up front, collecting all problems with clear messages,
/// instead of failing on the first one deep inside the router.
fn validate(routes: &[(Option<Group>, Route)], domain: Option<&Domain>) -> std::result::Result<(), Vec<String>> {
    let mut problems = Vec::new();
    let mut matcher = matchit::Router::new();
    let mut methods_by_uri: IndexMap<String, Vec<(&Method, &str)>> = IndexMap::new();

    for (_, route) in routes {
        let paths = match super::pattern::paths(&route.uri) {
            Ok(paths) => paths,
            Err(error) => {
                problems.push(format!("`{}`: {error}", route.uri));
                continue;
            }
        };
        if let Some(domain) = domain {
            let path_names = route
                .uri
                .split('/')
                .filter_map(|segment| Segment::parse(segment).parameter)
                .map(|name| name.trim_start_matches('*').trim_end_matches('?'))
                .collect::<Vec<_>>();
            for name in domain.parameters().filter(|name| path_names.contains(name)) {
                problems.push(format!(
                    "`{}`: parameter `{name}` appears in both the domain and path",
                    route.uri
                ));
            }
        }
        if method_filter(&route.methods).is_none() {
            problems.push(unroutable_methods(route));
            continue;
        }

        for uri in paths {
            let seen = methods_by_uri.entry(uri.clone()).or_default();

            if seen.is_empty()
                && let Err(error) = matcher.insert(uri.clone(), ())
            {
                problems.push(format!(
                    "`{}` ({}) can't be registered: {error}",
                    route.uri, route.handler_name
                ));
            }

            for method in &route.methods {
                if let Some((_, other)) = seen.iter().find(|(seen, _)| *seen == method) {
                    problems.push(format!(
                        "`{method} {}` is registered twice: by {other} and by {}",
                        route.uri, route.handler_name
                    ));
                }
            }
            seen.extend(route.methods.iter().map(|method| (method, route.handler_name.as_str())));
        }
    }

    if problems.is_empty() { Ok(()) } else { Err(problems) }
}

/// Why a route's methods can't be routed.
fn unroutable_methods(route: &Route) -> String {
    let unsupported: Vec<String> = route
        .methods
        .iter()
        .filter(|method| MethodFilter::try_from((*method).clone()).is_err())
        .map(|method| format!("`{method}`"))
        .collect();

    if unsupported.is_empty() {
        format!("`{}` ({}) has no HTTP methods", route.uri, route.handler_name)
    } else {
        format!(
            "`{}` ({}) uses {}, which the router doesn't support",
            route.uri,
            route.handler_name,
            unsupported.join(", ")
        )
    }
}

fn method_names(methods: &[Method]) -> Vec<String> {
    if ANY.iter().all(|method| methods.contains(method)) {
        return vec!["ANY".to_owned()];
    }

    let mut names: Vec<String> = methods.iter().map(ToString::to_string).collect();
    if methods.contains(&Method::GET) && !methods.contains(&Method::HEAD) {
        names.push("HEAD".to_owned());
    }
    names
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn params(positional: &[&str], named: &[(&str, &str)]) -> Params {
        Params {
            positional: positional.iter().map(|value| (*value).to_owned()).collect(),
            named: named
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
        }
    }

    #[rstest]
    #[case::without_parameters("/", params(&[], &[]), "/")]
    #[case::positional("/users/{user}", params(&["1"], &[]), "/users/1")]
    #[case::named_and_encoded("/users/{user}", params(&[], &[("user", "a b")]), "/users/a%20b")]
    #[case::several_positional("/posts/{post}/comments/{comment}", params(&["1", "2"], &[]), "/posts/1/comments/2")]
    #[case::named_then_positional(
        "/posts/{post}/comments/{comment}",
        params(&["2"], &[("post", "1")]),
        "/posts/1/comments/2"
    )]
    #[case::extra_named_in_the_query("/", params(&[], &[("page", "2")]), "/?page=2")]
    #[case::wildcard_keeps_slashes("/files/{*path}", params(&["docs/a b.pdf"], &[]), "/files/docs/a%20b.pdf")]
    #[case::after_static_text("/user-{id}", params(&["42"], &[]), "/user-42")]
    #[case::named_after_static_text("/user-{id}", params(&[], &[("id", "42")]), "/user-42")]
    #[case::escaped_braces("/{{hello}}/{id}", params(&["1"], &[]), "/{hello}/1")]
    #[case::escaped_braces_before_a_parameter("/{{x}}-{id}", params(&["1"], &[]), "/{x}-1")]
    fn fills_route_parameters(#[case] uri: &str, #[case] params: Params, #[case] expected: &str) {
        assert_eq!(fill(uri, params).unwrap(), expected);
    }

    #[test]
    fn missing_parameters_are_explained() {
        struct Show;

        let mut table = RouteTable::default();
        table.routes.push(RouteInfo {
            methods: vec!["GET".into()],
            uri: "/users/{user}".to_owned(),
            domain: None,
            handler: "users::show".to_owned(),
            middleware: Vec::new(),
        });
        let show = HandlerId {
            type_id: TypeId::of::<Show>(),
            name: "users::show",
        };
        table.handlers.insert(show.type_id, vec![0]);

        assert_eq!(
            table
                .destination(show, params(&[], &[]), "http://localhost")
                .unwrap_err()
                .to_string(),
            "Missing parameter `user` for `users::show` (/users/{user})"
        );
    }

    #[test]
    fn every_method_lists_as_any() {
        assert_eq!(method_names(ANY), ["ANY"]);
    }

    #[test]
    fn get_routes_list_head_too() {
        assert_eq!(method_names(&[Method::GET]), ["GET", "HEAD"]);
    }
}
