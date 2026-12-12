//! TypeScript for your frontend, generated from your routes and types, in the style of
//! [Laravel Wayfinder](https://github.com/laravel/wayfinder).
//!
//! With the `wayfinder` feature on, the `wayfinder:generate` command writes a TypeScript function
//! for each route's handler, and a type for each model, enum, and request input. `#[model]`,
//! `#[derive(Enum)]`, `#[laravel::input]`, and the other derives describe their types for you;
//! derive [`Wayfinder`](derive@Wayfinder) on your other `Serialize` and `Deserialize` types.
//! Without the feature, the derives describe nothing, so a type may derive `Wayfinder` either
//! way.

/// Describe a type for `wayfinder:generate`, following its Serde attributes.
pub use laravel_core::Wayfinder;
#[cfg(feature = "wayfinder")]
#[doc(inline)]
pub use laravel_core::wayfinder::*;

// A nested input describes its fields but can't appear in Valid or ValidRequest without authorization...
#[cfg(feature = "wayfinder")]
#[doc(hidden)]
pub mod __input {
    use std::any::TypeId;

    use super::__private::Probe;
    use crate::validation::{Valid, ValidRequest, ValidatesRequest};

    pub trait Input {
        fn extractors(self) -> &'static [TypeId];
    }

    impl<T: ValidatesRequest + 'static> Input for &Probe<T> {
        fn extractors(self) -> &'static [TypeId] {
            const { &[TypeId::of::<Valid<T>>(), TypeId::of::<ValidRequest<T>>()] }
        }
    }

    impl<T> Input for &&Probe<T> {
        fn extractors(self) -> &'static [TypeId] {
            &[]
        }
    }
}
