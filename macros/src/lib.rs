//! Laravel for Rust's procedural macros. Use them through the `laravel` crate, which re-exports
//! and documents them:
//!
//! - `#[laravel::auth::page]` and `laravel::auth::{Authenticatable, MustVerifyEmail, policy}`
//! - `laravel::embed!`, `#[laravel::form]`, `#[laravel::once]` and `#[laravel::test]`
//! - `laravel::config::Section` and `#[laravel::config::section]`
//! - `#[laravel::console::command]`
//! - `#[laravel::container::singleton]` and `#[laravel::container::bind]`
//! - `laravel::db::{query!, raw!, migrations!, seeder, FromRow, Json, Enum, Newtype, Embed}`
//! - `#[laravel::event::listener]` and `laravel::event::Event`
//! - `#[laravel::feature::flag]`
//! - `laravel::mail::Mailable`
//! - `#[laravel::model::model]`, `#[laravel::model::factory]`, `#[laravel::model::join_row]`,
//!   `laravel::model::Fill`, and `laravel::model::{create!, update!}`
//! - `#[laravel::notification]` and `#[laravel::notification::channel]`
//! - `laravel::exceptions::Status`
//! - `#[laravel::http::middleware]`
//! - `#[laravel::queue::job]`, `#[laravel::queue::middleware]`, `#[laravel::queue::callback]` and
//!   `laravel::queue::Queueable`
//! - `laravel::routing::{resource!, debug_handler}`
//! - `#[laravel::schedule::tasks]`
//! - `laravel::slack::markdown!` and `#[laravel::slack::action]`
//! - `laravel::validation::Validate`

mod auth_page;
mod authenticatable;
mod binding;
mod command;
mod debug_handler;
mod embed;
mod embeddable;
mod event;
mod factory;
mod feature;
mod fill;
mod form;
mod from_row;
mod job;
mod job_middleware;
mod join_row;
mod listener;
mod mailable;
mod middleware;
mod migrations;
mod model;
mod morph;
mod notification;
mod once;
mod policy;
mod query;
mod queue;
mod queue_callback;
mod queueable;
mod relation;
mod resource;
mod schedule;
mod section;
mod seeder;
mod service;
mod slack;
mod status;
mod syntax;
mod testing;
mod validation;
mod workflow;
mod write;

use proc_macro::TokenStream;
use syn::parse::Parse;

/// Parse a macro's input and expand it, turning either step's error into a compile error.
fn expand<T: Parse>(
    input: TokenStream,
    expand: impl FnOnce(T) -> syn::Result<proc_macro2::TokenStream>,
) -> TokenStream {
    syn::parse(input)
        .and_then(expand)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Parse an attribute macro's arguments and the item it's on, then expand them. An item of
/// another kind fails with `placement`, which says where the attribute goes.
fn attribute<A: Parse, T: Parse>(
    args: TokenStream,
    input: TokenStream,
    placement: &str,
    expand_item: impl FnOnce(A, T) -> syn::Result<proc_macro2::TokenStream>,
) -> TokenStream {
    syntax::item(input.into(), placement)
        .and_then(|item| expand_item(syn::parse(args)?, item))
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// The arguments of an attribute that takes none.
struct NoArguments;

impl Parse for NoArguments {
    fn parse(input: syn::parse::ParseStream) -> syn::Result<Self> {
        let args: proc_macro2::TokenStream = input.parse()?;
        if args.is_empty() {
            return Ok(Self);
        }

        Err(syn::Error::new_spanned(args, "this attribute takes no arguments"))
    }
}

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

#[proc_macro_attribute]
pub fn form(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[laravel::form]` goes on a struct with named fields",
        form::expand,
    )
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

#[proc_macro_derive(Validate, attributes(validate, serde))]
pub fn validate(input: TokenStream) -> TokenStream {
    expand(input, validation::expand)
}

#[proc_macro_attribute]
pub fn command(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[command]` goes on an async function, or on the impl of a command struct",
        command::expand,
    )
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

#[proc_macro_attribute]
pub fn listener(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[listener]` goes on an async function, or with `queued` on the impl of a listener struct",
        listener::expand,
    )
}

#[proc_macro_attribute]
pub fn flag(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[flag]` goes on the function that resolves a feature",
        feature::expand,
    )
}

#[proc_macro_derive(Event, attributes(event))]
pub fn event(input: TokenStream) -> TokenStream {
    expand(input, event::expand)
}

#[proc_macro_derive(Queueable, attributes(serde))]
pub fn queueable(input: TokenStream) -> TokenStream {
    expand(input, queueable::expand)
}

#[proc_macro_derive(Mailable, attributes(mail))]
pub fn mailable(input: TokenStream) -> TokenStream {
    expand(input, mailable::expand)
}

#[proc_macro_derive(Status, attributes(status))]
pub fn status(input: TokenStream) -> TokenStream {
    expand(input, status::expand)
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
pub fn notification(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[notification]` goes on the impl of a notification struct",
        |NoArguments, implementation| notification::expand(implementation),
    )
}

#[proc_macro_attribute]
pub fn notification_channel(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[notification::channel]` goes on the impl of a channel struct",
        notification::expand_channel,
    )
}

#[proc_macro]
pub fn slack_markdown(input: TokenStream) -> TokenStream {
    expand(input, slack::expand_markdown)
}

#[proc_macro_attribute]
pub fn slack_action(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[slack::action]` goes on the impl of an action struct",
        slack::expand_action,
    )
}

#[proc_macro_attribute]
pub fn job(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[job]` goes on the impl of a job struct, as in `#[job] impl SendWelcomeEmail { .. }`",
        job::expand,
    )
}

#[proc_macro_attribute]
pub fn workflow(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[workflow]` goes on the impl of a workflow struct, as in `#[workflow] impl OnboardUser { .. }`",
        workflow::expand,
    )
}

#[proc_macro_attribute]
pub fn job_middleware(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[middleware]` goes on an async function",
        |NoArguments, function| job_middleware::expand(function),
    )
}

#[proc_macro_attribute]
pub fn queue_callback(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[callback]` goes on an async function or an inherent impl",
        queue_callback::expand_item,
    )
}

#[proc_macro_derive(Section, attributes(env, section))]
pub fn section(input: TokenStream) -> TokenStream {
    expand(input, section::expand)
}

#[proc_macro_attribute]
pub fn config_section(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[config::section]` goes on a function, such as `fn cache(env: &Env) -> Cache`",
        |NoArguments, function| section::expand_function(function),
    )
}

#[proc_macro_attribute]
pub fn schedule_tasks(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[schedule::tasks]` goes on a function, such as `fn schedule(schedule: &mut Schedule)`",
        |NoArguments, function| schedule::expand(function),
    )
}

#[proc_macro_attribute]
pub fn singleton(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[singleton]` goes on an async function that returns the service, or on a struct",
        |args, item| service::expand(args, item, service::Lifetime::Singleton),
    )
}

#[proc_macro_attribute]
pub fn bind(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[bind]` goes on an async function that returns the service, or on a struct",
        |args, item| service::expand(args, item, service::Lifetime::Transient),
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

#[proc_macro_attribute]
pub fn once(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[laravel::once]` goes on a function",
        |NoArguments, function| once::expand(function),
    )
}

#[proc_macro_attribute]
pub fn test(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[laravel::test]` goes on a test function",
        testing::expand,
    )
}

#[proc_macro]
pub fn embed(input: TokenStream) -> TokenStream {
    expand(input, embed::expand)
}
