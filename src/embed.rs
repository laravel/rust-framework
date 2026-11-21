//! Files compiled into the binary, so a deployed application has them:
//! packages' views and assets, made with [`embed!`](crate::embed!).
//!
//! A Rust binary is deployed without its dependencies' sources, so
//! packages embed their files instead.

#[doc(inline)]
pub use laravel_core::embed::Embedded;
