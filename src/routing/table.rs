use std::any::TypeId;
use std::collections::{BTreeSet, HashMap};
use std::fmt::Write;
use std::panic::Location;
use std::path::Path;
use std::sync::Arc;

use axum::extract::rejection::RawPathParamsRejection;
use axum::extract::{FromRequestParts, RawPathParams};
use axum::middleware::Next;
use axum::response::IntoResponse;
use axum::routing::{MethodFilter, MethodRouter};
use http::{Method, StatusCode};
use indexmap::IndexMap;
use serde::Serialize;
use tower::ServiceExt;
use tower_http::services::ServeDir;

use super::assets::{Assets, ServeAssets};
use super::dispatch::DomainParams;
use super::domain::Domain;
use super::handler::{HandlerId, RouteHandler};
use super::router::{ANY, Route, Target, method_filter};
use super::url::{Params, encode_segment};
use crate::error::{Error, Result, abort};
use crate::exceptions::ResponseBoundary;
use crate::http::middleware::limits::{self, Limits, RouteLimits};
use crate::http::middleware::{MiddlewareConfig, MiddlewareGroup};
use crate::rate_limiter::Limiters;

/// The middleware group a route file's routes belong to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Group {
    Web,
    Api,
}

/// The route that matched the current request, available to middleware
/// and handlers through [`Request::current_route`](crate::http::Request::current_route).
#[derive(Debug, Clone)]
pub struct CurrentRoute {
    route: Arc<RouteIdentity>,
    params: Vec<(String, String)>,
}

#[derive(Debug)]
struct RouteIdentity {
    handler_type: Option<TypeId>,
    handler: String,
    uri: String,
    domain: Option<String>,
    group: Option<Group>,
    location: &'static Location<'static>,
}

impl CurrentRoute {
    /// The path of the route's handler, such as `app::http::handlers::users::show`.
    #[must_use]
    pub fn handler(&self) -> &str {
        &self.route.handler
    }

    /// Whether the route is handled by the given handler: `route.is(users::show)`.
    #[must_use]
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
    /// use laravel::http::Request;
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

    pub(crate) fn group(&self) -> Option<Group> {
        self.route.group
    }

    pub(crate) fn location(&self) -> &'static Location<'static> {
        self.route.location
    }
}

/// A route, as listed by `route:list`.
#[derive(Debug, Clone, Serialize)]
#[non_exhaustive]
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

        if let Some(handler) = route.target.handler_type() {
            self.handlers.entry(handler).or_default().push(self.routes.len());
        }
        self.routes.push(info);
    }

    pub(crate) fn destination(&self, handler: HandlerId, params: Params, root: &str) -> Result<Destination> {
        self.handler_destination(handler.type_id, handler.name, params, root)
    }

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
                    format!("no route's handler is `{name}`: {hint}"),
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
                let routes = destinations
                    .iter()
                    .map(|(uri, domain)| match domain {
                        Some(domain) => format!("{domain}{uri}"),
                        None => (*uri).clone(),
                    })
                    .collect::<Vec<_>>()
                    .join(", ");

                return Err(Error::msg(
                    500,
                    format!(
                        "`{handler_name}` handles more than one route ({routes}): give each its own handler, \
                         or make the others redirects with `route.redirect(..)`"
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
            .map_err(|param| Error::msg(500, format!("missing parameter `{param}` for `{handler_name}` ({uri})")))?;

        if let Some(unused) = params.positional.first() {
            return Err(Error::msg(
                500,
                format!("unused parameter `{unused}` for `{handler_name}` ({uri})"),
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
    pub(crate) fn url(self) -> String {
        let path = self
            .path
            .strip_prefix('/')
            .filter(|rest| rest.is_empty() || rest.starts_with('?'));
        format!("{}{}", self.root, path.unwrap_or(&self.path))
    }
}

/// Fill a URI's parameters, by name, then in order. Named parameters that
/// aren't in the URI become the query string. Unused positional parameters stay in `params`.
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
            path.push_str(&encode_text(&text));
            continue;
        };
        let (parameter, optional) = parameter
            .strip_suffix('?')
            .map_or((parameter, false), |name| (name, true));
        let (name, wildcard) = parameter
            .strip_prefix('*')
            .map_or((parameter, false), |name| (name, true));
        let value = params.take(name).filter(|value| !value.is_empty());
        if optional && value.is_none() {
            omitted.get_or_insert(name);
            continue;
        }
        if let Some(name) = omitted {
            return Err(name);
        }
        let value = value.ok_or(name)?;
        path.push('/');
        path.push_str(&encode_text(&text));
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
        path.push_str(&serde_urlencoded::to_string(&query).expect("string pairs are URL encodable"));
    }

    Ok(path)
}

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
                '{' => {
                    let parameter = segment[index + 1..].strip_suffix('}');
                    return Self { text, parameter };
                }
                _ => text.push(character),
            }
        }

        Self { text, parameter: None }
    }

    pub(super) fn name(&self) -> Option<&'a str> {
        self.parameter
            .map(|parameter| parameter.trim_start_matches('*').trim_end_matches('?'))
    }

    pub(super) fn encoded(&self) -> String {
        let mut encoded = encode_text(&self.text);
        if let Some(parameter) = self.parameter {
            let _ = write!(encoded, "{{{parameter}}}");
        }
        encoded
    }
}

/// Percent-encode a route's static text as browsers do in a path, with
/// uppercase hex. Other characters, including `%`, stay as written.
fn encode_text(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());

    for byte in text.bytes() {
        if byte <= b' ' || byte >= 0x7F || matches!(byte, b'"' | b'#' | b'<' | b'>' | b'?' | b'^' | b'`' | b'{' | b'}')
        {
            let _ = write!(encoded, "%{byte:02X}");
        } else {
            encoded.push(byte as char);
        }
    }

    encoded
}

#[derive(Default)]
pub struct RouteFiles {
    pub(crate) routes: Vec<(Option<Group>, Route)>,
    pub(crate) fallbacks: Vec<(Option<Group>, Route)>,
}

impl RouteFiles {
    /// A problem for each named rate limiter that a [`Throttle`](crate::http::middleware::Throttle)
    /// uses, on a route or in a middleware group, but that isn't defined.
    pub(crate) fn undefined_limiters(&self, middleware: &MiddlewareConfig, limiters: &Limiters) -> Vec<String> {
        let groups = [&middleware.global, &middleware.web, &middleware.api];
        let routes = self
            .routes
            .iter()
            .chain(&self.fallbacks)
            .map(|(_, route)| &route.middleware);
        let undefined: BTreeSet<&str> = groups
            .into_iter()
            .chain(routes)
            .flat_map(MiddlewareGroup::limiters)
            .filter(|name| !limiters.contains(name))
            .collect();

        undefined
            .into_iter()
            .map(|name| format!("rate limiter `{name}` is used by `Throttle::using` but isn't defined"))
            .collect()
    }
}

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

    if hosts.iter().all(|host| host.domain.is_some()) {
        let no_routes = DomainRoutes::default();
        let generic = compile_host(None, no_routes, middleware, boundary, public_path, assets);
        hosts.push(generic.expect("a host without routes is valid"));
    }

    Ok((super::dispatch::router(hosts), table))
}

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

        for uri in super::pattern::paths(&uri).expect("validated route") {
            let method_router = by_uri.entry(uri).or_default();
            *method_router = std::mem::take(method_router).merge(compiled.clone());
        }
    }

    let mut router = axum::Router::new();
    for (uri, method_router) in by_uri {
        router = router.route(&uri, method_router);
    }

    let mut fallback = axum::Router::new();
    let mut root_fallback = None;
    for (group, route) in files.fallbacks {
        let paths = super::pattern::fallback_paths(&route.uri).expect("validated fallback");
        let group_middleware = middleware_for_group(middleware, group).without(&route.excluded);
        let compiled = compile_route(route, group, &group_middleware, boundary);

        if paths.is_empty() {
            root_fallback = Some(compiled);
        } else {
            for path in paths {
                fallback = fallback.route(&path, compiled.clone());
            }
        }
    }
    let fallback =
        fallback.fallback_service(root_fallback.unwrap_or_else(|| axum::routing::get(not_found).fallback(not_found)));

    let static_files = ServeDir::new(public_path)
        .call_fallback_on_method_not_allowed(true)
        .fallback(ServeAssets { assets, fallback });

    router
        .fallback_service(axum::routing::any(move |request: axum::extract::Request| {
            let static_files = static_files.clone();
            async move {
                match crate::storage::web::serve(request).await {
                    Ok(response) => response,
                    Err(request) => static_files
                        .oneshot(request)
                        .await
                        .expect("file serving is infallible")
                        .into_response(),
                }
            }
        }))
        // Axum adds Allow, and OPTIONS returns it with a successful response instead of a 405...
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

fn compile_route(
    route: Route,
    group: Option<Group>,
    group_middleware: &MiddlewareGroup,
    boundary: &ResponseBoundary,
) -> MethodRouter {
    let identity = Arc::new(RouteIdentity {
        handler_type: route.target.handler_type(),
        handler: route.handler_name,
        uri: route.uri,
        domain: route.domain,
        group,
        location: route.location,
    });

    let limits = route.middleware.limits().or(group_middleware.limits());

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
            move |request: axum::extract::Request, next: Next| {
                with_current_route(request, next, Arc::clone(&identity), limits)
            },
        ))
}

async fn with_current_route(
    request: axum::extract::Request,
    next: Next,
    route: Arc<RouteIdentity>,
    limits: Limits,
) -> axum::response::Response {
    let (mut parts, body) = request.into_parts();
    let mut params: Vec<_> = match RawPathParams::from_request_parts(&mut parts, &()).await {
        Ok(params) => params
            .iter()
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect(),
        Err(RawPathParamsRejection::InvalidUtf8InPathParam(_)) => return abort(404).into_response(),
        Err(_) => Vec::new(),
    };

    if let Some(DomainParams(mut domain)) = parts.extensions.remove::<DomainParams>() {
        domain.append(&mut params);
        params = domain;
    }
    let span = tracing::Span::current();
    span.record("route", route.uri.as_str());
    span.record("http.route", route.uri.as_str());
    #[cfg(feature = "opentelemetry")]
    crate::foundation::opentelemetry::rename(&span, format!("{} {}", parts.method, route.uri));
    parts.extensions.insert(CurrentRoute { route, params });
    if !limits.is_empty() {
        parts.extensions.insert(RouteLimits(limits));
    }

    next.run(axum::extract::Request::from_parts(parts, body)).await
}

fn validate(routes: &[(Option<Group>, Route)], domain: Option<&Domain>, problems: &mut Vec<String>) {
    let mut matcher = matchit::Router::new();
    let mut methods_by_uri: IndexMap<String, Vec<(&Method, &str)>> = IndexMap::new();

    for (_, route) in routes {
        if let Some(problem) = &route.problem {
            problems.push(format!("`{}` ({}): {problem}", route.uri, route.handler_name));
            continue;
        }
        let paths = match super::pattern::paths(&route.uri) {
            Ok(paths) => paths,
            Err(error) => {
                problems.push(format!("`{}`: {error}", route.uri));
                continue;
            }
        };
        let path_parameters: Vec<_> = route
            .uri
            .split('/')
            .filter_map(|segment| Some((Segment::parse(segment).name()?, segment.ends_with("?}"))))
            .collect();
        if let Some(domain) = domain {
            for name in domain
                .parameters()
                .filter(|name| path_parameters.iter().any(|(path_name, _)| path_name == name))
            {
                problems.push(format!(
                    "`{}`: parameter `{name}` appears in both the domain and path",
                    route.uri
                ));
            }
        }
        if let Target::Redirect(destination) = &route.target {
            let domain_parameters = domain.into_iter().flat_map(Domain::parameters);
            let parameters: Vec<_> = domain_parameters
                .map(|name| (name, false))
                .chain(path_parameters)
                .collect();
            if let Err(error) = super::redirect::check(destination, &parameters) {
                problems.push(format!("`{}` redirects to `{destination}`: {error}", route.uri));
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
    #[case::escaped_braces("/{{hello}}/{id}", params(&["1"], &[]), "/%7Bhello%7D/1")]
    #[case::escaped_braces_before_a_parameter("/{{x}}-{id}", params(&["1"], &[]), "/%7Bx%7D-1")]
    #[case::non_ascii_text("/café/{id}", params(&["1"], &[]), "/caf%C3%A9/1")]
    #[case::sub_delimiters_and_percent_escapes("/@a:b+c/caf%C3%A9", params(&[], &[]), "/@a:b+c/caf%C3%A9")]
    #[case::dot_segment_values("/tags/{tag}", params(&[".."], &[]), "/tags/%2E%2E")]
    #[case::dot_segments_in_wildcards("/files/{*path}", params(&["./a/../b"], &[]), "/files/%2E/a/%2E%2E/b")]
    #[case::dots_within_a_segment("/files/{name}", params(&["...a.b"], &[]), "/files/...a.b")]
    fn fills_route_parameters(#[case] uri: &str, #[case] mut params: Params, #[case] expected: &str) {
        assert_eq!(fill(uri, &mut params).unwrap(), expected);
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
