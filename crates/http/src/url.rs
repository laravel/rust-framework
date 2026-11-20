//! `laravel::url`, which the `laravel-rust` package documents.

pub use crate::routing::signed::{signed_route, temporary_signed_route};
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
