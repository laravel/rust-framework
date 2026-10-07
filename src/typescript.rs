//! TypeScript types for your Rust types, so the frontend knows the props
//! each page receives.
//!
//! Derive [`Type`] alongside `Serialize` on the types your pages' props
//! use. With [Wayfinder](https://github.com/laravel/omega-framework/blob/main/docs/wayfinder.md#page-types)
//! generating, rendering a page then learns its props' types:
//!
//! ```
//! use laravel::prelude::*;
//! use serde::Serialize;
//!
//! #[derive(Serialize, Type)]
//! #[serde(rename_all = "camelCase")]
//! struct Order {
//!     id: u32,
//!     total_price: f64,
//! }
//! ```
//!
//! Types follow their `serde` attributes. The derive finds the types it
//! needs through the prelude, so import it with `use laravel::prelude::*`.

pub use specta::Type;

#[doc(hidden)]
pub use specta;
