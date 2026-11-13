//! Every request your application answers starts with a route that maps its method and URI to a
//! handler.
//!
//! This module provides the [`Router`] that route files receive, groups and resources, route
//! model binding with [`RouteModel`] and [`Bound`], and typed parameters with [`Params`]. The
//! [`url`](crate::url) module generates URLs to routes from their handlers. See the
//! [routing guide](https://github.com/laravel/rust-framework/blob/main/docs/routing.md).
//!
//! ```
//! use laravel::routing::{Params, Router};
//!
//! async fn show(Params(id): Params<u64>) -> String {
//!     format!("User {id}")
//! }
//!
//! pub fn routes(route: &mut Router) {
//!     route.get("/users/{user}", show);
//! }
//! ```

pub(crate) mod assets;
mod dispatch;
mod domain;
mod files;
mod handler;
mod model;
mod params;
mod params_de;
mod pattern;
mod redirect;
mod resource;
mod router;
pub(crate) mod signed;
pub(crate) mod table;
pub(crate) mod url;

pub use self::files::Routing;
pub(crate) use self::handler::HandlerId;
pub use self::handler::{__debug, Handler, RouteHandler};
#[doc(hidden)]
pub use self::model::__Parameter;
pub(crate) use self::model::find as find_model;
#[cfg(feature = "database")]
pub(crate) use self::model::find_at as find_model_at;
pub use self::model::{Bound, RouteModel};
pub use self::params::Params;
pub(crate) use self::params::parse as parse_params;
#[doc(hidden)]
pub use self::resource::{__AddAction, __Missing, __Probe, __SkipAction};
pub use self::resource::{Action, Actions, Resource, ResourceRoutes};
pub use self::router::{Route, RouteGroup, Router};
pub(crate) use self::table::Group;
pub use self::table::{CurrentRoute, RouteInfo, RouteTable};

/// The application's routes, as `route:list` lists them. A package may check the paths it's
/// configured with in its provider's `boot`:
///
/// ```no_run
/// let routed = laravel::routing::routes()
///     .iter()
///     .any(|route| route.uri == "/pricing" && route.methods.iter().any(|method| method == "GET"));
/// ```
///
/// The table is shared, so getting it clones an `Arc`.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
#[must_use]
pub fn routes() -> std::sync::Arc<RouteTable> {
    std::sync::Arc::clone(crate::context::Context::expect("laravel::routing::routes()").routes())
}

/// Register a module of handlers as a resource: `resource!(photos)`.
///
/// The macro registers the routes on the variable named `route`, such as the routes function's
/// argument.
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
pub use laravel_rust_macros::resource;

/// Check a handler's arguments, return type, and future one at a time, so that when a function
/// can't handle requests, the compiler points at the part that's wrong.
///
/// The checks compile but never run, so the attribute adds no runtime cost.
///
/// ```
/// use laravel::routing::debug_handler;
/// use laravel::session::Session;
///
/// #[debug_handler]
/// async fn show(session: Session) -> String {
///     session.get::<String>("name").unwrap_or_default()
/// }
/// ```
///
/// An argument that reads the request body must come last, so this handler doesn't compile, and
/// the error points at `Valid<NewPost>`:
///
/// ```compile_fail
/// # use laravel::routing::debug_handler;
/// # use laravel::session::Session;
/// # use laravel::validation::Valid;
/// # #[derive(serde::Deserialize, laravel::validation::Validate)]
/// # #[validate(anyone)]
/// # struct NewPost { #[validate(required)] title: String }
/// #[debug_handler]
/// async fn store(Valid(post): Valid<NewPost>, session: Session) -> String {
///     post.title
/// }
/// ```
pub use laravel_rust_macros::debug_handler;
