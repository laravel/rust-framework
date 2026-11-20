//! Models: structs that are rows of a table, with typed columns and queries.
//!
//! Most of an application's work is reading and writing rows, such as users and their posts.
//! [`#[model]`](model) makes a struct the model of a table. The struct gets a typed [`Column`]
//! constant per field, queries that return the struct, creates and updates whose values the
//! compiler checks against the columns' types, and relations that load related models.
//!
//! ```no_run
//! # async fn example() -> laravel::Result<()> {
//! use laravel::model::model;
//! use laravel::time::Timestamp;
//!
//! #[model]
//! pub struct User {
//!     pub id: i64,
//!     pub name: String,
//!     pub email: String,
//!     pub votes: i64,
//!     pub created_at: Timestamp,
//!     pub updated_at: Timestamp,
//! }
//!
//! let popular: Vec<User> = User::query()
//!     .filter(User::votes.gt(100) & User::email.ends_with("@laravel.com"))
//!     .order_by(User::name)
//!     .get()
//!     .await?;
//! # Ok(()) }
//! ```
//!
//! The [models guide](https://github.com/laravel/rust-framework/blob/1.x/docs/models.md) covers
//! declaring, querying, and writing models, and the
//! [relationships guide](https://github.com/laravel/rust-framework/blob/1.x/docs/model-relationships.md)
//! covers relations.

mod queued;
mod route;
mod users;

#[doc(inline)]
pub use laravel_database::model::*;

#[doc(hidden)]
pub use self::queued::__RowIsGone;
#[doc(hidden)]
pub use self::route::{
    __RouteScope, __Side, __bind, __find_by_route_key, __find_in_route, __route_field, __scope_owned, __scope_through,
};
pub use self::users::Users;
