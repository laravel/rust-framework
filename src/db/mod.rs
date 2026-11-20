//! Database connections, raw SQL, and transactions.
//!
//! Most handlers read or write a few rows. This module runs that SQL on the connections your
//! database configuration defines. [`query!`] binds the Rust values it captures as query parameters,
//! [`table`] starts a [query builder](Builder), and [`transaction`] runs writes that must succeed or
//! fail together. Each connection opens its pool on the first query, and a connection with read
//! replicas sends reads to them. The [database guide](https://github.com/laravel/rust-framework/blob/1.x/docs/database.md)
//! covers configuration and the common queries.
//!
//! ```no_run
//! # async fn example() -> laravel::Result<()> {
//! use laravel::db;
//!
//! let active = true;
//! let users = db::query!("SELECT id, name FROM users WHERE active = {active}")
//!     .select()
//!     .await?;
//!
//! for user in users {
//!     let name: String = user.try_get("name")?;
//! }
//!
//! db::transaction(async |tx| {
//!     db::query!(tx, "UPDATE accounts SET balance = balance - 25 WHERE id = 1").update().await?;
//!     db::query!(tx, "UPDATE accounts SET balance = balance + 25 WHERE id = 2").update().await?;
//!     Ok(())
//! })
//! .await?;
//! # Ok(()) }
//! ```
//!
//! [`default_connection`] and [`connection`] return an [`AnyConnection`], which works with every
//! enabled driver. [`connection_for`] returns a [`Connection`] for one `SQLx` backend, for code that
//! needs the native driver.

mod commands;
mod provider;
mod seed;

#[doc(inline)]
pub use laravel_database::db::*;

pub(crate) use self::commands::register as register_commands;
pub(crate) use self::provider::DatabaseServiceProvider;
pub(crate) use self::seed::register as register_seed_command;
