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
//! See [URL generation](https://github.com/laravel/rust-framework/blob/1.x/docs/urls.md).

#[doc(inline)]
pub use laravel_http::url::{
    InvalidSignature, RouteParam, RouteParams, route, signed_route, temporary_signed_route, to, vendor_asset,
};
