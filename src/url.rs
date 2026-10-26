//! URLs to routes identified by their handlers, to paths, and to package assets.
//! Signed URLs protect their parameters from tampering.
//!
//! ```no_run
//! # async fn show() {}
//! # async fn unsubscribe() {}
//! # fn example() -> laravel::Result<()> {
//! use laravel::time::ToSpan;
//!
//! laravel::url::route(show, 1)?; // http://localhost/users/1...
//! laravel::url::to("/about"); // http://localhost/about...
//! laravel::url::signed_route(unsubscribe, 1)?;
//! laravel::url::temporary_signed_route(unsubscribe, 1.day(), 1)?;
//! laravel::url::vendor_asset("billing", "app.css");
//! # Ok(())
//! # }
//! ```
//!
//! See [URL Generation](https://github.com/laravel/omega-framework/blob/main/docs/urls.md).

pub use crate::routing::signed::{Expiration, signed_route, temporary_signed_route};
pub use crate::routing::url::{RouteParam, RouteParams, route, to, vendor_asset};

/// Why a request's signature isn't valid. Both variants respond with `403 Forbidden`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum InvalidSignature {
    /// The signature is missing, or doesn't match the URL because the URL was
    /// changed or never signed.
    #[error("Invalid signature.")]
    Incorrect,
    /// The signature is correct, but its time has passed.
    #[error("This link has expired.")]
    Expired,
}
