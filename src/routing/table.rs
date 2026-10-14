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
use crate::http::middleware::limits::{self, RouteLimits};
use crate::http::middleware::{MiddlewareConfig, MiddlewareGroup};

/// The middleware group a route file's routes belong to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Group {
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
    #[must_use]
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
    #[must_use]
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
    #[must_use]
    pub fn domain(&self) -> Option<&str> {
        self.route.domain.as_deref()
    }

    /// A parameter value.
    #[must_use]
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// All parameters, in order.
    #[must_use]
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
}

impl RouteTable {
    /// The routes, in registration order.
    pub fn iter(&self) -> impl Iterator<Item = &RouteInfo> {
        self.routes.iter()
    }

    /// The number of routes.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.routes.len()
    }

    /// Whether there are no routes.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.routes.is_empty()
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

    /// List a route, with the middleware it runs, outermost first.
    fn record(&mut self, group: Option<Group>, route: &Route, middleware: &MiddlewareConfig) {
        let group_middleware = middleware_for_group(middleware, group).without(&route.excluded);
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
            self.handlers.entry(handler).or_default().push(self.routes.len());
        }
        self.routes.push(info);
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
                            .map(|(uri, domain)| domain
                                .as_ref()
                                .map_or_else(|| (*uri).clone(), |domain| format!("{domain}{uri}")))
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
        let path = fill(uri, &mut params)
            .map_err(|param| Error::msg(500, format!("Missing parameter `{param}` for `{handler_name}` ({uri})")))?;

        // A value left over was meant for a placeholder the route doesn't have, so the link would be wrong...
        if let Some(unused) = params.positional.first() {
            return Err(Error::msg(
                500,
                format!("Unused parameter `{unused}` for `{handler_name}` ({uri})"),
            ));
        }

        Ok(Destination { root, path })
    }
}

#[derive(Debug)]
pub struct Destination {
    pub(crate) root: String,
    pub(crate) path: String,
}

impl Destination {
    /// The absolute URL, without the root path's slash: `http://localhost`, or
    /// `http://localhost?page=2`.
    pub(crate) fn url(self) -> String {
        let path = self
            .path
            .strip_prefix('/')
            .filter(|rest| rest.is_empty() || rest.starts_with('?'));
        format!("{}{}", self.root, path.unwrap_or(&self.path))
    }
}

/// Fill a URI's parameters, by name, then in order. Named parameters that
/// aren't in the URI become the query string; positional ones are left over.
///
/// # Errors
///
/// Fails with the name of the first parameter without a value.
pub fn fill<'a>(uri: &'a str, params: &mut Params) -> std::result::Result<String, &'a str> {
    let mut path = String::new();
    let mut omitted = None;

    for segment in uri.split('/').filter(|segment| !segment.is_empty()) {
        let Segment { text, parameter } = Segment::parse(segment);
        let Some(parameter) = parameter else {
            path.push('/');
            path.push_str(&text);
            continue;
        };
        let (parameter, optional) = parameter
            .strip_suffix('?')
            .map_or((parameter, false), |name| (name, true));
        let (name, wildcard) = parameter
            .strip_prefix('*')
            .map_or((parameter, false), |name| (name, true));
        // An empty value would drop the segment and link to another route, so it counts as missing...
        let value = params.take(name).filter(|value| !value.is_empty());
        if optional && value.is_none() {
            omitted.get_or_insert(name);
            continue;
        }
        // An omitted segment cannot be skipped: `/a/{b?}/{c?}` cannot link to `c` alone...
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

    let query = std::mem::take(&mut params.named);
    if !query.is_empty() {
        path.push('?');
        path.push_str(&serde_urlencoded::to_string(&query).unwrap_or_default());
    }

    Ok(path)
}

/// A redirect route's destination, with the request's route parameters
/// filled in where it names them: `/old/{id}` to `/new/{id}`, to
/// `https://example.com/new/{id}`, or to `/search?tag={tag}`.
pub fn redirect_destination(destination: &str, params: &[(String, String)]) -> String {
    if !destination.contains('{') {
        return destination.to_owned();
    }

    // Keep an absolute destination's scheme and host as they are...
    let path_start = destination.find("://").map_or(0, |scheme| {
        let authority = scheme + "://".len();
        destination[authority..]
            .find(['/', '?', '#'])
            .map_or(destination.len(), |end| authority + end)
    });
    let (origin, rest) = destination.split_at(path_start);
    let (path, suffix) = rest.split_at(query_start(rest));

    let named: Vec<(String, String)> = params
        .iter()
        .filter(|(name, _)| {
            path.split('/')
                .any(|segment| Segment::parse(segment).name() == Some(name.as_str()))
        })
        .cloned()
        .collect();
    let mut path_params = Params {
        positional: Vec::new(),
        named,
    };

    match (fill(path, &mut path_params), fill_placeholders(suffix, params)) {
        (Ok(path), Some(suffix)) => format!("{origin}{path}{suffix}"),
        _ => destination.to_owned(),
    }
}

/// Where a path's query string or fragment starts, past the `?` of optional parameters.
fn query_start(path: &str) -> usize {
    let mut in_placeholder = false;

    for (index, character) in path.char_indices() {
        match character {
            '{' => in_placeholder = true,
            '}' => in_placeholder = false,
            '?' | '#' if !in_placeholder => return index,
            _ => {}
        }
    }

    path.len()
}

/// Fill the `{name}` placeholders of a redirect destination's query string
/// and fragment, which have no segments: `?tag={tag}`. An absent optional
/// parameter is empty, and an absent required one leaves `None`.
fn fill_placeholders(text: &str, params: &[(String, String)]) -> Option<String> {
    let mut filled = String::new();
    let mut rest = text;

    while let Some(start) = rest.find('{') {
        let end = start + rest[start..].find('}')?;
        let placeholder = rest[start + 1..end].trim_start_matches('*');
        let (name, optional) = placeholder
            .strip_suffix('?')
            .map_or((placeholder, false), |name| (name, true));

        filled.push_str(&rest[..start]);
        match params.iter().find(|(key, _)| key == name) {
            Some((_, value)) => filled.push_str(&encode_segment(value)),
            None if optional => {}
            None => return None,
        }
        rest = &rest[end + 1..];
    }

    filled.push_str(rest);
    Some(filled)
}

/// A segment of a route's URI, in the router's syntax: static text, with
/// `{{` and `}}` for braces, then perhaps a parameter, which runs to the
/// segment's end: `{user}`, `user-{id}`, or the wildcard `{*path}`.
pub(super) struct Segment<'a> {
    text: String,
    pub(super) parameter: Option<&'a str>,
}

impl<'a> Segment<'a> {
    pub(super) fn parse(segment: &'a str) -> Self {
        let mut text = String::new();
        let mut characters = segment.char_indices().peekable();

        while let Some((index, character)) = characters.next() {
            match character {
                '{' | '}' if characters.next_if(|(_, next)| *next == character).is_some() => text.push(character),
                // The router only accepts a parameter at the segment's end...
                '{' => {
                    let parameter = segment[index + 1..].strip_suffix('}');
                    return Self { text, parameter };
                }
                _ => text.push(character),
            }
        }

        Self { text, parameter: None }
    }

    /// The parameter's name, without a wildcard's `*` or an optional `?`.
    pub(super) fn name(&self) -> Option<&'a str> {
        self.parameter
            .map(|parameter| parameter.trim_start_matches('*').trim_end_matches('?'))
    }
}

/// The routes of the application's route files.
#[derive(Default)]
pub struct RouteFiles {
    pub(crate) routes: Vec<(Option<Group>, Route)>,
    /// Fallback routes, at `{prefix}/{fallback}`, in the order they were added.
    pub(crate) fallbacks: Vec<(Option<Group>, Route)>,
}

/// One host's routes, with each route's place in registration order.
#[derive(Default)]
struct DomainRoutes {
    files: RouteFiles,
    orders: Vec<usize>,
    fallback_orders: Vec<usize>,
}

/// Validate the routes and compile them into an Axum router.
pub fn compile(
    files: RouteFiles,
    middleware: &MiddlewareConfig,
    boundary: &ResponseBoundary,
    public_path: &Path,
    assets: &Arc<Assets>,
) -> std::result::Result<(axum::Router, RouteTable), Vec<String>> {
    let (table, domains) = partition(files, middleware);

    let mut problems = Vec::new();
    let mut hosts = Vec::new();
    for (pattern, routes) in domains {
        match compile_host(pattern.as_deref(), routes, middleware, boundary, public_path, assets) {
            Ok(host) => hosts.push(host),
            Err(mut host_problems) => problems.append(&mut host_problems),
        }
    }
    if !problems.is_empty() {
        return Err(problems);
    }

    // The generic router also owns the final file/404 fallback when no domain applies...
    if hosts.iter().all(|host| host.domain.is_some()) {
        let no_routes = DomainRoutes::default();
        let generic = compile_host(None, no_routes, middleware, boundary, public_path, assets);
        hosts.push(generic.expect("a host without routes is valid"));
    }

    Ok((super::dispatch::router(hosts), table))
}

/// List every route in the table, and group them by domain. A later
/// fallback for the same domain and prefix replaces an earlier one.
fn partition(files: RouteFiles, middleware: &MiddlewareConfig) -> (RouteTable, IndexMap<Option<String>, DomainRoutes>) {
    let mut table = RouteTable::default();
    let mut domains: IndexMap<Option<String>, DomainRoutes> = IndexMap::new();

    for (order, (group, route)) in files.routes.into_iter().enumerate() {
        table.record(group, &route, middleware);
        let domain = domains.entry(route.domain.clone()).or_default();
        domain.files.routes.push((group, route));
        domain.orders.push(order);
    }

    let mut fallbacks = IndexMap::new();
    for (group, route) in files.fallbacks {
        fallbacks.insert((route.domain.clone(), route.uri.clone()), (group, route));
    }
    for (order, (group, route)) in fallbacks.into_values().enumerate() {
        table.record(group, &route, middleware);
        let domain = domains.entry(route.domain.clone()).or_default();
        domain.files.fallbacks.push((group, route));
        domain.fallback_orders.push(order);
    }

    (table, domains)
}

/// Validate a host's routes, then compile its router, along with the
/// paths and fallbacks dispatch selects it by.
fn compile_host(
    pattern: Option<&str>,
    routes: DomainRoutes,
    middleware: &MiddlewareConfig,
    boundary: &ResponseBoundary,
    public_path: &Path,
    assets: &Arc<Assets>,
) -> std::result::Result<super::dispatch::HostRoutes, Vec<String>> {
    let DomainRoutes {
        files,
        orders,
        fallback_orders,
    } = routes;
    let domain = pattern
        .map(Domain::parse)
        .transpose()
        .map_err(|error| vec![format!("domain `{}`: {error}", pattern.unwrap_or_default())])?;

    let mut problems = Vec::new();
    validate(&files.routes, domain.as_ref(), &mut problems);
    validate(&files.fallbacks, domain.as_ref(), &mut problems);
    if !problems.is_empty() {
        return Err(problems);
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
    for ((_, route), order) in files.fallbacks.iter().zip(fallback_orders) {
        match super::pattern::fallback_paths(&route.uri) {
            Ok(paths) => {
                if paths.is_empty() {
                    root_fallback = Some(order);
                }
                for path in paths {
                    if let Err(error) = fallbacks.insert(path, order) {
                        problems.push(format!("fallback `{}` can't be registered: {error}", route.uri));
                    }
                }
            }
            Err(error) => problems.push(format!("fallback `{}`: {error}", route.uri)),
        }
    }
    if !problems.is_empty() {
        return Err(problems);
    }

    Ok(super::dispatch::HostRoutes {
        domain,
        paths,
        fallbacks,
        root_fallback,
        router: compile_paths(files, middleware, boundary, public_path, Arc::clone(assets)),
    })
}

fn middleware_for_group(middleware: &MiddlewareConfig, group: Option<Group>) -> MiddlewareGroup {
    match group {
        Some(Group::Web) => middleware.web.clone(),
        Some(Group::Api) => middleware.api.clone(),
        None => MiddlewareGroup::new(),
    }
}

fn compile_paths(
    files: RouteFiles,
    middleware: &MiddlewareConfig,
    boundary: &ResponseBoundary,
    public_path: &Path,
    assets: Arc<Assets>,
) -> axum::Router {
    let mut by_uri: IndexMap<String, MethodRouter> = IndexMap::new();

    for (group, route) in files.routes {
        let group_middleware = middleware_for_group(middleware, group).without(&route.excluded);
        let uri = route.uri.clone();
        let compiled = compile_route(route, group, &group_middleware, boundary);

        // Routes for other methods on the same URI share one method router...
        for uri in super::pattern::paths(&uri).expect("validated route") {
            let method_router = by_uri.entry(uri).or_default();
            *method_router = std::mem::take(method_router).merge(compiled.clone());
        }
    }

    let mut router = axum::Router::new();
    for (uri, method_router) in by_uri {
        router = router.route(&uri, method_router);
    }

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
        let group_middleware = middleware_for_group(middleware, group).without(&route.excluded);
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
        // Axum adds Allow; OPTIONS returns it with a successful response instead of a 405...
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

    // Publish the route's limit before middleware can read the body...
    let limits = route.middleware.limits().or(group_middleware.limits());

    // Finish handler errors and files before route middleware inspect them...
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
                    if !limits.is_empty() {
                        parts.extensions.insert(RouteLimits(limits));
                    }

                    next.run(axum::extract::Request::from_parts(parts, body)).await
                }
            },
        ))
}

/// Check every route up front, collecting all problems with clear messages,
/// instead of failing on the first one deep inside the router.
fn validate(routes: &[(Option<Group>, Route)], domain: Option<&Domain>, problems: &mut Vec<String>) {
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
                .filter_map(|segment| Segment::parse(segment).name())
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
                && let Err(error) = matcher.insert(uri, ())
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
    fn fills_route_parameters(#[case] uri: &str, #[case] mut params: Params, #[case] expected: &str) {
        assert_eq!(fill(uri, &mut params).unwrap(), expected);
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
