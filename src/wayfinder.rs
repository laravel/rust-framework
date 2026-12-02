//! TypeScript for your frontend, generated from your routes and types, in the style of
//! [Laravel Wayfinder](https://github.com/laravel/wayfinder).
//!
//! With the `wayfinder` feature on, the `wayfinder:generate` command writes a TypeScript function
//! for each route's handler, and a type for each model, enum, and request input. `#[model]`,
//! `#[derive(Enum)]`, `#[laravel::input]`, and the other derives describe their types for you;
//! derive [`TypeScript`](derive@TypeScript) on your other `Serialize` and `Deserialize` types.
//! Without the feature, the derives describe nothing, so a type may derive `TypeScript` either
//! way.

#[cfg(feature = "wayfinder")]
#[doc(inline)]
pub use laravel_core::wayfinder::*;
/// Describe a type for `wayfinder:generate`, following its Serde attributes.
pub use laravel_rust_macros::TypeScript;
