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
mod router;
pub(crate) mod signed;
pub(crate) mod table;
pub(crate) mod url;

pub(crate) use self::handler::HandlerId;
pub use self::handler::RouteHandler;
pub use self::params::Params;
pub(crate) use self::router::join;
pub use self::router::{Route, RouteGroup, Router};
pub use self::table::{CurrentRoute, RouteInfo, RouteTable};
pub(crate) use self::table::{Group, RouteFiles};
