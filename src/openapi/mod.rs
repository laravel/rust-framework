//! An [OpenAPI 3.1](https://spec.openapis.org/oas/v3.1.0) document of the application's API
//! routes, inferred from the routes and their handlers.
//!
//! The document describes each route in the `api` group that has a handler and no domain. Derive
//! `schemars::JsonSchema` on the types your handlers take and return, and mark each handler with
//! [`operation`] to describe its input and responses. [`Router::openapi`](crate::routing::Router::openapi)
//! serves the document, and the `openapi:generate` command writes it to a file.
//!
//! ```
//! use laravel::http::Created;
//! use laravel::openapi;
//! use laravel::prelude::*;
//! use laravel::validation::{Valid, Validate};
//! use schemars::JsonSchema;
//!
//! #[derive(serde::Deserialize, Validate, JsonSchema)]
//! #[validate(anyone)]
//! pub struct NewUser {
//!     #[validate(required, max_length = 100)]
//!     name: String,
//! }
//!
//! #[derive(serde::Serialize, JsonSchema)]
//! pub struct User {
//!     id: u64,
//!     name: String,
//! }
//!
//! /// Create a user.
//! #[openapi::operation]
//! pub async fn store(Valid(user): Valid<NewUser>) -> laravel::Result<Created<User>> {
//!     Ok(Created(User { id: 1, name: user.name }))
//! }
//!
//! fn api(route: &mut Router) {
//!     route.post("/users", store);
//!     route.openapi("/openapi.json");
//! }
//! ```
//!
//! The document's `POST /api/users` has the summary "Create a user.", a JSON body whose `name` has
//! a `maxLength` of 100, a `201` response with a `User`, and the `422` and `500` errors.

mod commands;
mod document;
mod operation;

pub(crate) use self::commands::register as register_commands;
pub(crate) use self::document::document;

/// Describe a handler's operation in the OpenAPI document, from its doc comment and signature.
///
/// The doc comment's first paragraph is the operation's summary, and the rest is its description.
/// These arguments describe what the operation accepts:
///
/// - [`Valid<T>`](crate::validation::Valid) and [`ValidRequest<T>`](crate::validation::ValidRequest):
///   query parameters for `GET`, `HEAD`, `DELETE`, and `OPTIONS` routes, and a JSON body for the
///   others, with `T`'s validation rules as constraints, and a `422` response.
/// - [`Json<T>`](crate::http::Json): a JSON body.
/// - [`Params<T>`](crate::routing::Params): the path parameters' types.
///
/// These return types describe the responses: [`Json<T>`](crate::http::Json),
/// [`Created<T>`](crate::http::Created), [`NoContent`](crate::http::NoContent), `String` and
/// `&'static str`, [`Html`](crate::view::Html) and [`View`](crate::view::View), `()`, and a
/// `laravel::Result` of one of them, which adds a `500`. Other arguments and return types, such as
/// `Request` or `impl IntoResponse`, describe nothing.
///
/// ```
/// use laravel::openapi;
/// use laravel::prelude::*;
///
/// #[derive(serde::Serialize, schemars::JsonSchema)]
/// pub struct Health {
///     healthy: bool,
/// }
///
/// /// Check the service's health.
/// ///
/// /// Load balancers may call this as often as they like.
/// #[openapi::operation]
/// pub async fn health() -> Json<Health> {
///     Json(Health { healthy: true })
/// }
/// ```
///
/// The attribute leaves the function unchanged. It goes on a safe async function without
/// generic parameters or `self`:
///
/// ```compile_fail
/// #[laravel::openapi::operation]
/// async fn show<T>() {}
/// ```
pub use laravel_rust_macros::operation;

/// The prefix of a reference to a schema in the document's components.
const SCHEMAS: &str = "#/components/schemas/";

/// The name of the component a schema refers to, such as `User`.
pub(crate) fn referenced(schema: &serde_json::Value) -> Option<&str> {
    schema.get("$ref")?.as_str()?.strip_prefix(SCHEMAS)
}

#[doc(hidden)]
pub mod __private {
    use std::any::TypeId;
    use std::marker::PhantomData;

    pub use super::operation::{Operation, OperationInput, OperationOutput};

    /// A handler that [`operation`](super::operation) describes.
    #[derive(Debug)]
    pub struct Described {
        pub handler: fn() -> TypeId,
        pub describe: fn(&mut Operation<'_>),
    }

    inventory::collect!(Described);

    pub fn handler_id<H: 'static>(_: &H) -> TypeId {
        TypeId::of::<H>()
    }

    /// Selects the description of a type that has one, and nothing for other types, by autoref.
    pub struct Probe<T: ?Sized>(PhantomData<T>);

    impl<T: ?Sized> Probe<T> {
        #[must_use]
        pub const fn new() -> Self {
            Self(PhantomData)
        }
    }

    impl<T: ?Sized> std::fmt::Debug for Probe<T> {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Probe")
        }
    }

    impl<T: ?Sized> Default for Probe<T> {
        fn default() -> Self {
            Self::new()
        }
    }

    pub trait DescribeInput {
        fn describe_input(&self, operation: &mut Operation<'_>);
    }

    impl<T: OperationInput + ?Sized> DescribeInput for &Probe<T> {
        fn describe_input(&self, operation: &mut Operation<'_>) {
            T::describe(operation);
        }
    }

    pub trait DescribeOutput {
        fn describe_output(&self, operation: &mut Operation<'_>);
    }

    impl<T: OperationOutput + ?Sized> DescribeOutput for &Probe<T> {
        fn describe_output(&self, operation: &mut Operation<'_>) {
            T::describe(operation);
        }
    }

    pub trait Undescribed {
        fn describe_input(&self, _: &mut Operation<'_>) {}

        fn describe_output(&self, _: &mut Operation<'_>) {}
    }

    impl<T: ?Sized> Undescribed for Probe<T> {}
}
