//! Laravel for Rust's procedural macros for queries, migrations, and seeders.
//!
//! Use these macros through the `laravel` crate, which re-exports and documents them:
//!
//! - `laravel::db::{query!, raw!, migrations!, schema!, seeder, FromRow, Json, Enum, Newtype, Embed}`
//! - `laravel::cache::tables!`, `laravel::feature::table!`, `laravel::queue::tables!`,
//!   `laravel::session::table!`, and `laravel::workflow::tables!`

mod binding;
mod embeddable;
mod from_row;
mod migrations;
mod query;
mod schema;
mod seeder;
mod tables;

use laravel_rust_macro_support::{self as syntax, attribute, expand};
use proc_macro::TokenStream;
use syn::parse::Nothing;

#[proc_macro_derive(FromRow, attributes(db))]
pub fn from_row(input: TokenStream) -> TokenStream {
    expand(input, from_row::expand)
}

#[proc_macro_derive(Json, attributes(typescript))]
pub fn json(input: TokenStream) -> TokenStream {
    expand(input, |input: syn::DeriveInput| {
        with_typescript(&input.clone(), Ok(binding::expand_json(input)))
    })
}

#[proc_macro_derive(Enum, attributes(typescript))]
pub fn database_enum(input: TokenStream) -> TokenStream {
    expand(input, |input: syn::DeriveInput| {
        with_typescript(&input.clone(), binding::expand_enum(input))
    })
}

#[proc_macro_derive(Newtype, attributes(typescript))]
pub fn newtype(input: TokenStream) -> TokenStream {
    expand(input, |input: syn::DeriveInput| {
        with_typescript(&input.clone(), binding::expand_newtype(input))
    })
}

#[proc_macro_derive(Embed, attributes(typescript))]
pub fn embeddable(input: TokenStream) -> TokenStream {
    expand(input, |input: syn::DeriveInput| {
        with_typescript(&input.clone(), embeddable::expand(input))
    })
}

/// The derive's expansion, then the type's TypeScript for `wayfinder:generate`.
fn with_typescript(
    input: &syn::DeriveInput,
    expansion: syn::Result<proc_macro2::TokenStream>,
) -> syn::Result<proc_macro2::TokenStream> {
    let mut expansion = expansion?;
    expansion.extend(syntax::typescript::expand(
        input,
        &syntax::typescript::Options::default(),
    )?);
    Ok(expansion)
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

#[proc_macro]
pub fn cache_tables(input: TokenStream) -> TokenStream {
    expand(input, |Nothing| Ok(tables::cache()))
}

#[proc_macro]
pub fn queue_tables(input: TokenStream) -> TokenStream {
    expand(input, |Nothing| Ok(tables::queue()))
}

#[proc_macro]
pub fn session_table(input: TokenStream) -> TokenStream {
    expand(input, |Nothing| Ok(tables::session()))
}

#[proc_macro]
pub fn feature_table(input: TokenStream) -> TokenStream {
    expand(input, |Nothing| Ok(tables::feature()))
}

#[proc_macro]
pub fn workflow_tables(input: TokenStream) -> TokenStream {
    expand(input, |Nothing| Ok(tables::workflow()))
}

#[proc_macro]
pub fn schema(input: TokenStream) -> TokenStream {
    expand(input, schema::expand)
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
