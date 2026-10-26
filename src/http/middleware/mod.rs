//! Middleware: code that runs around the handling of a request, and the
//! framework's own middleware.

pub(crate) mod cache;
mod cors;
mod forgery;
pub(crate) mod hosts;
mod input;
pub(crate) mod limits;
mod proxies;
mod signature;
mod spoofing;
mod throttle;

use std::any::{TypeId, type_name};
use std::convert::Infallible;
use std::fmt;
use std::future::Future;
use std::sync::Arc;

use axum::response::IntoResponse;
use axum::routing::{MethodRouter, Route};
use tower::{Layer as TowerLayer, Service};

pub use self::cache::CacheHeaders;
pub use self::cors::HandleCors;
pub use self::forgery::PreventRequestForgery;
pub use self::hosts::TrustHosts;
pub use self::input::{ConvertEmptyStringsToNull, TrimStrings};
use self::limits::Limits;
pub use self::limits::{LimitBody, LimitUploads, TimedOut, Timeout};
pub(crate) use self::proxies::TrustedClient;
pub use self::proxies::{InvalidProxy, TrustProxies};
pub use self::signature::ValidateSignature;
pub use self::spoofing::SpoofMethods;
pub use self::throttle::Throttle;
use super::request::Request;
use super::response::Response;
use crate::cookie::EncryptCookies;
use crate::error::Result;
use crate::session::StartSession;

/// Request middleware wrapping the next handler.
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
/// Middleware are attached by value, so parameters are fields and the
/// compiler checks them: `.middleware(Throttle::per_minute(60))`. Middleware
/// without parameters is usually simpler as an async function marked with
/// [`#[middleware]`](macro@crate::http::middleware). Any tower layer can be used as
/// middleware too, with [`layer`].
pub trait Middleware: Send + Sync + 'static {
    /// Handle the request, usually by passing it to `next`. The exception
    /// handler renders errors.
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

/// The rest of the middleware stack, and the handler.
pub struct Next(axum::middleware::Next);

impl Next {
    /// Pass the request on, and get the response.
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
    /// The named rate limiter a [`Throttle`] uses, checked when the application starts.
    limiter: Option<String>,
    route: Arc<ApplyToRoute>,
    router: Arc<ApplyToRouter>,
}

/// An ordered list of middleware. The first runs first, wrapping the rest.
///
/// Groups are values: build one and attach it anywhere middleware go.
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

    /// Add middleware to the end of the group, returning it for chaining.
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

    /// Remove middleware of the given type: a [`Middleware`], or a tower
    /// layer by its own type, such as `CorsLayer`, or as `Layer<CorsLayer>`.
    pub fn remove<M: 'static>(&mut self) -> &mut Self {
        self.entries.retain(|entry| !entry.ids.contains(&TypeId::of::<M>()));
        self
    }

    pub(crate) fn without(&self, excluded: &[TypeId]) -> Self {
        let mut group = self.clone();
        group
            .entries
            .retain(|entry| !entry.ids.iter().any(|id| excluded.contains(id)));
        group
    }

    /// Replace the middleware of the same type, keeping its position. A
    /// group without one is left as it is.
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

    /// The type names of the middleware, in order.
    pub fn names(&self) -> impl ExactSizeIterator<Item = &'static str> {
        self.entries.iter().map(|entry| entry.name)
    }

    /// Whether the group is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The named rate limiters the group's [`Throttle`] middleware use.
    pub(crate) fn limiters(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().filter_map(|entry| entry.limiter.as_deref())
    }

    pub(crate) fn limits(&self) -> Limits {
        self.entries
            .iter()
            .rev()
            .fold(Limits::default(), |closest, entry| closest.or(entry.limits))
    }

    pub(crate) fn apply_to_route(&self, mut route: MethodRouter) -> MethodRouter {
        // Layers wrap what came before, so the first middleware goes on last...
        for entry in self.entries.iter().rev() {
            route = (entry.route)(route);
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

/// Conversion into a [`MiddlewareGroup`]: implemented for [`Middleware`],
/// groups, tower layers wrapped with [`layer`], and tuples of these.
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
    pub(crate) fn of<M: Middleware>(middleware: M, ids: [TypeId; 2], name: &'static str) -> Self {
        let limits = Limits::of(&middleware);
        let limiter = (&middleware as &dyn std::any::Any)
            .downcast_ref::<Throttle>()
            .and_then(Throttle::limiter)
            .map(str::to_owned);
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
                limits,
                limiter,
                route: Arc::new(move |route| route.route_layer(axum::middleware::from_fn(for_route.clone()))),
                router: Arc::new(move |router| router.layer(axum::middleware::from_fn(handle.clone()))),
            }],
        }
    }
}

/// A tower layer, used as middleware. Create one with [`layer`].
#[derive(Debug, Clone)]
pub struct Layer<L>(L);

/// Use a tower layer, such as `tower_http::cors::CorsLayer` or
/// `tower_sessions::SessionManagerLayer`, as middleware.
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
                limiter: None,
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

/// The application's middleware: global middleware, which runs on every
/// request, and the `web` and `api` groups, which run on the routes of the
/// web and API route files.
///
/// The default middleware are:
///
/// - global, in order: [`TrustHosts`], [`HandleCors`], [`SpoofMethods`],
///   [`TrimStrings`] and [`ConvertEmptyStringsToNull`], after
///   [`TrustProxies`], which runs first of all;
/// - `web`: [`EncryptCookies`], [`StartSession`] and [`PreventRequestForgery`].
///
/// Every route also has a [`LimitBody`] of 2 MB for a body read into memory,
/// a [`LimitUploads`] of 16 MB for a multipart form, and a [`Timeout`] of 30
/// seconds, unless middleware set others.
///
/// Customize a default with [`MiddlewareConfig::replace`], or drop it with
/// [`MiddlewareConfig::remove`]:
///
/// ```
/// use laravel::http::middleware::{MiddlewareConfig, PreventRequestForgery, TrimStrings};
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
        }
    }
}

impl MiddlewareConfig {
    /// Trust `X-Forwarded-*` headers from the given proxies: IP addresses,
    /// networks such as `10.0.0.0/8`, or `*` for any. Without trusted
    /// proxies, the headers are ignored.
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

    /// Trust `X-Forwarded-*` headers from the given proxies, as
    /// [`trust_proxies`](Self::trust_proxies) does, or return an error rather than panic when one
    /// of them isn't an IP address or network. After an error, the trusted proxies stay as they
    /// were.
    ///
    /// ```
    /// use laravel::http::middleware::MiddlewareConfig;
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

    /// Replace the default middleware of the same type, wherever it is: in
    /// the global middleware and both groups.
    pub fn replace(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        let replacement = middleware.into_group();

        for group in [&mut self.global, &mut self.web, &mut self.api] {
            group.replace(replacement.clone());
        }
        self
    }

    /// Remove middleware of the given type from every group.
    pub fn remove<M: 'static>(&mut self) -> &mut Self {
        for group in [&mut self.global, &mut self.web, &mut self.api] {
            group.remove::<M>();
        }
        self
    }

    /// Add global middleware, which runs last of the global middleware.
    pub fn append(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        self.global.append(middleware);
        self
    }

    /// Add global middleware, which runs first.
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
