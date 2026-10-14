//! Registering routes.

use std::any::{TypeId, type_name};

use axum::Extension;
use axum::handler::Handler;
use axum::routing::{MethodFilter, MethodRouter};
use http::{Method, StatusCode};

use super::redirect;
use super::resource::{Kind, Resource, ResourceRoutes};
use super::table::CurrentRoute;
use crate::http::middleware::{IntoMiddleware, MiddlewareGroup};
use crate::http::redirect::Redirect;

/// Registers routes.
///
/// Route files are functions that receive one:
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
/// [`Request`](crate::Request), and whose return value is a response.
/// Routes are identified by their handler: [`route(show_user, 1)`](crate::url::route)
/// is the URL of the route `show_user` handles.
#[derive(Debug, Default)]
pub struct Router {
    routes: Vec<Route>,
    /// Fallback routes, each for the URIs under its group's prefix.
    fallbacks: Vec<Route>,
    attributes: Attributes,
}

/// The shared attributes of a group of routes.
#[derive(Debug, Clone, Default)]
struct Attributes {
    prefix: String,
    domain: Option<String>,
    middleware: MiddlewareGroup,
}

impl Router {
    /// Register a route for `GET` (and `HEAD`) requests.
    pub fn get<H, T>(&mut self, uri: &str, handler: H) -> &mut Route
    where
        H: Handler<T, ()>,
        T: 'static,
    {
        self.on(&[Method::GET], uri, handler)
    }

    /// Register a route for `POST` requests.
    pub fn post<H, T>(&mut self, uri: &str, handler: H) -> &mut Route
    where
        H: Handler<T, ()>,
        T: 'static,
    {
        self.on(&[Method::POST], uri, handler)
    }

    /// Register a route for `PUT` requests.
    pub fn put<H, T>(&mut self, uri: &str, handler: H) -> &mut Route
    where
        H: Handler<T, ()>,
        T: 'static,
    {
        self.on(&[Method::PUT], uri, handler)
    }

    /// Register a route for `PATCH` requests.
    pub fn patch<H, T>(&mut self, uri: &str, handler: H) -> &mut Route
    where
        H: Handler<T, ()>,
        T: 'static,
    {
        self.on(&[Method::PATCH], uri, handler)
    }

    /// Register a route for `DELETE` requests.
    pub fn delete<H, T>(&mut self, uri: &str, handler: H) -> &mut Route
    where
        H: Handler<T, ()>,
        T: 'static,
    {
        self.on(&[Method::DELETE], uri, handler)
    }

    /// Register a route for `OPTIONS` requests.
    pub fn options<H, T>(&mut self, uri: &str, handler: H) -> &mut Route
    where
        H: Handler<T, ()>,
        T: 'static,
    {
        self.on(&[Method::OPTIONS], uri, handler)
    }

    /// Register a route for `GET`, `HEAD`, `POST`, `PUT`, `PATCH`, `DELETE` and `OPTIONS` requests.
    pub fn any<H, T>(&mut self, uri: &str, handler: H) -> &mut Route
    where
        H: Handler<T, ()>,
        T: 'static,
    {
        self.on(ANY, uri, handler)
    }

    /// Register a route for the given methods.
    ///
    /// The methods must be ones the router supports: `GET`, `HEAD`, `POST`,
    /// `PUT`, `PATCH`, `DELETE`, `OPTIONS`, `TRACE` and `CONNECT`. Other
    /// methods, or none, are reported when the application is created.
    pub fn on<H, T>(&mut self, methods: &[Method], uri: &str, handler: H) -> &mut Route
    where
        H: Handler<T, ()>,
        T: 'static,
    {
        let handler =
            method_filter(methods).map_or_else(MethodRouter::new, |filter| axum::routing::on(filter, handler));
        let mut route = self.route(methods, uri, handler, type_name::<H>());
        route.handler_type = Some(TypeId::of::<H>());

        let index = self.routes.len();
        self.routes.push(route);
        &mut self.routes[index]
    }

    /// Register a [resource](Resource)'s routes, from its name, such as `photos`, or
    /// `photos.comments` for comments on a photo. Each action the resource handles gets its
    /// conventional route:
    ///
    /// ```
    /// use laravel::routing::{Router, resource};
    /// # mod photos {
    /// #     pub async fn index() {}
    /// #     pub async fn create() {}
    /// #     pub async fn store() {}
    /// #     pub async fn show() {}
    /// #     pub async fn edit() {}
    /// #     pub async fn update() {}
    /// #     pub async fn destroy() {}
    /// # }
    ///
    /// fn routes(route: &mut Router) {
    ///     // GET /photos, GET /photos/create, POST /photos, GET /photos/{photo},
    ///     // GET /photos/{photo}/edit, PUT and PATCH /photos/{photo}, DELETE /photos/{photo}
    ///     route.resource("photos", resource!(photos::{index, create, store, show, edit, update, destroy}));
    /// }
    /// ```
    ///
    /// The parameter naming one resource is the singular of its segment, `{photo}` for `photos`.
    pub fn resource(&mut self, name: &str, resource: Resource) -> ResourceRoutes<'_> {
        ResourceRoutes::register(self, name, Kind::Many, resource)
    }

    /// Register a singleton [resource](Resource)'s routes: one that exists once, such as the
    /// user's `profile`, so its URIs don't name it. It can't have an `index` action.
    ///
    /// ```
    /// use laravel::routing::{Router, resource};
    /// # mod profile {
    /// #     pub async fn show() {}
    /// #     pub async fn edit() {}
    /// #     pub async fn update() {}
    /// # }
    ///
    /// fn routes(route: &mut Router) {
    ///     // GET /profile, GET /profile/edit, PUT and PATCH /profile
    ///     route.singleton("profile", resource!(profile::{show, edit, update}));
    /// }
    /// ```
    pub fn singleton(&mut self, name: &str, resource: Resource) -> ResourceRoutes<'_> {
        ResourceRoutes::register(self, name, Kind::Singleton, resource)
    }

    /// Register a route, returning its position for a resource to configure it afterwards.
    pub(super) fn on_index<H, T>(&mut self, methods: &[Method], uri: &str, handler: H) -> usize
    where
        H: Handler<T, ()>,
        T: 'static,
    {
        self.on(methods, uri, handler);
        self.routes.len() - 1
    }

    /// A route this router registered, by its position.
    pub(super) fn route_at(&mut self, index: usize) -> &mut Route {
        &mut self.routes[index]
    }

    /// The group's prefix, which the routes it registers start with.
    pub(super) fn prefix_of_group(&self) -> &str {
        &self.attributes.prefix
    }

    /// Redirect one URI to another with a `302 Found`. Parameters the
    /// destination names are filled in from the request's, wherever they
    /// appear, and the application fails to start if it names one the route
    /// doesn't have.
    ///
    /// ```
    /// use laravel::routing::Router;
    ///
    /// fn routes(route: &mut Router) {
    ///     route.redirect("/articles/{post}", "/posts/{post}.html");
    ///     route.redirect("/tags/{tag}", "/search?tag={tag}");
    /// }
    /// ```
    pub fn redirect(&mut self, from: &str, to: &str) -> &mut Route {
        self.redirect_with(from, to, StatusCode::FOUND)
    }

    /// Redirect one URI to another with a `301 Moved Permanently`.
    pub fn permanent_redirect(&mut self, from: &str, to: &str) -> &mut Route {
        self.redirect_with(from, to, StatusCode::MOVED_PERMANENTLY)
    }

    fn redirect_with(&mut self, from: &str, to: &str, status: StatusCode) -> &mut Route {
        let target = to.to_owned();
        let handler = move |Extension(route): Extension<CurrentRoute>| {
            let target = redirect::destination(&target, route.params());
            async move { Redirect::to(target).status(status) }
        };

        let route = self.on(ANY, from, handler);
        route.handler_name = format!("redirect {status} → {to}");
        route.redirect_to = Some(to.to_owned());
        // Every redirect shares the closure's type, and has no handler to link to...
        route.handler_type = None;
        route
    }

    /// Render a [view](crate::view::view) for `GET` and `HEAD` requests, for a page that needs no
    /// handler of its own. The view receives no data of its own, only the data shared with every view.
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
    pub fn view(&mut self, uri: &str, name: &str) -> &mut Route {
        let view = name.to_owned();
        let route = self.get(uri, move || {
            let view = view.clone();
            async move { crate::view::view(view, ()) }
        });

        route.handler_name = format!("view {name}");
        // Every view route shares the closure's type, and has no handler to link to...
        route.handler_type = None;
        route
    }

    /// Render an [Inertia](crate::inertia) page for `GET` and `HEAD` requests, for a page that
    /// needs no handler of its own. The page receives no props of its own, only the shared ones.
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
    pub fn inertia(&mut self, uri: &str, component: &str) -> &mut Route {
        let page = component.to_owned();
        let route = self.get(uri, move || {
            let page = page.clone();
            async move { crate::inertia::render(page, crate::inertia::Props::new()) }
        });

        route.handler_name = format!("inertia {component}");
        // Every Inertia route shares the closure's type, and has no handler to link to...
        route.handler_type = None;
        route
    }

    /// Handle requests that match no route (and no file in `public/`),
    /// instead of responding with a `404`. In a group with a prefix, it
    /// handles the URIs under it: a fallback in the API's routes handles
    /// `/api/..`, and the closest prefix wins. It accepts the same methods as [`any`](Self::any).
    ///
    /// Like other routes, a fallback can add or opt out of middleware. It has
    /// no URL of its own, so [`url::route`](crate::url::route) doesn't link to it.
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
    pub fn fallback<H, T>(&mut self, handler: H) -> &mut Route
    where
        H: Handler<T, ()>,
        T: 'static,
    {
        // Use explicit methods because route layers can't wrap Axum's method fallback...
        let handler = axum::routing::on(ANY_FILTER, handler);
        let fallback = self.route(ANY, "{fallback}", handler, type_name::<H>());

        let index = self.fallbacks.len();
        self.fallbacks.push(fallback);
        &mut self.fallbacks[index]
    }

    /// Start a group of routes whose URIs share a prefix.
    pub fn prefix(&mut self, prefix: &str) -> RouteGroup<'_> {
        RouteGroup::new(self).prefix(prefix)
    }

    /// Group routes on a host, optionally capturing labels such as `{account}`.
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

    /// Group routes, sharing the attributes of the group they're in. Start a
    /// group with [`prefix`](Self::prefix), [`domain`](Self::domain) or
    /// [`middleware`](Self::middleware) to add attributes.
    pub fn group(&mut self, routes: impl FnOnce(&mut Self)) {
        RouteGroup::new(self).group(routes);
    }

    fn route(&self, methods: &[Method], uri: &str, handler: MethodRouter, handler_name: &str) -> Route {
        Route {
            methods: methods.to_vec(),
            uri: join(&self.attributes.prefix, uri),
            domain: self.attributes.domain.clone(),
            middleware: self.attributes.middleware.clone(),
            excluded: Vec::new(),
            handler_name: handler_name.to_owned(),
            handler_type: None,
            redirect_to: None,
            problem: None,
            handler,
        }
    }

    pub(crate) fn into_parts(self) -> (Vec<Route>, Vec<Route>) {
        (self.routes, self.fallbacks)
    }
}

/// A group of routes being configured. Finish it with [`RouteGroup::group`].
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

/// A registered route.
#[derive(Debug)]
pub struct Route {
    pub(crate) methods: Vec<Method>,
    pub(crate) uri: String,
    pub(crate) domain: Option<String>,
    pub(crate) middleware: MiddlewareGroup,
    /// Middleware the route opted out of, including its group's.
    pub(crate) excluded: Vec<TypeId>,
    pub(crate) handler_name: String,
    /// The handler's type, which identifies the route, such as to link to
    /// it with [`url::route`](crate::url::route).
    pub(crate) handler_type: Option<TypeId>,
    /// A redirect route's destination, checked against its parameters at startup.
    pub(crate) redirect_to: Option<String>,
    /// Why the route's definition can't work, such as a resource's invalid name, reported at startup.
    pub(crate) problem: Option<String>,
    pub(crate) handler: MethodRouter,
}

impl Route {
    /// Add middleware to the route.
    pub fn middleware(&mut self, middleware: impl IntoMiddleware) -> &mut Self {
        self.middleware.append(middleware);
        self
    }

    /// Opt the route out of middleware of the given type, even if it comes
    /// from a group, such as `PreventRequestForgery` for a webhook.
    pub fn without_middleware<M: 'static>(&mut self) -> &mut Self {
        self.middleware.remove::<M>();
        self.excluded.push(TypeId::of::<M>());
        self
    }
}

/// [`ANY`], as a filter.
const ANY_FILTER: MethodFilter = MethodFilter::GET
    .or(MethodFilter::HEAD)
    .or(MethodFilter::POST)
    .or(MethodFilter::PUT)
    .or(MethodFilter::PATCH)
    .or(MethodFilter::DELETE)
    .or(MethodFilter::OPTIONS);

pub const ANY: &[Method] = &[
    Method::GET,
    Method::HEAD,
    Method::POST,
    Method::PUT,
    Method::PATCH,
    Method::DELETE,
    Method::OPTIONS,
];

/// The filter matching every method, or `None` when a method can't be
/// routed or there are none.
pub fn method_filter(methods: &[Method]) -> Option<MethodFilter> {
    methods
        .iter()
        .map(|method| MethodFilter::try_from(method.clone()).ok())
        .reduce(|filter, next| Some(filter?.or(next?)))
        .flatten()
}

/// Join a prefix and a URI, without trailing slashes: `/admin` and `/` make `/admin`.
pub fn join(prefix: &str, uri: &str) -> String {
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
    fn the_any_filter_is_every_method_in_any() {
        assert_eq!(method_filter(ANY), Some(ANY_FILTER));
    }

    #[test]
    fn nonstandard_methods_have_no_filter() {
        assert_eq!(
            method_filter(&[Method::GET, Method::from_bytes(b"PURGE").unwrap()]),
            None
        );
    }

    #[test]
    fn no_methods_have_no_filter() {
        assert_eq!(method_filter(&[]), None);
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
