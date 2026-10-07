//! URLs, like PHP Laravel's `URL` facade: to your routes, identified by
//! their handlers, to paths, signed so nobody can change them, and to the
//! assets packages serve.
//!
//! ```no_run
//! # async fn show() {}
//! # async fn unsubscribe() {}
//! # fn example() -> laravel::Result<()> {
//! use laravel::time::ToSpan;
//!
//! laravel::url::route(show, 1)?;                                    // http://localhost/users/1
//! laravel::url::to("/about");                                        // http://localhost/about
//! laravel::url::signed_route(unsubscribe, 1)?;
//! laravel::url::temporary_signed_route(unsubscribe, 1.day(), 1)?;
//! laravel::url::vendor_asset("billing", "app.css");
//! # Ok(())
//! # }
//! ```
//!
//! See [URL Generation](https://github.com/laravel/omega-framework/blob/main/docs/urls.md).

pub use crate::routing::signed::{Expiration, signed_route, temporary_signed_route};
pub use crate::routing::url::{Params, RouteParam, RouteParams, route, to, vendor_asset};

/// Why a request's signature isn't valid. Both are `403 Forbidden`s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidSignature {
    /// The signature is missing, or doesn't match the URL: it was changed,
    /// or never signed.
    #[error("Invalid signature.")]
    Incorrect,
    /// The signature is correct, but its time has passed.
    #[error("This link has expired.")]
    Expired,
}
