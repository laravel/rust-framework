//! The framework's own middleware, for the checks most applications need on every request.
//!
//! The defaults that [`MiddlewareConfig`](super::MiddlewareConfig) installs live here, such as
//! [`TrustHosts`], [`TrimStrings`], and [`PreventRequestForgery`], along with middleware you
//! attach yourself: [`Throttle`], [`ValidateSignature`], [`CacheHeaders`], and the limits
//! [`LimitBody`], [`LimitUploads`], and [`Timeout`]. The [`Middleware`](super::Middleware) trait
//! and [`#[middleware]`](macro@super::middleware) attribute for writing your own are in
//! [`laravel::http`](super). See the
//! [middleware guide](https://github.com/laravel/rust-framework/blob/1.x/docs/middleware.md).

pub(crate) mod cache;
mod cors;
mod forgery;
pub(crate) mod hosts;
mod input;
pub(crate) mod limits;
pub(super) mod pipeline;
mod proxies;
mod signature;
mod spoofing;
pub(crate) mod stateful;
mod throttle;

pub use self::cache::CacheHeaders;
pub use self::cors::HandleCors;
pub use self::forgery::PreventRequestForgery;
pub use self::hosts::TrustHosts;
pub use self::input::{ConvertEmptyStringsToNull, TrimStrings};
pub use self::limits::{LimitBody, LimitUploads, TimedOut, Timeout};
pub use self::proxies::InvalidProxy;
pub(crate) use self::proxies::TrustProxies;
pub(crate) use self::proxies::TrustedClient;
pub use self::signature::ValidateSignature;
pub use self::spoofing::SpoofMethods;
pub use self::throttle::Throttle;
