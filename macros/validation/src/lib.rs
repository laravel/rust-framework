//! Laravel for Rust's `Validate` derive. Use it through the `laravel` crate, which re-exports and documents it as
//! `laravel::validation::Validate`.

mod validation;

use laravel_rust_macro_support::{self as syntax, expand};
use proc_macro::TokenStream;

#[proc_macro_derive(Validate, attributes(validate, transform, serde))]
pub fn validate(input: TokenStream) -> TokenStream {
    expand(input, validation::expand)
}

#[proc_macro_derive(ValidateInput, attributes(validate, transform, serde, wayfinder))]
pub fn validate_input(input: TokenStream) -> TokenStream {
    expand(input, |input| validation::expand_input(input, true))
}

#[proc_macro_derive(QueryInput, attributes(validate, transform, serde))]
pub fn query_input(input: TokenStream) -> TokenStream {
    expand(input, validation::expand_query)
}
