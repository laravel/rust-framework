//! Every request your application answers starts with a route that maps its method and URI to a
//! handler.
//!
//! This module provides the [`Router`] that route files receive, groups and resources, route
//! model binding with [`RouteModel`] and [`Bound`], and typed parameters with [`Params`]. The
//! [`url`](crate::url) module generates URLs to routes from their handlers. See the
//! [routing guide](https://github.com/laravel/rust-framework/blob/1.x/docs/routing.md).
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

pub(crate) use laravel_http::routing::*;
#[doc(hidden)]
pub use laravel_http::routing::{__AddAction, __Missing, __Parameter, __Probe, __SkipAction, __debug};
#[doc(inline)]
pub use laravel_http::routing::{
    Action, Actions, Bound, CurrentRoute, Handler, Params, Resource, ResourceRoutes, Route, RouteGroup, RouteHandler,
    RouteInfo, RouteModel, RouteTable, Router, Routing, debug_handler, resource,
};
