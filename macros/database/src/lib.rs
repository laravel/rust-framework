//! Laravel for Rust's procedural macros for queries, migrations, and seeders.
//!
//! Use these macros through the `laravel` crate, which re-exports and documents them:
//!
//! - `laravel::db::{query!, raw!, migrations!, seeder, FromRow, Json, Enum, Newtype, Embed}`

mod binding;
mod embeddable;
mod from_row;
mod migrations;
mod query;
mod seeder;

use laravel_rust_macro_support::{self as syntax, attribute, expand};
use proc_macro::TokenStream;

#[proc_macro_derive(FromRow, attributes(db))]
pub fn from_row(input: TokenStream) -> TokenStream {
    expand(input, from_row::expand)
}

#[proc_macro_derive(Json)]
pub fn json(input: TokenStream) -> TokenStream {
    expand(input, |input| Ok(binding::expand_json(input)))
}

#[proc_macro_derive(Enum)]
pub fn database_enum(input: TokenStream) -> TokenStream {
    expand(input, binding::expand_enum)
}

#[proc_macro_derive(Newtype)]
pub fn newtype(input: TokenStream) -> TokenStream {
    expand(input, binding::expand_newtype)
}

#[proc_macro_derive(Embed)]
pub fn embeddable(input: TokenStream) -> TokenStream {
    expand(input, embeddable::expand)
}

#[proc_macro]
pub fn query(input: TokenStream) -> TokenStream {
    expand(input, query::expand)
}

#[proc_macro]
pub fn raw(input: TokenStream) -> TokenStream {
    expand(input, query::expand_raw)
}

#[proc_macro]
pub fn migrations(input: TokenStream) -> TokenStream {
    expand(input, migrations::expand)
}

#[proc_macro_attribute]
pub fn seeder(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[seeder]` goes on an async function, such as `async fn users() -> laravel::Result<()>`",
        seeder::expand,
    )
}
