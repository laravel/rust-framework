//! The core of Laravel for Rust: errors, the context, the service container, and configuration.
//!
//! This crate is part of `laravel-rust`, which re-exports everything in it. Depend on `laravel-rust`
//! instead: this crate's API can change in any release.

extern crate self as laravel;

#[doc(hidden)]
pub mod auth;
#[doc(hidden)]
pub mod clock;
pub mod config;
pub mod container;
pub mod context;
#[doc(hidden)]
pub mod cookie;
pub mod crypt;
#[cfg(feature = "database")]
#[doc(hidden)]
pub mod db;
pub mod embed;
#[doc(hidden)]
pub mod error;
#[doc(hidden)]
pub mod errors;
#[doc(hidden)]
pub mod event;
#[doc(hidden)]
pub mod foundation;
pub mod hash;
#[doc(hidden)]
pub mod html;
#[doc(hidden)]
pub mod http;
pub mod lottery;
#[doc(hidden)]
pub mod mail;
#[doc(hidden)]
pub mod notification;
pub mod numeric;
pub mod str;
pub mod stream;
pub mod task;
#[doc(hidden)]
pub mod testing;
pub mod time;
#[doc(hidden)]
pub mod tls;
#[doc(hidden)]
pub mod type_map;
#[doc(hidden)]
pub mod validation;
#[cfg(feature = "wayfinder")]
pub mod wayfinder;

#[doc(hidden)]
pub use inventory as __inventory;

/// Expand to the items when the `wayfinder` feature is on, and to nothing otherwise, so macros
/// can always describe their types for `wayfinder:generate`.
#[cfg(feature = "wayfinder")]
#[doc(hidden)]
#[macro_export]
macro_rules! __wayfinder {
    ($($item:tt)*) => { $($item)* };
}

#[cfg(not(feature = "wayfinder"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __wayfinder {
    ($($item:tt)*) => {};
}

/// Expand to the items when the `inertia` feature is on, and to nothing otherwise, so a type
/// marked `#[wayfinder(shared)]` may be Inertia's shared props either way.
#[cfg(feature = "inertia")]
#[doc(hidden)]
#[macro_export]
macro_rules! __inertia {
    ($($item:tt)*) => { $($item)* };
}

#[cfg(not(feature = "inertia"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __inertia {
    ($($item:tt)*) => {};
}

pub use crate::clock::now;
pub use crate::config::config;
pub use crate::container::resolve;
pub use crate::context::{once, once_for};
pub use crate::error::{Error, ErrorContext, OrAbort, Result, abort, abort_if, abort_unless, abort_with, report};

/// The framework's version, which every crate of the framework shares.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
