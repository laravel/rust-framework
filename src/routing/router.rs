use std::any::TypeId;
use std::fmt;
use std::panic::Location;

use super::handler::{Handler, HandlerId};
use axum::Extension;
use axum::routing::{MethodFilter, MethodRouter};
use http::{Method, StatusCode};

use super::redirect;
use super::resource::{Resource, ResourceRoutes};
use super::table::{CurrentRoute, Group};
use crate::head::Head;
use crate::http::redirect::Redirect;
use crate::http::{IntoMiddleware, MiddlewareGroup};

/// Registers routes. Route files are functions that receive a `Router`:
///
/// ```
/// use laravel::routing::Router;
///
/// async fn home() -> &'static str { "Welcome" }
/// async fn show_user() -> &'static str { "A user" }
/// async fn dashboard() -> &'static str { "Dashboard" }
///
/// pub fn routes(route: &mut Router) {
///     route.get("/", home);
///     route.get("/users/{user}", show_user);
///
///     route.prefix("/admin").group(|route| {
///         route.get("/", dashboard);
///     });
/// }
/// ```
///
/// Handlers are async functions whose arguments are extractors, such as
/// [`Request`](crate::http::Request), and whose return value is a response.
/// A route's handler identifies it: [`route(show_user, 1)`](crate::url::route)
/// is the URL of the route that `show_user` handles.
///
/// Write URIs as readable text. The router percent-encodes their static text the way browsers
/// do, so `/café` matches `/caf%C3%A9`, and links use the encoded form. To match literal braces,
/// write `{{` and `}}`, so `/{{draft}}` matches `/%7Bdraft%7D`.
///
/// A parameter ends its segment, though text may come before it, so `/users/user-{id}` is a
/// valid URI and `/posts/{post}.html` isn't. Routing ignores a request's trailing slash, so
/// `/users/` reaches the `/users` route.
///
/// A parameter that binds a [model](crate::model) may name the field to find it by after a colon,
/// as `/posts/{post:slug}` does. The parameter is still `post`, and a model fills it with its
/// `slug` when you build the URL.
///
/// Optional parameters, such as `{page?}`, must be whole segments at the end of the URI. A route
/// with optional parameters is one route for URL generation and `route:list`, so registering
/// another route for one of its paths and the same method is an error.
///
/// The application checks its routes when it starts, and fails to start if two routes share a
/// method, domain, and URI, or if the router can't tell two URIs apart.
///
/// A request that matches no route and no file in `public/` reaches the
/// [`fallback`](Self::fallback), or gets a `404`. A request with the wrong method for a route
/// gets a `405` with an `Allow` header listing the route's methods. An `OPTIONS` request to a
/// route that doesn't handle `OPTIONS` gets that `Allow` header with a `200`.
#[derive(Debug, Default)]
pub struct Router {
    routes: Vec<Route>,
    fallbacks: Vec<Route>,
    attributes: Attributes,
}

#[derive(Debug, Clone, Default)]
struct Attributes {
    prefix: String,
    domain: Option<String>,
    middleware: MiddlewareGroup,
    head: Head,
    excluded: Vec<TypeId>,
    scoped_bindings: ScopedBindings,
}

/// Which nested model bindings of a route must belong to the model of the parameter before them,
/// as `/users/{user}/posts/{post:slug}` finds only the user's posts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ScopedBindings {
    /// Only bindings with a custom key, such as `{post:slug}`.
    #[default]
    CustomKeys,
    /// Every nested binding: [`Route::scope_bindings`].
    All,
    /// None, not even those with a custom key: [`Route::without_scoped_bindings`].
    None,
}

impl Router {
    /// Register a route for `GET` and `HEAD` requests.
    #[track_caller]
    pub fn get<H, T>(&mut self, uri: &str, handler: H) -> &mut Route
    where
        H: Handler<T>,
        T: 'static,
    {
        self.on(&[Method::GET], uri, handler)
    }

    /// Register a route for `POST` requests.
    #[track_caller]
    pub fn post<H, T>(&mut self, uri: &str, handler: H) -> &mut Route
    where
        H: Handler<T>,
        T: 'static,
    {
        self.on(&[Method::POST], uri, handler)
    }

    /// Register a route for `PUT` requests.
    #[track_caller]
    pub fn put<H, T>(&mut self, uri: &str, handler: H) -> &mut Route
    where
        H: Handler<T>,
        T: 'static,
    {
        self.on(&[Method::PUT], uri, handler)
    }

    /// Register a route for `PATCH` requests.
    #[track_caller]
    pub fn patch<H, T>(&mut self, uri: &str, handler: H) -> &mut Route
    where
        H: Handler<T>,
        T: 'static,
    {
        self.on(&[Method::PATCH], uri, handler)
    }

    /// Register a route for `DELETE` requests.
    #[track_caller]
    pub fn delete<H, T>(&mut self, uri: &str, handler: H) -> &mut Route
    where
        H: Handler<T>,
        T: 'static,
    {
        self.on(&[Method::DELETE], uri, handler)
    }

    /// Register a route for `OPTIONS` requests.
    #[track_caller]
    pub fn options<H, T>(&mut self, uri: &str, handler: H) -> &mut Route
    where
        H: Handler<T>,
        T: 'static,
    {
        self.on(&[Method::OPTIONS], uri, handler)
    }

    /// Register a route for `GET`, `HEAD`, `POST`, `PUT`, `PATCH`, `DELETE`, and `OPTIONS` requests.
    #[track_caller]
    pub fn any<H, T>(&mut self, uri: &str, handler: H) -> &mut Route
    where
        H: Handler<T>,
        T: 'static,
    {
        self.on(ANY, uri, handler)
    }

    /// Register a route for the given methods.
    ///
    /// The router supports `GET`, `HEAD`, `POST`, `PUT`, `PATCH`, `DELETE`, `OPTIONS`, `TRACE`,
    /// and `CONNECT`. The application fails to start if `methods` is empty or holds another
    /// method.
    #[track_caller]
    pub fn on<H, T>(&mut self, methods: &[Method], uri: &str, handler: H) -> &mut Route
    where
        H: Handler<T>,
        T: 'static,
    {
        let route = self.handler_route(methods, uri, handler);
        self.push(route)
    }

    /// Register a [resource](Resource)'s routes under its name, such as `photos`, or
    /// `photos.comments` for comments on a photo.
    ///
    /// Each action the resource handles gets its conventional route. The
    /// [`resource!`](crate::routing::resource) macro calls this with a module's handlers:
    ///
    /// ```
    /// use laravel::routing::{Resource, Router};
    /// # mod photos {
    /// #     pub async fn list() {}
    /// #     pub async fn view() {}
    /// # }
    ///
    /// fn routes(route: &mut Router) {
    ///     // GET /photos and GET /photos/{photo}...
    ///     route.resource("photos", Resource::new().index(photos::list).show(photos::view));
    /// }
    /// ```
    ///
    /// The parameter naming one resource is the singular of its segment, `{photo}` for `photos`.
    pub fn resource(&mut self, name: &str, resource: Resource) -> ResourceRoutes<'_> {
        ResourceRoutes::register(self, name, resource)
    }

    /// A route for the handler, with the group's attributes, that isn't registered yet.
    #[track_caller]
    pub(super) fn handler_route<H, T>(&self, methods: &[Method], uri: &str, handler: H) -> Route
    where
        H: Handler<T>,
        T: 'static,
    {
        self.route(methods, uri, handler, Target::Handler(HandlerId::of_type::<H>()))
    }

    pub(super) fn push(&mut self, route: Route) -> &mut Route {
        self.routes.push_mut(route)
    }

    pub(super) fn prefix_of_group(&self) -> &str {
        &self.attributes.prefix
    }

    /// Redirect one URI to another with a `302 Found`, for any method.
    ///
    /// The redirect fills each parameter that the destination names from the request's
    /// parameters, wherever it appears, and percent-encodes each value. A wildcard such as
    /// `{*slug}` keeps its slashes. In an absolute destination, only the path, query string, and
    /// fragment take parameters.
    ///
    /// ```
    /// use laravel::routing::Router;
    ///
    /// fn routes(route: &mut Router) {
    ///     route.redirect("/articles/{post}", "/posts/{post}.html");
    ///     route.redirect("/tags/{tag}", "/search?tag={tag}");
    ///     route.redirect("/old/{page?}", "/posts/{page?}");
    /// }
    /// ```
    ///
    /// Write a parameter that's optional in the route as `{name?}` in the destination too. When the
    /// request leaves it out, the redirect drops a placeholder that is a whole segment with its
    /// slash, so `/old` redirects to `/posts`. A placeholder within a segment or in the query string becomes
    /// empty.
    ///
    /// The application fails to start if the destination names a parameter the route doesn't
    /// have, names an optional parameter without `?`, or fills in a segment after one that may be
    /// left out.
    #[track_caller]
    pub fn redirect(&mut self, from: &str, to: &str) -> &mut Route {
        self.redirect_with(from, to, StatusCode::FOUND)
    }

    /// Redirect one URI to another with a `301 Moved Permanently`, as [`redirect`](Self::redirect)
    /// does.
    #[track_caller]
    pub fn permanent_redirect(&mut self, from: &str, to: &str) -> &mut Route {
        self.redirect_with(from, to, StatusCode::MOVED_PERMANENTLY)
    }

    #[track_caller]
    fn redirect_with(&mut self, from: &str, to: &str, status: StatusCode) -> &mut Route {
        let destination = to.to_owned();
        let handler = move |Extension(route): Extension<CurrentRoute>| {
            let destination = redirect::destination(&destination, route.params());
            async move { Redirect::to(destination).status(status) }
        };

        let target = Target::Redirect {
            to: to.to_owned(),
            status,
        };
        let route = self.route(ANY, from, handler, target);
        self.push(route)
    }

    /// Render a [view](crate::view::view) for `GET` and `HEAD` requests, for a page that needs no
    /// handler of its own. The view receives only the data shared with every view.
    ///
    /// ```
    /// use laravel::routing::Router;
    ///
    /// fn routes(route: &mut Router) {
    ///     route.view("/about", "about");
    /// }
    /// ```
    ///
    /// Like a redirect route, it has no handler, so [`url::route`](crate::url::route) can't link to it.
    #[track_caller]
    pub fn view(&mut self, uri: &str, name: &str) -> &mut Route {
        let view = crate::view::view(name, ());
        let handler = move || {
            let view = view.clone();
            async move { view }
        };

        let route = self.route(&[Method::GET], uri, handler, Target::View(name.to_owned()));
        self.push(route)
    }

    /// Render an [Inertia](crate::inertia) page for `GET` and `HEAD` requests, for a page that
    /// needs no handler of its own. The page receives only the shared props.
    ///
    /// ```
    /// use laravel::routing::Router;
    ///
    /// fn routes(route: &mut Router) {
    ///     route.inertia("/about", "About");
    /// }
    /// ```
    ///
    /// Like a redirect route, it has no handler, so [`url::route`](crate::url::route) can't link to it.
    #[cfg(feature = "inertia")]
    #[track_caller]
    pub fn inertia(&mut self, uri: &str, component: &str) -> &mut Route {
        let page = component.to_owned();
        let handler = move || {
            let page = page.clone();
            async move { crate::inertia::render(page, crate::inertia::Props::new()) }
        };

        let route = self.route(&[Method::GET], uri, handler, Target::Inertia(component.to_owned()));
        self.push(route)
    }

    /// Serve the [OpenAPI document](crate::openapi) of the application's API routes as JSON, for
    /// `GET` and `HEAD` requests.
    ///
    /// ```
    /// use laravel::routing::Router;
    ///
    /// fn api(route: &mut Router) {
    ///     // GET /api/openapi.json...
    ///     route.openapi("/openapi.json");
    /// }
    /// ```
    #[cfg(feature = "openapi")]
    #[track_caller]
    pub fn openapi(&mut self, uri: &str) -> &mut Route {
        let handler = || async { crate::http::Json(crate::openapi::document()) };

        let route = self.route(&[Method::GET], uri, handler, Target::OpenApi);
        self.push(route)
    }

    /// Handle requests that match no route and no file in `public/`, instead of responding with a
    /// `404`.
    ///
    /// In a group with a prefix, the fallback handles the URIs under that prefix, so a fallback in
    /// the API's routes handles `/api/...`. The longest matching prefix wins. A later fallback for
    /// the same domain and prefix replaces an earlier one, so the application's fallback takes the
    /// place of a package's. A fallback accepts the same methods as [`any`](Self::any).
    ///
    /// Like other routes, a fallback can add or opt out of middleware. It has no URL of its own,
    /// so [`url::route`](crate::url::route) doesn't link to it.
    ///
    /// ```
    /// use laravel::http::middleware::PreventRequestForgery;
    /// use laravel::routing::Router;
    ///
    /// fn routes(route: &mut Router) {
    ///     route
    ///         .fallback(|| async { laravel::abort(404) })
    ///         .without_middleware::<PreventRequestForgery>();
    /// }
    /// ```
    #[track_caller]
    pub fn fallback<H, T>(&mut self, handler: H) -> &mut Route
    where
        H: Handler<T>,
        T: 'static,
    {
        // Use explicit methods because route layers can't wrap Axum's method fallback...
        let fallback = self.route(ANY, "{fallback}", handler, Target::Fallback(HandlerId::of_type::<H>()));

        let index = self.fallbacks.len();
        self.fallbacks.push(fallback);
        &mut self.fallbacks[index]
    }

    /// Start a group of routes whose URIs share a prefix.
    pub fn prefix(&mut self, prefix: &str) -> RouteGroup<'_> {
        RouteGroup::new(self).prefix(prefix)
    }

    /// Start a group of routes on a host, optionally capturing labels such as `{account}`.
    ///
    /// A pattern is a host without a scheme or port. Matching ignores case and the port, and uses
    /// the host that [trusted proxies](crate::http::MiddlewareConfig::trust_proxies) report. Each
    /// parameter matches exactly one nonempty label, so `{account}.example.com` doesn't match
    /// `example.com` or `a.b.example.com`. Captured labels are lowercase. Parameter names must be
    /// distinct across the domain and the path.
    ///
    /// Routes with a domain take precedence over routes without one, which answer on every
    /// trusted host. Among routes with a domain, the first registered wins.
    ///
    /// ```
    /// use laravel::routing::Router;
    ///
    /// fn routes(route: &mut Router) {
    ///     route.domain("{account}.example.com").group(|route| {
    ///         route.get("/dashboard", || async { "Dashboard" });
    ///     });
    /// }
    /// ```
    pub fn domain(&mut self, domain: &str) -> RouteGroup<'_> {
        RouteGroup::new(self).domain(domain)
    }

    /// Start a group of routes that share middleware.
    pub fn middleware(&mut self, middleware: impl IntoMiddleware) -> RouteGroup<'_> {
        RouteGroup::new(self).middleware(middleware)
    }

    /// Start a group of routes that share head metadata. See [`RouteGroup::with_head`].
    pub fn with_head(&mut self, head: Head) -> RouteGroup<'_> {
        RouteGroup::new(self).with_head(head)
    }

    /// Start a group of routes that opt out of middleware of the given type.
    /// See [`RouteGroup::without_middleware`].
    pub fn without_middleware<M: 'static>(&mut self) -> RouteGroup<'_> {
        RouteGroup::new(self).without_middleware::<M>()
    }

    /// Start a group of routes that scope every nested model binding to its parent.
    /// See [`RouteGroup::scope_bindings`].
    pub fn scope_bindings(&mut self) -> RouteGroup<'_> {
        RouteGroup::new(self).scope_bindings()
    }

    /// Start a group of routes that bind models without scoping them to their parents.
    /// See [`RouteGroup::without_scoped_bindings`].
    pub fn without_scoped_bindings(&mut self) -> RouteGroup<'_> {
        RouteGroup::new(self).without_scoped_bindings()
    }

    /// Group routes that share only the attributes of the enclosing group.
    ///
    /// To add attributes, start the group with [`prefix`](Self::prefix),
    /// [`domain`](Self::domain), [`middleware`](Self::middleware),
    /// [`without_middleware`](Self::without_middleware),
    /// [`scope_bindings`](Self::scope_bindings),
    /// [`without_scoped_bindings`](Self::without_scoped_bindings), or
    /// [`with_head`](Self::with_head) instead.
    pub fn group(&mut self, routes: impl FnOnce(&mut Self)) {
        RouteGroup::new(self).group(routes);
    }

    #[track_caller]
    fn route<H, T>(&self, methods: &[Method], uri: &str, handler: H, target: Target) -> Route
    where
        H: Handler<T>,
        T: 'static,
    {
        let handler =
            method_filter(methods).map_or_else(MethodRouter::new, |filter| handler.into_method_router(filter));

        Route {
            methods: methods.to_vec(),
            uri: join(&self.attributes.prefix, uri),
            domain: self.attributes.domain.clone(),
            group: None,
            middleware: self.attributes.middleware.clone(),
            head: self.attributes.head.clone(),
            excluded: self.attributes.excluded.clone(),
            scoped_bindings: self.attributes.scoped_bindings,
            target,
            problem: None,
            handler,
            location: Location::caller(),
        }
    }

    pub(crate) fn into_parts(self) -> (Vec<Route>, Vec<Route>) {
        (self.routes, self.fallbacks)
    }
}

/// A group of routes being configured, from [`Router::prefix`] and the other group methods.
/// Finish it with [`RouteGroup::group`].
#[derive(Debug)]
#[must_use = "a route group does nothing until `.group(..)` is called"]
pub struct RouteGroup<'a> {
    router: &'a mut Router,
    attributes: Attributes,
}

impl<'a> RouteGroup<'a> {
    fn new(router: &'a mut Router) -> Self {
        let attributes = router.attributes.clone();
        Self { router, attributes }
    }

    /// Prefix the URIs of the group's routes.
    pub fn prefix(mut self, prefix: &str) -> Self {
        self.attributes.prefix = join(&self.attributes.prefix, prefix);
        self
    }

    /// Set the group's host pattern, replacing an inherited domain.
    /// Parameters capture whole labels: `{account}.example.com`.
    ///
    /// ```
    /// use laravel::routing::Router;
    ///
    /// fn routes(route: &mut Router) {
    ///     route.prefix("/admin").domain("admin.example.com").group(|route| {
    ///         route.get("/", || async { "Admin" });
    ///     });
    /// }
    /// ```
    pub fn domain(mut self, domain: &str) -> Self {
        self.attributes.domain = Some(
            domain
                .split('.')
                .map(|label| {
                    if label.starts_with('{') {
                        label.to_owned()
                    } else {
                        label.to_ascii_lowercase()
                    }
                })
                .collect::<Vec<_>>()
                .join("."),
        );
        self
    }

    /// Add middleware to the group's routes.
    pub fn middleware(mut self, middleware: impl IntoMiddleware) -> Self {
        self.attributes.middleware.append(middleware);
        self
    }

    /// Merge head metadata into the group's routes. Nested groups merge outer to inner, and a
    /// route's own [`with_head`](Route::with_head) merges last.
    ///
    /// ```
    /// use laravel::head::{Head, Robots};
    /// use laravel::routing::Router;
    ///
    /// fn routes(route: &mut Router) {
    ///     route.with_head(Head::new().robots(Robots::None)).prefix("/admin").group(|route| {
    ///         route.get("/", || async { "Admin" }).with_head(Head::new().title("Dashboard"));
    ///     });
    /// }
    /// ```
    pub fn with_head(mut self, head: Head) -> Self {
        self.attributes.head = std::mem::take(&mut self.attributes.head).overlay(head);
        self
    }

    /// Opt the group's routes out of middleware of type `M`, even if it comes from an enclosing
    /// group or the `web` and `api` groups. Nested groups inherit the exclusion.
    ///
    /// ```
    /// use laravel::http::middleware::PreventRequestForgery;
    /// use laravel::routing::Router;
    ///
    /// fn routes(route: &mut Router) {
    ///     route.prefix("/webhooks").without_middleware::<PreventRequestForgery>().group(|route| {
    ///         route.post("/stripe", || async { "Received" });
    ///         route.post("/github", || async { "Received" });
    ///     });
    /// }
    /// ```
    pub fn without_middleware<M: 'static>(mut self) -> Self {
        self.attributes.middleware.remove::<M>();
        self.attributes.excluded.push(TypeId::of::<M>());
        self
    }

    /// Scope every nested model binding of the group's routes to its parent, as
    /// [`Route::scope_bindings`] does. Nested groups and routes inherit it, unless they call
    /// `without_scoped_bindings`.
    pub fn scope_bindings(mut self) -> Self {
        self.attributes.scoped_bindings = ScopedBindings::All;
        self
    }

    /// Bind each model of the group's routes by its own parameter alone, even with a custom key,
    /// as [`Route::without_scoped_bindings`] does. Nested groups and routes inherit it, unless
    /// they call `scope_bindings`.
    pub fn without_scoped_bindings(mut self) -> Self {
        self.attributes.scoped_bindings = ScopedBindings::None;
        self
    }

    /// Register the group's routes.
    pub fn group(self, routes: impl FnOnce(&mut Router)) {
        let mut group = Router {
            routes: Vec::new(),
            fallbacks: Vec::new(),
            attributes: self.attributes,
        };

        routes(&mut group);

        self.router.routes.append(&mut group.routes);
        self.router.fallbacks.append(&mut group.fallbacks);
    }
}

/// A registered route, returned by the [`Router`] methods that register one, so you can chain
/// route-specific settings onto it.
#[derive(Debug)]
pub struct Route {
    pub(crate) methods: Vec<Method>,
    pub(crate) uri: String,
    pub(crate) domain: Option<String>,
    pub(crate) group: Option<Group>,
    pub(crate) middleware: MiddlewareGroup,
    pub(crate) head: Head,
    pub(crate) excluded: Vec<TypeId>,
    pub(crate) scoped_bindings: ScopedBindings,
    pub(crate) target: Target,
    pub(crate) problem: Option<String>,
    pub(crate) handler: MethodRouter,
    pub(crate) location: &'static Location<'static>,
}

/// What a route runs, which decides whether [`url::route`](crate::url::route) can link to it.
/// It displays as the route's handler in `route:list`.
#[derive(Debug)]
pub(crate) enum Target {
    /// A handler, which links to the route.
    Handler(HandlerId),
    /// A redirect, whose destination's parameters are checked against the route's.
    Redirect { to: String, status: StatusCode },
    /// A view, which nothing links to.
    View(String),
    /// An Inertia page, which nothing links to.
    #[cfg(feature = "inertia")]
    Inertia(String),
    /// The OpenAPI document, which isn't part of the document.
    #[cfg(feature = "openapi")]
    OpenApi,
    /// A fallback handler, which has no URL of its own.
    Fallback(HandlerId),
}

impl Target {
    /// The handler that links to the route.
    pub(crate) const fn handler(&self) -> Option<HandlerId> {
        match self {
            Self::Handler(handler) => Some(*handler),
            _ => None,
        }
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Handler(handler) | Self::Fallback(handler) => f.write_str(handler.name),
            Self::Redirect { to, status } => write!(f, "redirect {status} → {to}"),
            Self::View(name) => write!(f, "view {name}"),
            #[cfg(feature = "inertia")]
            Self::Inertia(component) => write!(f, "inertia {component}"),
            #[cfg(feature = "openapi")]
            Self::OpenApi => f.write_str("openapi document"),
        }
    }
}

impl Route {
    /// Add middleware to the route.
    pub fn middleware(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        self.middleware.append(middleware);
        self
    }

    /// Merge head metadata into the route's, over its groups' metadata.
    ///
    /// ```
    /// use laravel::head::Head;
    /// use laravel::routing::Router;
    ///
    /// fn routes(route: &mut Router) {
    ///     route
    ///         .view("/contact", "contact")
    ///         .with_head(Head::new().title("Contact Us").description("Get in touch."));
    /// }
    /// ```
    ///
    /// Handlers and middleware merge over it with [`head::merge`](crate::head::merge).
    pub fn with_head(&mut self, head: Head) -> &mut Self {
        self.head = std::mem::take(&mut self.head).overlay(head);
        self
    }

    /// Opt the route out of middleware of type `M`, even if it comes from a group, such as
    /// `PreventRequestForgery` for a webhook.
    pub fn without_middleware<M: 'static>(&mut self) -> &mut Self {
        self.middleware.remove::<M>();
        self.excluded.push(TypeId::of::<M>());
        self
    }

    /// Scope every nested model binding to the model of the parameter before it, through a
    /// relationship between the two, so `/users/{user}/posts/{post}` finds only the user's posts.
    /// By default, only a binding with a custom key, such as `{post:slug}`, is scoped.
    ///
    /// ```
    /// use laravel::routing::Router;
    ///
    /// # async fn show_post() -> &'static str { "" }
    /// fn routes(route: &mut Router) {
    ///     route.get("/users/{user}/posts/{post}", show_post).scope_bindings();
    /// }
    /// ```
    pub fn scope_bindings(&mut self) -> &mut Self {
        self.scoped_bindings = ScopedBindings::All;
        self
    }

    /// Bind each model by its own parameter alone, even one with a custom key, so
    /// `/users/{user}/posts/{post:slug}` finds any post with that slug.
    ///
    /// ```
    /// use laravel::routing::Router;
    ///
    /// # async fn show_post() -> &'static str { "" }
    /// fn routes(route: &mut Router) {
    ///     route.get("/users/{user}/posts/{post:slug}", show_post).without_scoped_bindings();
    /// }
    /// ```
    pub fn without_scoped_bindings(&mut self) -> &mut Self {
        self.scoped_bindings = ScopedBindings::None;
        self
    }
}

pub(super) const ANY: &[Method] = &[
    Method::GET,
    Method::HEAD,
    Method::POST,
    Method::PUT,
    Method::PATCH,
    Method::DELETE,
    Method::OPTIONS,
];

/// The filter matching every given method, or `None` when one of the methods
/// can't be routed or there are none.
pub(super) fn method_filter(methods: &[Method]) -> Option<MethodFilter> {
    methods
        .iter()
        .map(|method| MethodFilter::try_from(method.clone()).ok())
        .reduce(|filter, next| Some(filter?.or(next?)))
        .flatten()
}

/// Join a prefix and a URI, without trailing slashes: `/admin` and `/` make `/admin`.
pub(crate) fn join(prefix: &str, uri: &str) -> String {
    let joined = format!("{}/{}", prefix.trim_end_matches('/'), uri.trim_start_matches('/'));
    let joined = joined.trim_end_matches('/');

    if joined.is_empty() {
        "/".to_owned()
    } else {
        format!("/{}", joined.trim_start_matches('/'))
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::root("", "/", "/")]
    #[case::adds_the_leading_slash("", "users", "/users")]
    #[case::drops_the_trailing_slash_of_a_group_root("/admin", "/", "/admin")]
    #[case::drops_doubled_slashes("/admin/", "/users/{user}/", "/admin/users/{user}")]
    #[case::adds_slashes_between("admin", "users", "/admin/users")]
    fn joins_prefixes_and_uris(#[case] prefix: &str, #[case] uri: &str, #[case] expected: &str) {
        assert_eq!(join(prefix, uri), expected);
    }

    #[test]
    fn groups_share_prefixes() {
        async fn handler() {}

        let mut router = Router::default();
        router.get("/", handler);
        router.prefix("/admin").group(|route| {
            route.get("/users", handler);
            route.prefix("/reports").group(|route| {
                route.post("/", handler);
            });
        });

        let (routes, _) = router.into_parts();
        let uris: Vec<_> = routes.iter().map(|route| route.uri.as_str()).collect();

        assert_eq!(uris, ["/", "/admin/users", "/admin/reports"]);
    }
}
