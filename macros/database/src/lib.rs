//! Laravel for Rust's procedural macros for models and queries. Use them through the `laravel` crate, which
//! re-exports and documents them:
//!
//! - `laravel::db::{query!, raw!, migrations!, seeder, FromRow, Json, Enum, Newtype, Embed}`
//! - `#[laravel::model::model]`, `#[laravel::model::factory]`, `#[laravel::model::join_row]`,
//!   `laravel::model::Fill`, and `laravel::model::{create!, update!}`

mod binding;
mod embeddable;
mod factory;
mod fill;
mod from_row;
mod join_row;
mod migrations;
mod model;
mod morph;
mod query;
mod relation;
mod seeder;
mod write;

use laravel_rust_macro_support::{self as syntax, NoArguments, attribute, expand};
use proc_macro::TokenStream;

#[proc_macro_derive(FromRow, attributes(db))]
pub fn from_row(input: TokenStream) -> TokenStream {
    expand(input, from_row::expand)
}

#[proc_macro_attribute]
pub fn model(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[model]` goes on a struct with named fields, as in `#[model] pub struct Post { pub id: i64 }`",
        model::expand,
    )
}

#[proc_macro_attribute]
pub fn factory(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[factory]` goes on a unit struct, as in `#[factory(User)] pub struct UserFactory;`",
        factory::expand,
    )
}

#[proc_macro_attribute]
pub fn morph(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[morph]` goes on an enum of models, as in `#[morph] pub enum Commentable { Post(Post) }`",
        |NoArguments, item| morph::expand(item),
    )
}

#[proc_macro_attribute]
pub fn join_row(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[join_row]` goes on a struct with a field per column of the join table",
        join_row::expand,
    )
}

#[proc_macro_derive(Fill, attributes(fill, fills))]
pub fn fill(input: TokenStream) -> TokenStream {
    expand(input, fill::expand)
}

#[proc_macro]
pub fn create(input: TokenStream) -> TokenStream {
    expand(input, write::expand_create)
}

#[proc_macro]
pub fn row(input: TokenStream) -> TokenStream {
    expand(input, write::expand_row)
}

#[proc_macro]
pub fn update(input: TokenStream) -> TokenStream {
    expand(input, write::expand_update)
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
