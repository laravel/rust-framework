//! The middleware pipeline: the `Middleware` trait, groups, and the application's middleware config.

use std::any::{TypeId, type_name};
use std::convert::Infallible;
use std::fmt;
use std::future::Future;
use std::sync::Arc;

use axum::response::IntoResponse;
use axum::routing::{MethodRouter, Route};
use tower::{Layer as TowerLayer, Service};

use super::limits::Limits;
use super::{
    ConvertEmptyStringsToNull, HandleCors, InvalidProxy, PreventRequestForgery, SpoofMethods, TrimStrings, TrustHosts,
    TrustProxies,
};
use crate::cookie::EncryptCookies;
use crate::error::Result;
use crate::http::{Request, Response};
use crate::session::StartSession;

/// Code that runs around a request's handler, written as a type.
///
/// `handle` receives the request and the rest of the stack as [`Next`]. It may pass the request
/// on, change it first, change the response after, or return its own response without calling
/// `next`. An error it returns becomes the response, rendered by the exception handler.
///
/// ```
/// use laravel::http::{Middleware, Next, Request, Response};
///
/// struct EnsureJson;
///
/// impl Middleware for EnsureJson {
///     async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
///         laravel::abort_unless(request.wants_json(), 406)?;
///
///         Ok(next.run(request).await)
///     }
/// }
/// ```
///
/// You attach middleware by value, so its parameters are fields that the compiler checks, as in
/// `.middleware(`[`Throttle::new(Limit::per_minute(60))`](super::Throttle::new)`)`. For middleware
/// that's a single function, [`#[middleware]`](macro@crate::http::middleware) writes this impl
/// for you. To use a tower layer as middleware, wrap it with [`layer`].
pub trait Middleware: Send + Sync + 'static {
    /// Handle the request, usually by passing it to `next` and returning its response.
    ///
    /// # Errors
    ///
    /// An error skips the rest of the stack, and the exception handler renders it as the
    /// response.
    fn handle(&self, request: Request, next: Next) -> impl Future<Output = Result<Response>> + Send;
}

/// Extract one of a middleware function's leading arguments from the request, as a handler's
/// arguments are. A rejection becomes the response, without running the rest.
#[doc(hidden)]
pub async fn __extract<T>(request: &mut Request) -> std::result::Result<T, Box<Response>>
where
    T: axum::extract::FromRequestParts<()>,
{
    T::from_request_parts(request.parts_mut(), &())
        .await
        .map_err(|rejection| Box::new(Response::from_http(rejection.into_response())))
}

/// What a middleware function may return: a `Response`, or a `laravel::Result<Response>`.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a middleware function's result",
    label = "return `Response` or `laravel::Result<Response>`",
    note = "pass the request on with `next.run(request).await`, which returns the `Response`"
)]
pub trait __MiddlewareResult {
    fn into_result(self) -> Result<Response>;
}

impl __MiddlewareResult for Response {
    fn into_result(self) -> Result<Response> {
        Ok(self)
    }
}

impl __MiddlewareResult for Result<Response> {
    fn into_result(self) -> Result<Response> {
        self
    }
}

/// The rest of the middleware stack and the route's handler, passed to [`Middleware::handle`].
pub struct Next(pub(super) axum::middleware::Next);

impl Next {
    /// Pass the request to the rest of the stack, and return its response.
    ///
    /// An error later in the stack has already been rendered, so the response may be an error
    /// page.
    pub async fn run(self, request: Request) -> Response {
        Response::from_http(self.0.run(request.into_http()).await)
    }
}

impl fmt::Debug for Next {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Next")
    }
}

type ApplyToRoute = dyn Fn(MethodRouter) -> MethodRouter + Send + Sync;
type ApplyToRouter = dyn Fn(axum::Router) -> axum::Router + Send + Sync;

#[derive(Clone)]
struct Entry {
    ids: [TypeId; 2],
    name: &'static str,
    limits: Limits,
    route: Arc<ApplyToRoute>,
    router: Arc<ApplyToRouter>,
}

/// An ordered list of middleware. The first runs first, wrapping the rest.
///
/// A group is a value you attach anywhere middleware go, such as a route, a route group, or
/// [`MiddlewareConfig::web`]:
///
/// ```
/// # use laravel::http::{Middleware, MiddlewareGroup, Next, Request, Response};
/// # struct Authenticate;
/// # impl Middleware for Authenticate {
/// #     async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> { Ok(next.run(request).await) }
/// # }
/// # struct EnsureAdmin;
/// # impl Middleware for EnsureAdmin {
/// #     async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> { Ok(next.run(request).await) }
/// # }
/// fn admin() -> MiddlewareGroup {
///     MiddlewareGroup::new().with(Authenticate).with(EnsureAdmin)
/// }
/// ```
#[derive(Clone, Default)]
pub struct MiddlewareGroup {
    entries: Vec<Entry>,
}

impl MiddlewareGroup {
    /// An empty group.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add middleware to the end of the group, and return the group.
    #[must_use]
    pub fn with(mut self, middleware: impl IntoMiddleware) -> Self {
        self.append(middleware);
        self
    }

    /// Add middleware to the end of the group, so it runs last.
    pub fn append(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        self.entries.extend(middleware.into_group().entries);
        self
    }

    /// Add middleware to the start of the group, so it runs first.
    pub fn prepend(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        self.entries.splice(0..0, middleware.into_group().entries);
        self
    }

    /// Remove every middleware of the given type: a [`Middleware`], or a tower layer named by its
    /// own type, such as `CorsLayer`, or as `Layer<CorsLayer>`.
    pub fn remove<M: 'static>(&mut self) -> &mut Self {
        self.entries.retain(|entry| !entry.ids.contains(&TypeId::of::<M>()));
        self
    }

    /// The group's middleware of these types, in the group's order.
    pub(crate) fn only(&self, included: &[TypeId]) -> Self {
        let mut group = self.clone();
        group
            .entries
            .retain(|entry| entry.ids.iter().any(|id| included.contains(id)));
        group
    }

    pub(crate) fn without(&self, excluded: &[TypeId]) -> Self {
        let mut group = self.clone();
        group
            .entries
            .retain(|entry| !entry.ids.iter().any(|id| excluded.contains(id)));
        group
    }

    /// Replace the middleware of the same type, keeping its position. A group without one stays
    /// as it is.
    pub fn replace(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        let replacement = middleware.into_group().entries;
        let is_replaced = |entry: &Entry| replacement.iter().any(|new| new.ids[0] == entry.ids[0]);

        if let Some(index) = self.entries.iter().position(is_replaced) {
            self.entries.retain(|entry| !is_replaced(entry));
            self.entries.splice(index..index, replacement);
        }
        self
    }

    /// Whether the group has middleware of the given type: a [`Middleware`],
    /// or a tower layer by its own type or as `Layer<L>`.
    #[must_use]
    pub fn contains<M: 'static>(&self) -> bool {
        self.entries.iter().any(|entry| entry.ids.contains(&TypeId::of::<M>()))
    }

    /// The full type names of the middleware, such as `laravel::http::middleware::TrimStrings`,
    /// in the order they run.
    pub fn names(&self) -> impl ExactSizeIterator<Item = &'static str> {
        self.entries.iter().map(|entry| entry.name)
    }

    /// Whether the group is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn limits(&self) -> Limits {
        self.entries
            .iter()
            .rev()
            .fold(Limits::default(), |closest, entry| closest.or(entry.limits))
    }

    pub(crate) fn apply_to_route(
        &self,
        mut route: MethodRouter,
        boundary: &crate::exceptions::ResponseBoundary,
    ) -> MethodRouter {
        // Layers wrap what came before, so the first middleware goes on last...
        // Each middleware's error is rendered with the request as that middleware received it...
        for entry in self.entries.iter().rev() {
            route = (entry.route)(route).route_layer(boundary.clone());
        }
        route
    }

    /// Wrap a whole router in the group's middleware, which runs before
    /// routing, so it may change what's routed, such as the method.
    ///
    /// Axum runs a router's own layers after routing, so the router becomes
    /// the fallback of an outer one, whose layers wrap all of it.
    pub(crate) fn apply_to_router(&self, router: axum::Router) -> axum::Router {
        let mut router = axum::Router::new().fallback_service(router);

        for entry in self.entries.iter().rev() {
            router = (entry.router)(router);
        }

        // Publish the limits before any of the group's middleware can read the body, wherever it is...
        let limits = self.limits();
        if limits.is_empty() {
            return router;
        }

        router.layer(axum::middleware::from_fn(
            move |mut request: axum::extract::Request, next: axum::middleware::Next| async move {
                limits.publish(request.extensions_mut());
                next.run(request).await
            },
        ))
    }
}

impl fmt::Debug for MiddlewareGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.names()).finish()
    }
}

/// Anything you can attach as middleware: a [`Middleware`], a [`MiddlewareGroup`], a tower layer
/// wrapped with [`layer`], a limit such as [`LimitBody`](super::LimitBody), or a tuple of up to
/// six of these, which run in order.
pub trait IntoMiddleware {
    /// Convert into a group.
    fn into_group(self) -> MiddlewareGroup;
}

impl IntoMiddleware for MiddlewareGroup {
    fn into_group(self) -> MiddlewareGroup {
        self
    }
}

impl<M: Middleware> IntoMiddleware for M {
    fn into_group(self) -> MiddlewareGroup {
        MiddlewareGroup::of(self, [TypeId::of::<M>(); 2], type_name::<M>())
    }
}

impl MiddlewareGroup {
    /// A limit, which routing reads instead of running it.
    pub(super) fn of_limits<M: 'static>(limits: Limits) -> Self {
        Self {
            entries: vec![Entry {
                ids: [TypeId::of::<M>(); 2],
                name: type_name::<M>(),
                limits,
                route: Arc::new(|route| route),
                router: Arc::new(|router| router),
            }],
        }
    }

    pub(crate) fn of<M: Middleware>(middleware: M, ids: [TypeId; 2], name: &'static str) -> Self {
        let middleware = Arc::new(middleware);

        let handle = move |request: axum::extract::Request, next: axum::middleware::Next| {
            let middleware = Arc::clone(&middleware);

            async move {
                match middleware.handle(Request::from_http(request), Next(next)).await {
                    Ok(response) => response.into_http(),
                    Err(error) => error.into_response(),
                }
            }
        };

        let for_route = handle.clone();

        Self {
            entries: vec![Entry {
                ids,
                name,
                limits: Limits::default(),
                route: Arc::new(move |route| route.route_layer(axum::middleware::from_fn(for_route.clone()))),
                router: Arc::new(move |router| router.layer(axum::middleware::from_fn(handle.clone()))),
            }],
        }
    }
}

/// A tower layer used as middleware. Create one with [`layer`].
#[derive(Debug, Clone)]
pub struct Layer<L>(L);

/// Use a tower layer, such as `tower_http::compression::CompressionLayer`, as middleware.
///
/// The layer's service must not fail: its error type is `Infallible`, as it is for the layers in
/// `tower_http`.
///
/// ```
/// use laravel::http::layer;
/// use laravel::routing::Router;
/// use tower_http::cors::CorsLayer;
///
/// fn routes(route: &mut Router) {
///     route.get("/status", || async { "Up" }).middleware(layer(CorsLayer::permissive()));
/// }
/// ```
pub const fn layer<L>(layer: L) -> Layer<L> {
    Layer(layer)
}

impl<L> IntoMiddleware for Layer<L>
where
    L: TowerLayer<Route> + Clone + Send + Sync + 'static,
    L::Service: Service<axum::extract::Request, Error = Infallible> + Clone + Send + Sync + 'static,
    <L::Service as Service<axum::extract::Request>>::Response: IntoResponse + 'static,
    <L::Service as Service<axum::extract::Request>>::Future: Send + 'static,
{
    fn into_group(self) -> MiddlewareGroup {
        let for_route = self.0.clone();
        let for_router = self.0;

        MiddlewareGroup {
            entries: vec![Entry {
                ids: [TypeId::of::<L>(), TypeId::of::<Self>()],
                name: type_name::<L>(),
                limits: Limits::default(),
                route: Arc::new(move |route| route.route_layer(for_route.clone())),
                router: Arc::new(move |router| router.layer(for_router.clone())),
            }],
        }
    }
}

macro_rules! tuple_middleware {
    ($($name:ident),+) => {
        impl<$($name: IntoMiddleware),+> IntoMiddleware for ($($name,)+) {
            #[expect(non_snake_case, reason = "the bindings reuse the type parameters' names")]
            fn into_group(self) -> MiddlewareGroup {
                let ($($name,)+) = self;
                let mut group = MiddlewareGroup::new();
                $( group.append($name); )+
                group
            }
        }
    };
}

tuple_middleware!(A);
tuple_middleware!(A, B);
tuple_middleware!(A, B, C);
tuple_middleware!(A, B, C, D);
tuple_middleware!(A, B, C, D, E);
tuple_middleware!(A, B, C, D, E, F);

/// The application's middleware: the global middleware, which runs on every request before
/// routing, and the `web` and `api` groups, which run on the routes of the web and API route
/// files.
///
/// Before any middleware, the kernel applies the [trusted proxies](Self::trust_proxies). The
/// default middleware are:
///
/// - Global, in order: [`TrustHosts`], [`HandleCors`], [`SpoofMethods`], [`TrimStrings`], and
///   [`ConvertEmptyStringsToNull`].
/// - `web`, in order: [`EncryptCookies`], [`StartSession`], and [`PreventRequestForgery`].
/// - `api`: none.
///
/// Every route also has a [`LimitBody`](super::LimitBody) of 2 MB for a body read into memory,
/// a [`LimitUploads`](super::LimitUploads) of 16 MB for a multipart form, and a
/// [`Timeout`](super::Timeout) of 30 seconds, unless middleware sets others.
///
/// Customize a default with [`replace`](Self::replace), or drop it with
/// [`remove`](Self::remove):
///
/// ```
/// use laravel::http::MiddlewareConfig;
/// use laravel::http::middleware::{PreventRequestForgery, TrimStrings};
///
/// fn configure(middleware: &mut MiddlewareConfig) {
///     middleware.trust_proxies(["10.0.0.0/8"]);
///     middleware.replace(PreventRequestForgery::new().except(["webhooks/*"]));
///     middleware.remove::<TrimStrings>();
/// }
/// ```
#[derive(Debug, Clone)]
pub struct MiddlewareConfig {
    pub(crate) global: MiddlewareGroup,
    pub(crate) web: MiddlewareGroup,
    pub(crate) api: MiddlewareGroup,
    pub(crate) proxies: TrustProxies,
    pub(crate) stateful_api: bool,
}

impl Default for MiddlewareConfig {
    fn default() -> Self {
        Self {
            global: MiddlewareGroup::new()
                .with(TrustHosts::default())
                .with(HandleCors::default())
                .with(SpoofMethods)
                .with(TrimStrings::default())
                .with(ConvertEmptyStringsToNull::default()),
            web: MiddlewareGroup::new()
                .with(EncryptCookies::default())
                .with(StartSession)
                .with(PreventRequestForgery::default()),
            api: MiddlewareGroup::new(),
            proxies: TrustProxies::default(),
            stateful_api: false,
        }
    }
}

impl MiddlewareConfig {
    /// Trust `X-Forwarded-*` and `Forwarded` headers from the given proxies: IP addresses,
    /// networks such as `10.0.0.0/8`, or `*` for any.
    ///
    /// The kernel removes those headers from requests that come from any other address, and
    /// reads the client's address from the nearest `X-Forwarded-For` entry that isn't a trusted
    /// proxy. An application that never calls this trusts no proxies, except on Laravel Cloud,
    /// where it trusts every proxy.
    ///
    /// # Panics
    ///
    /// Panics when a proxy isn't an IP address or network. For a list you don't control, such
    /// as one read from the environment, use [`try_trust_proxies`](Self::try_trust_proxies).
    #[track_caller]
    pub fn trust_proxies<I, S>(&mut self, proxies: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.proxies = TrustProxies::at(proxies);
        self
    }

    /// Trust proxies as [`trust_proxies`](Self::trust_proxies) does, but return an error instead
    /// of panicking when one isn't an IP address or network. After an error, the trusted proxies
    /// stay as they were.
    ///
    /// ```
    /// use laravel::http::MiddlewareConfig;
    ///
    /// fn configure(middleware: &mut MiddlewareConfig, proxies: &str) {
    ///     if let Err(error) = middleware.try_trust_proxies(proxies.split(',')) {
    ///         tracing::warn!("trusting no proxies: {error}");
    ///     }
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails with the first proxy that isn't an IP address or network.
    pub fn try_trust_proxies<I, S>(&mut self, proxies: I) -> Result<&mut Self, InvalidProxy>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.proxies = TrustProxies::try_at(proxies)?;
        Ok(self)
    }

    /// Trust requests for these hosts only, instead of the host in
    /// `APP_URL` and its subdomains: names such as `example.com`, or
    /// `*.example.com` for every subdomain. See [`TrustHosts`].
    pub fn trust_hosts<I, S>(&mut self, hosts: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.replace(TrustHosts::only(hosts))
    }

    /// Replace the middleware of the same type wherever it is, in the global middleware and in
    /// both groups, keeping its position.
    pub fn replace(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        let replacement = middleware.into_group();

        for group in [&mut self.global, &mut self.web, &mut self.api] {
            group.replace(replacement.clone());
        }
        self
    }

    /// Remove middleware of the given type from the global middleware and both groups.
    pub fn remove<M: 'static>(&mut self) -> &mut Self {
        for group in [&mut self.global, &mut self.web, &mut self.api] {
            group.remove::<M>();
        }
        self
    }

    /// Add middleware to the end of the global middleware, so it runs after the others.
    pub fn append(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        self.global.append(middleware);
        self
    }

    /// Add middleware to the start of the global middleware, so it runs before the others.
    pub fn prepend(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        self.global.prepend(middleware);
        self
    }

    /// Configure the `web` group, for routes with sessions, cookies and pages.
    pub fn web(&mut self, configure: impl FnOnce(&mut MiddlewareGroup)) -> &mut Self {
        configure(&mut self.web);
        self
    }

    /// Configure the `api` group, for stateless API routes.
    pub fn api(&mut self, configure: impl FnOnce(&mut MiddlewareGroup)) -> &mut Self {
        configure(&mut self.api);
        self
    }

    /// Give `api` routes a session for requests from the application's own frontend, such as a
    /// single-page app that logs in through the `web` group, so [`Auth`](crate::auth::Auth) finds
    /// its user by the session cookie instead of a token.
    ///
    /// A request gets a session when it carries the session or remember cookie, has no
    /// `Authorization` header, and its browser doesn't mark it `Sec-Fetch-Site: cross-site`. It then
    /// runs the `web` group's [`EncryptCookies`], [`StartSession`], and [`PreventRequestForgery`],
    /// as configured there, before the `api` group's middleware. Other requests run without a
    /// session, and authenticate with a
    /// [personal access token](crate::auth::PersonalAccessToken).
    ///
    /// ```
    /// use laravel::http::MiddlewareConfig;
    /// use laravel::http::middleware::PreventRequestForgery;
    ///
    /// fn configure(middleware: &mut MiddlewareConfig) {
    ///     middleware.stateful_api();
    ///     middleware.replace(PreventRequestForgery::new().allow_same_site());
    /// }
    /// ```
    pub fn stateful_api(&mut self) -> &mut Self {
        self.stateful_api = true;
        self
    }
}

#[cfg(test)]
mod tests {
    use tower::layer::util::Identity;

    use super::*;
    use crate::http::middleware::{ConvertEmptyStringsToNull, TrimStrings};

    fn group() -> MiddlewareGroup {
        MiddlewareGroup::new()
            .with(TrimStrings::default())
            .with(layer(Identity::new()))
            .with(ConvertEmptyStringsToNull::default())
    }

    #[test]
    fn removes_middleware_by_type() {
        let mut group = group();
        group.remove::<TrimStrings>();

        assert_eq!(group.names().len(), 2);
        assert!(!group.contains::<TrimStrings>());
    }

    #[test]
    fn removes_layers_by_their_own_type() {
        let mut group = group();
        group.remove::<Identity>();

        assert!(!group.contains::<Identity>());
    }

    #[test]
    fn removes_layers_as_layer() {
        let mut group = group();
        group.remove::<Layer<Identity>>();

        assert!(!group.names().any(|name| name == type_name::<Identity>()));
    }

    #[test]
    fn replaces_middleware_in_place() {
        let mut group = group();
        group.replace(TrimStrings::except(["secret"]));

        assert_eq!(group.names().next(), Some(type_name::<TrimStrings>()));
    }

    #[test]
    fn replaces_layers() {
        let mut group = group();
        group.replace(layer(Identity::new()));

        assert_eq!(group.names().len(), 3);
        assert!(group.contains::<Identity>());
    }

    #[test]
    fn replacing_missing_middleware_changes_nothing() {
        let mut group = MiddlewareGroup::new().with(TrimStrings::default());

        group.replace(ConvertEmptyStringsToNull::default());

        assert!(!group.contains::<ConvertEmptyStringsToNull>());
    }
}
