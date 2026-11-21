//! Laravel for Rust's procedural macros for validation, authentication, and routing. Use them through the `laravel`
//! crate, which re-exports and documents them:
//!
//! - `#[laravel::auth::page]` and `laravel::auth::{Authenticatable, MustVerifyEmail, policy}`
//! - `#[laravel::form]` and `laravel::validation::Validate`
//! - `#[laravel::http::middleware]`
//! - `laravel::routing::{resource!, debug_handler}`

mod auth_page;
mod authenticatable;
mod debug_handler;
mod form;
mod middleware;
mod policy;
mod resource;
mod validation;

use laravel_rust_macro_support::{self as syntax, NoArguments, attribute, expand};
use proc_macro::TokenStream;

#[proc_macro_derive(Authenticatable, attributes(auth))]
pub fn authenticatable(input: TokenStream) -> TokenStream {
    expand(input, authenticatable::expand)
}

#[proc_macro_derive(MustVerifyEmail, attributes(auth))]
pub fn must_verify_email(input: TokenStream) -> TokenStream {
    expand(input, authenticatable::expand_must_verify_email)
}

#[proc_macro_attribute]
pub fn auth_page(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[laravel::auth::page]` goes on the async handler of the page",
        auth_page::expand,
    )
}

#[proc_macro_attribute]
pub fn form(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[laravel::form]` goes on a struct with named fields",
        form::expand,
    )
}

#[proc_macro_derive(Validate, attributes(validate, serde))]
pub fn validate(input: TokenStream) -> TokenStream {
    expand(input, validation::expand)
}

#[proc_macro]
pub fn resource(input: TokenStream) -> TokenStream {
    expand(input, resource::expand)
}

#[proc_macro_attribute]
pub fn debug_handler(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[debug_handler]` goes on a handler function",
        |NoArguments, function| debug_handler::expand(function),
    )
}

#[proc_macro_attribute]
pub fn middleware(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[middleware]` goes on an async function",
        |NoArguments, function| middleware::expand(function),
    )
}

#[proc_macro_attribute]
pub fn policy(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[policy]` goes on the impl of a policy struct, as in `#[policy] impl PostPolicy { .. }`",
        |NoArguments, implementation| policy::expand(implementation),
    )
}
