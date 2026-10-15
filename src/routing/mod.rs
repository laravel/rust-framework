//! Routing: registering routes, matching requests to them, and generating
//! URLs to them from their handlers.

pub(crate) mod assets;
mod dispatch;
mod domain;
mod handler;
mod params;
mod params_de;
mod pattern;
mod redirect;
mod resource;
mod router;
pub(crate) mod signed;
pub(crate) mod table;
pub(crate) mod url;

pub(crate) use self::handler::HandlerId;
pub use self::handler::RouteHandler;
pub use self::params::Params;
#[doc(hidden)]
pub use self::resource::{__AddAction, __Missing, __Probe, __SkipAction};
pub use self::resource::{Action, Actions, Resource, ResourceRoutes};
pub(crate) use self::router::join;
pub use self::router::{Route, RouteGroup, Router};
pub use self::table::{CurrentRoute, RouteInfo, RouteTable};
pub(crate) use self::table::{Group, RouteFiles};

/// Register a module of handlers as a resource on the router named `route`, such as the
/// routes function's argument: `resource!(photos)`.
///
/// Each of the module's public functions named after an action becomes that action's route.
/// The actions are `index`, `create`, `store`, `show`, `edit`, `update` and `destroy`, and the
/// module's other functions are left alone.
///
/// The resource is named after the module's path, after any `crate`, `self` or `super` and up
/// to the last `handlers` module, with dashes for underscores. So `blog_posts` routes
/// `/blog-posts`, and `handlers::photos::comments` is nested in photos, routing
/// `/photos/{photo}/comments`.
///
/// ```
/// use laravel::routing::{Router, resource};
///
/// mod photos {
///     pub async fn index() -> &'static str { "Photos" }
///     pub async fn show() -> &'static str { "A photo" }
/// }
///
/// fn routes(route: &mut Router) {
///     // GET /photos and GET /photos/{photo}...
///     resource!(photos);
/// }
/// ```
///
/// To register only some of them, list them like a `use` declaration:
/// `resource!(photos::{index, show})`. A listed name that isn't an action, or one listed twice,
/// fails to compile. It returns the [`ResourceRoutes`], to name the resource otherwise, leave
/// actions out, or add middleware.
///
/// ```compile_fail
/// # use laravel::routing::{Router, resource};
/// mod photos {
///     pub async fn publish() {}
/// }
///
/// fn routes(route: &mut Router) {
///     resource!(photos::{publish});
/// }
/// ```
pub use laravel_omega_macros::resource;

/// Register a module of handlers as a [singleton](Router::singleton) resource on the router
/// named `route`: `singleton!(profile)`. It works like [`resource!`], except a singleton
/// can't have an `index` action.
///
/// ```
/// use laravel::routing::{Router, singleton};
///
/// mod profile {
///     pub async fn show() -> &'static str { "Your profile" }
///     pub async fn update() -> &'static str { "Updated" }
/// }
///
/// fn routes(route: &mut Router) {
///     // GET /profile, and PUT and PATCH /profile...
///     singleton!(profile);
/// }
/// ```
pub use laravel_omega_macros::singleton_resource as singleton;
