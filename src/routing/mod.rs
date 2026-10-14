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
pub use self::resource::{Action, Actions, Resource, ResourceRoutes};
pub(crate) use self::router::join;
pub use self::router::{Route, RouteGroup, Router};
pub use self::table::{CurrentRoute, RouteInfo, RouteTable};
pub(crate) use self::table::{Group, RouteFiles};

/// A [`Resource`] from a module's handlers, named after the actions they handle, written like a
/// `use` declaration: `resource!(photos::{index, create, store, show, edit, update, destroy})`.
///
/// The actions are `index`, `create`, `store`, `show`, `edit`, `update` and `destroy`, and the
/// resource handles only those listed, such as `resource!(photos::{index, show})` for one that
/// can't be changed. Any other name, or one listed twice, fails to compile.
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
///     route.resource("photos", resource!(photos::{index, show}));
/// }
/// ```
///
/// ```compile_fail
/// mod photos {
///     pub async fn publish() {}
/// }
///
/// let resource = laravel::routing::resource!(photos::{publish});
/// ```
pub use laravel_omega_macros::resource;
