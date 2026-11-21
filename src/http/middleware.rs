//! The framework's own middleware, for the checks most applications need on every request.
//!
//! The defaults that [`MiddlewareConfig`](super::MiddlewareConfig) installs live here, such as
//! [`TrustHosts`], [`TrimStrings`], and [`PreventRequestForgery`], along with middleware you
//! attach yourself: [`Throttle`], [`ValidateSignature`], [`CacheHeaders`], and the limits
//! [`LimitBody`], [`LimitUploads`], and [`Timeout`]. The [`Middleware`](super::Middleware) trait
//! and [`#[middleware]`](macro@super::middleware) attribute for writing your own are in
//! [`laravel::http`](super). See the
//! [middleware guide](https://github.com/laravel/rust-framework/blob/1.x/docs/middleware.md).

#[doc(hidden)]
pub use laravel_http::http::middleware::TrustProxies;
#[doc(inline)]
pub use laravel_http::http::middleware::{
    CacheHeaders, ConvertEmptyStringsToNull, HandleCors, InvalidProxy, LimitBody, LimitUploads, SpoofMethods, Throttle,
    TimedOut, Timeout, TrimStrings, TrustHosts,
};
#[doc(inline)]
pub use laravel_http::routing::ValidateSignature;
#[doc(inline)]
pub use laravel_http::session::PreventRequestForgery;
