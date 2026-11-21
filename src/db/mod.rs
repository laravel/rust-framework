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

pub(crate) use laravel_database::db::*;
#[doc(hidden)]
pub use laravel_database::db::{
    __DeserializeOwned, __Migration, __Seeder, __Serialize, __Step, __StepFuture, __decode_enum,
    __query_default_connection, __seed, Seeders, values,
};
#[doc(inline)]
pub use laravel_database::db::{
    AfterCommitError, AnyConnection, AnyQuery, AnyQueryResult, AnyResultSet, AnyRow, AnyTransaction, Backend, Binding,
    Builder, ColumnIndex, Condition, Connection, DatabaseManager, Decode, Direction, Driver, Embed, EncodedJson, Enum,
    Expr, FromRow, InOrderOfColumn, IntoColumn, IntoCondition, IntoExpr, IntoList, IntoRows, IntoSelections,
    IntoUpdates, Json, JsonElement, Literal, Migrations, MultipleRecordsFound, Newtype, Nullable, Order, OrderColumn,
    Query, QueryError, QueryInfo, Raw, RecordNotFound, ResultSet, Search, Selection, Source, Sql, Transaction, Value,
    Values, Vector, after_commit, all, any, begin, col, connection, connection_for, default_connection,
    default_connection_for, excluded, exists, expr, is_lost_connection, is_unique_violation, listen, manager,
    migrations, query, random, raw, schema, search, seeder, sqlx, sub, table, transaction, transaction_with_attempts,
    using_connection, vector,
};

pub(crate) use self::commands::register as register_commands;
pub(crate) use self::provider::DatabaseServiceProvider;
pub(crate) use self::seed::register as register_seed_command;
