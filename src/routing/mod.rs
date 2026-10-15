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

/// Register a module of handlers as a resource: `resource!(photos)`. The macro registers the
/// routes on the variable named `route`, such as the routes function's argument.
///
/// Each public function in the module that has an action's name gets that action's route.
/// The actions are `index`, `create`, `store`, `show`, `edit`, `update`, and `destroy`. The macro
/// ignores the module's other functions.
///
/// The macro names the resource after the module's path. It drops a leading `crate`, `self`, or
/// `super`, drops everything up to the last `handlers` module, and writes underscores as
/// dashes. So `blog_posts` routes `/blog-posts`, and `handlers::photos::comments` is nested in
/// `photos`, at `/photos/{photo}/comments`.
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
/// To register only some actions, list them like a `use` declaration:
/// `resource!(photos::{index, show})`. A listed name that isn't an action fails to compile, and
/// so does a name listed twice. The macro returns the [`ResourceRoutes`], so you can rename the
/// resource, leave actions out, or add middleware.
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
