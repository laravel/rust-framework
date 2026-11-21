//! Join rows: the columns of a `#[belongs_to_many]` relation's join table, which the related models
//! that a query loads hold beside them.

use std::borrow::Borrow;
use std::fmt;
use std::marker::PhantomData;
use std::ops::Deref;
use std::panic::Location;
use std::sync::Arc;

use futures_util::TryStreamExt;
use futures_util::stream::BoxStream;
use serde::{Deserialize, Serialize};

use super::Loader;
use super::query::key_is;
use super::relation::load_all;
use super::{Column, Model, ModelNotFound};
use crate::Result;
use crate::db::{AnyRow, Builder, Expr, FromRow, IntoExpr, Selection, Values, col};
use crate::pagination::{Paginate, Paginator, SimplePaginator};
use crate::time::{Timestamp, ZonedDateTime};
use crate::validation::Sometimes;

/// The columns of a join table that a `#[belongs_to_many]` relation reads with its related
/// models, such as when a user's role expires. Mark a struct with a field per column
/// [`#[join_row]`](crate::model::join_row), and name the struct as the relation field's second
/// type parameter:
///
/// ```no_run
/// use laravel::model::{BelongsToMany, join_row, model};
/// use laravel::time::Timestamp;
///
/// #[join_row(table = "role_user")]
/// pub struct Membership {
///     pub expires_at: Option<Timestamp>,
///     pub created_at: Timestamp,
///     pub updated_at: Timestamp,
/// }
///
/// #[model]
/// pub struct User {
///     pub id: i64,
///     #[belongs_to_many]
///     pub roles: BelongsToMany<Role, Membership>,
/// }
///
/// #[model]
/// pub struct Role {
///     pub id: i64,
///     pub name: String,
/// }
///
/// # async fn example() -> laravel::Result<()> {
/// let user = User::query().with(User::roles).find_or_fail(1).await?;
/// for role in &user.roles {
///     println!("{} until {:?}", role.name, role.join.expires_at);
/// }
/// # Ok(()) }
/// ```
///
/// The table is the struct's name in snake case, such as `role_user` for `RoleUser`, or the one
/// that `#[join_row(table = "..")]` names. `#[column("..")]` reads a field from another column,
/// and `#[default]` marks a column with a database default. Like `#[model]`, the attribute
/// derives `Clone`, `Debug`, and serde's `Serialize`, and it adds a typed
/// [`Column`](super::Column) constant per field, such as `Membership::expires_at`, which filters
/// and orders the queries that join the table: the relation's own query, the clauses of an eager
/// load, `has_where`, and `with_count`.
///
/// Writes take the row's values from [`joined!`](crate::model::joined), or from the builder that
/// the attribute's `values()` starts, such as `Membership::values()`. A `created_at` or
/// `updated_at` field gets `laravel::now()` when `attach` and `sync` insert a
/// join row, and `updated_at` gets a new value when `update_join_row` and `sync` change one,
/// unless the values set it. `attach` fails before the query when a join row lacks a column
/// that isn't an `Option`, `#[default]`, a timestamp, or an `id` that the database generates.
pub trait JoinRow: Clone + Send + Sync + 'static {
    /// The join table.
    const TABLE: &'static str;

    #[doc(hidden)]
    const __COLUMNS: &'static [JoinColumn];

    #[doc(hidden)]
    const __CREATED_AT: Option<&'static str>;

    #[doc(hidden)]
    const __UPDATED_AT: Option<&'static str>;

    #[doc(hidden)]
    fn __from_row(row: &AnyRow) -> Result<Self>;
}

/// A column of a [`JoinRow`].
#[doc(hidden)]
#[derive(Debug)]
pub struct JoinColumn {
    pub name: &'static str,
    /// The name that a query selects the column under, so it can't take a related model's column
    /// of the same name.
    pub selected: &'static str,
    /// Whether an insert must give the column a value.
    pub required: bool,
}

/// A related model with the row of the join table that links it to its parent, as a
/// `BelongsToMany<Role, Membership>` holds them. It derefs to the model, and `join` holds the
/// row.
///
/// It serializes as the model's fields with the row under `join`. A model that the join table
/// links to the parent twice appears twice, each time with its own row, and the relation's
/// writes that take it, such as `detach` and `update_join_row`, change both rows, because they
/// find rows by the model's key.
///
/// ```no_run
/// # use laravel::model::{BelongsToMany, Joined, join_row, model};
/// # use laravel::time::Timestamp;
/// # #[join_row(table = "role_user")] pub struct Membership { pub expires_at: Option<Timestamp> }
/// # #[model] pub struct User { pub id: i64, #[belongs_to_many] pub roles: BelongsToMany<Role, Membership> }
/// # #[model] pub struct Role { pub id: i64, pub name: String }
/// # fn example(user: User) {
/// let role: &Joined<Role, Membership> = &user.roles[0];
/// let name: &str = &role.name;
/// let expires_at = role.join.expires_at;
///
/// let Joined { model: role, join } = role.clone();
/// # }
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Joined<N, J> {
    /// The related model.
    #[serde(flatten)]
    pub model: N,
    /// The join table's row.
    pub join: J,
}

impl<N, J> Deref for Joined<N, J> {
    type Target = N;

    fn deref(&self) -> &N {
        &self.model
    }
}

/// What a `BelongsToMany` field holds for each related model: the model alone, for `()`, or the
/// model with its join row, for a [`JoinRow`].
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a join row",
    label = "expected a struct marked `#[join_row]`",
    note = "mark a struct of the join table's columns `#[join_row]`, or leave out the second type parameter"
)]
pub trait JoinItem<N>: Clone + Send + Sync + 'static {
    /// What the field holds for each related model.
    type Item: Send + Sync + 'static;

    /// The values that the relation's writes take for a join row: [`Values`] without a join
    /// row, or the [`JoinValues`] of the join row.
    type Values: Clone + Send + Sync + 'static;

    /// The columns that `values` set.
    fn __values(values: Self::Values) -> Values;

    /// Add the join row's columns to a query of the related models.
    fn __select(columns: &mut Vec<Selection>);

    fn __decode(row: &AnyRow) -> Result<Self>;

    fn __item(model: N, join: Self) -> Self::Item;

    fn __model_mut(item: &mut Self::Item) -> &mut N;

    /// The join row of a model that a create wrote, when it has no columns to read.
    fn __unwritten() -> Option<Self>;
}

impl<N: Send + Sync + 'static> JoinItem<N> for () {
    type Item = N;
    type Values = Values;

    fn __values(values: Values) -> Values {
        values
    }

    fn __select(_: &mut Vec<Selection>) {}

    fn __decode(_: &AnyRow) -> Result<Self> {
        Ok(())
    }

    fn __item(model: N, (): Self) -> N {
        model
    }

    fn __model_mut(item: &mut N) -> &mut N {
        item
    }

    fn __unwritten() -> Option<Self> {
        Some(())
    }
}

impl<N: Send + Sync + 'static, J: JoinRow> JoinItem<N> for J {
    type Item = Joined<N, J>;
    type Values = JoinValues<J>;

    fn __values(values: JoinValues<J>) -> Values {
        values.into_values()
    }

    fn __select(columns: &mut Vec<Selection>) {
        columns.extend(
            J::__COLUMNS
                .iter()
                .map(|column| col(format!("{}.{}", J::TABLE, column.name)).alias(column.selected)),
        );
    }

    fn __decode(row: &AnyRow) -> Result<Self> {
        J::__from_row(row)
    }

    fn __item(model: N, join: Self) -> Joined<N, J> {
        Joined { model, join }
    }

    fn __model_mut(item: &mut Joined<N, J>) -> &mut N {
        &mut item.model
    }

    fn __unwritten() -> Option<Self> {
        None
    }
}

/// Values for the columns of a join row `J`, which [`joined!`](crate::model::joined) builds, for
/// the writes of a relation whose join row is `J`. The writes also take the builder that
/// `Membership::values()` returns.
#[must_use = "join-row values do nothing until a write takes them"]
pub struct JoinValues<J> {
    values: Values,
    row: PhantomData<fn() -> J>,
}

impl<J> JoinValues<J> {
    #[doc(hidden)]
    pub fn __new() -> Self {
        Self {
            values: Values::new(),
            row: PhantomData,
        }
    }

    #[doc(hidden)]
    pub fn __with(self, column: &'static str, value: Expr) -> Self {
        Self {
            values: self.values.set(column, value),
            row: PhantomData,
        }
    }

    /// Set `column` to `value`, for a [`Fill`](super::Fill) struct's field.
    #[doc(hidden)]
    pub fn __set<T>(&mut self, column: Column<J, T>, value: impl IntoJoinValue<T>) {
        let values = std::mem::replace(&mut self.values, Values::new());
        self.values = values.set(column.name(), value.__value());
    }

    /// Set `column` to the value of a present [`Sometimes`] field, and leave it alone when the
    /// request left the field out.
    #[doc(hidden)]
    pub fn __sometimes<T, V: IntoJoinValue<T>>(&mut self, column: Column<J, T>, value: Sometimes<V>) {
        if let Sometimes::Present(value) = value {
            self.__set(column, value);
        }
    }

    pub(super) fn into_values(self) -> Values {
        self.values
    }
}

impl<J> Clone for JoinValues<J> {
    fn clone(&self) -> Self {
        Self {
            values: self.values.clone(),
            row: PhantomData,
        }
    }
}

impl<J> fmt::Debug for JoinValues<J> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_tuple("JoinValues").field(&self.values).finish()
    }
}

/// Build the [`JoinValues`] of a join row from `column: value` pairs, for the writes of a
/// `#[belongs_to_many]` relation with that join row: `attach`, `sync`, `toggle`,
/// `update_join_row`, and a factory's `has`. The compiler checks each column's name and the type
/// of its value, and a relation takes only the values of its own join row. As in a struct
/// literal, a variable named after its column may stand alone, as `level` does here:
///
/// ```no_run
/// # use laravel::model::{BelongsToMany, join_row, model};
/// # use laravel::time::Timestamp;
/// # #[join_row(table = "role_user")] pub struct Membership { pub level: String, pub expires_at: Option<Timestamp> }
/// # #[model] pub struct User { pub id: i64, #[belongs_to_many] pub roles: BelongsToMany<Role, Membership> }
/// # #[model] pub struct Role { pub id: i64 }
/// # async fn example(user: User, role: Role, level: String) -> laravel::Result<()> {
/// use laravel::model::joined;
///
/// user.roles().attach((&role, joined!(Membership { level, expires_at: laravel::now() }))).await?;
/// user.roles().update_join_row(&role, joined!(Membership { expires_at: None })).await?;
/// # Ok(()) }
/// ```
///
/// `..input` at the end fills the columns from a [`Fill`](super::Fill) struct for the join row, such
/// as one that `#[laravel::form(fills = Membership)]` declares. A [`Sometimes`] field fills its
/// column only when the request sent it, and the columns before `..input` replace its values. To
/// build values in steps, `Membership::values()` returns a builder with a setter per column and a
/// `fill`, and the writes take it as they take `joined!`:
///
/// ```no_run
/// # use laravel::model::{BelongsToMany, join_row, model};
/// # use laravel::time::Timestamp;
/// # use laravel::validation::Sometimes;
/// # #[join_row(table = "role_user")] pub struct Membership { pub level: String, pub expires_at: Option<Timestamp> }
/// # #[model] pub struct User { pub id: i64, #[belongs_to_many] pub roles: BelongsToMany<Role, Membership> }
/// # #[model] pub struct Role { pub id: i64 }
/// # async fn example(user: User, role: Role) -> laravel::Result<()> {
/// use laravel::model::joined;
///
/// #[laravel::form(fills = Membership)]
/// #[validate(anyone)]
/// pub struct EditMembership {
///     pub level: Sometimes<String>,
///     pub expires_at: Sometimes<Option<Timestamp>>,
/// }
///
/// # let input = EditMembership { level: Sometimes::Missing, expires_at: Sometimes::Present(None) };
/// user.roles().update_join_row(&role, joined!(Membership { ..&input })).await?;
/// user.roles().update_join_row(&role, Membership::values().fill(input).level("owner")).await?;
/// # Ok(()) }
/// ```
///
/// A column the join row doesn't have fails to compile:
///
/// ```compile_fail
/// # use laravel::model::{join_row, joined};
/// # use laravel::time::Timestamp;
/// # #[join_row(table = "role_user")] pub struct Membership { pub expires_at: Option<Timestamp> }
/// let values = joined!(Membership { expires_on: None });
/// ```
///
/// So does a value of another type:
///
/// ```compile_fail
/// # use laravel::model::{join_row, joined};
/// # use laravel::time::Timestamp;
/// # #[join_row(table = "role_user")] pub struct Membership { pub expires_at: Option<Timestamp> }
/// let values = joined!(Membership { expires_at: "tomorrow" });
/// ```
///
/// A relation with a join row doesn't take untyped values:
///
/// ```compile_fail
/// # use laravel::model::{BelongsToMany, join_row, model};
/// # use laravel::time::Timestamp;
/// # #[join_row(table = "role_user")] pub struct Membership { pub level: String }
/// # #[model] pub struct User { pub id: i64, #[belongs_to_many] pub roles: BelongsToMany<Role, Membership> }
/// # #[model] pub struct Role { pub id: i64 }
/// # async fn example(user: User, role: Role) -> laravel::Result<()> {
/// user.roles().attach((&role, laravel::db::values! { level: "member" })).await?;
/// # Ok(()) }
/// ```
///
/// A relation without a join row doesn't take a join row's values:
///
/// ```compile_fail
/// # use laravel::model::{BelongsToMany, join_row, joined, model};
/// # #[join_row(table = "role_user")] pub struct Membership { pub level: String }
/// # #[model] pub struct Post { pub id: i64, #[belongs_to_many] pub tags: BelongsToMany<Tag> }
/// # #[model] pub struct Tag { pub id: i64 }
/// # async fn example(post: Post, tag: Tag) -> laravel::Result<()> {
/// post.tags().update_join_row(&tag, joined!(Membership { level: "member" })).await?;
/// # Ok(()) }
/// ```
///
/// Nor the values of another join row:
///
/// ```compile_fail
/// # use laravel::model::{BelongsToMany, join_row, joined, model};
/// # #[join_row(table = "role_user")] pub struct Membership { pub level: String }
/// # #[join_row(table = "post_tag")] pub struct PostTag { pub pinned: bool }
/// # #[model] pub struct User { pub id: i64, #[belongs_to_many] pub roles: BelongsToMany<Role, Membership> }
/// # #[model] pub struct Role { pub id: i64 }
/// # async fn example(user: User, role: Role) -> laravel::Result<()> {
/// user.roles().attach((&role, joined!(PostTag { pinned: true }))).await?;
/// # Ok(()) }
/// ```
#[macro_export]
#[doc(hidden)]
macro_rules! __model_joined {
    (@value $column:ident : $value:expr) => {
        $value
    };
    (@value $column:ident) => {
        $column
    };
    ($row:path { $($column:ident $(: $value:expr)?),* $(,)? }) => {
        $crate::model::JoinValues::<$row>::from(
            <$row>::values() $(.$column($crate::__model_joined!(@value $column $(: $value)?)))*
        )
    };
    ($row:path { $($column:ident $(: $value:expr)?,)* ..$input:expr }) => {
        $crate::model::JoinValues::<$row>::from(
            <$row>::values().fill($input) $(.$column($crate::__model_joined!(@value $column $(: $value)?)))*
        )
    };
}

/// A value for a join row's column of type `T`, which [`joined!`](crate::model::joined) takes: a
/// `T`, a reference to one, `&str` for `String`, `ZonedDateTime` for `Timestamp`, and for an `Option`
/// column, any of these or `None`.
#[diagnostic::on_unimplemented(
    message = "a `{Self}` can't fill a `{T}` column",
    label = "expected a value of the column's type",
    note = "a column takes its own type or a reference to it, `&str` for `String`, or `ZonedDateTime` for `Timestamp`; an `Option` column also takes these"
)]
pub trait IntoJoinValue<T> {
    #[doc(hidden)]
    fn __value(self) -> Expr;
}

impl<T: IntoExpr> IntoJoinValue<T> for T {
    fn __value(self) -> Expr {
        self.into_expr()
    }
}

impl<T: IntoExpr + Clone> IntoJoinValue<T> for &T {
    fn __value(self) -> Expr {
        self.clone().into_expr()
    }
}

impl<T: IntoExpr> IntoJoinValue<Option<T>> for T {
    fn __value(self) -> Expr {
        self.into_expr()
    }
}

impl<T: IntoExpr + Clone> IntoJoinValue<Option<T>> for &T {
    fn __value(self) -> Expr {
        self.clone().into_expr()
    }
}

impl IntoJoinValue<String> for &str {
    fn __value(self) -> Expr {
        self.into_expr()
    }
}

impl IntoJoinValue<Option<String>> for &str {
    fn __value(self) -> Expr {
        self.into_expr()
    }
}

impl IntoJoinValue<Timestamp> for ZonedDateTime {
    fn __value(self) -> Expr {
        self.timestamp().into_expr()
    }
}

impl IntoJoinValue<Timestamp> for &ZonedDateTime {
    fn __value(self) -> Expr {
        self.timestamp().into_expr()
    }
}

impl IntoJoinValue<Option<Timestamp>> for ZonedDateTime {
    fn __value(self) -> Expr {
        self.timestamp().into_expr()
    }
}

impl IntoJoinValue<Option<Timestamp>> for &ZonedDateTime {
    fn __value(self) -> Expr {
        self.timestamp().into_expr()
    }
}

/// One parent's related models with their join rows, which
/// [`ManyToMany::joined`](super::ManyToMany::joined) returns.
///
/// ```no_run
/// # use laravel::model::{BelongsToMany, join_row, model};
/// # use laravel::time::Timestamp;
/// # #[join_row(table = "role_user")] pub struct Membership { pub expires_at: Option<Timestamp>, pub created_at: Timestamp }
/// # #[model] pub struct User { pub id: i64, #[belongs_to_many] pub roles: BelongsToMany<Role, Membership> }
/// # #[model] pub struct Role { pub id: i64, pub name: String }
/// # async fn example(user: User) -> laravel::Result<()> {
/// let roles = user
///     .roles()
///     .joined()
///     .query(|roles| roles.filter(!Membership::expires_at.is_null()).order_by(Membership::created_at.desc()))
///     .paginate(15)
///     .await?;
/// # Ok(()) }
/// ```
#[must_use = "a query does nothing until it runs"]
pub struct JoinedQuery<N: Model, J> {
    query: Builder<N>,
    join: PhantomData<fn() -> J>,
}

impl<N: Model, J> Clone for JoinedQuery<N, J> {
    fn clone(&self) -> Self {
        Self {
            query: self.query.clone(),
            join: PhantomData,
        }
    }
}

impl<N: Model, J> fmt::Debug for JoinedQuery<N, J> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_tuple("JoinedQuery").field(&self.query).finish()
    }
}

impl<N: Model, J: JoinRow> JoinedQuery<N, J> {
    pub(super) const fn new(query: Builder<N>) -> Self {
        Self {
            query,
            join: PhantomData,
        }
    }

    /// Add clauses to the query of the related models, such as filters, an ordering, a limit, and
    /// relations to load into them.
    pub fn query(mut self, clauses: impl FnOnce(Builder<N>) -> Builder<N>) -> Self {
        self.query = clauses(self.query);
        self
    }

    /// Run the query and return every related model with its join row.
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn get(&self) -> impl Future<Output = Result<Vec<Joined<N, J>>>> + Send + use<N, J> {
        let location = self.query.call_site();
        let loaders = self.query.eager.clone();
        let rows = self.rows().get::<Decoded<N, J>>();
        async move { loaded(loaders, rows.await?, location).await }
    }

    /// The first related model with its join row, or `None`.
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn first(&self) -> impl Future<Output = Result<Option<Joined<N, J>>>> + Send + use<N, J> {
        let location = self.query.call_site();
        let loaders = self.query.eager.clone();
        let row = self.rows().first::<Decoded<N, J>>();
        async move {
            let rows = row.await?.into_iter().collect();
            Ok(loaded(loaders, rows, location).await?.pop())
        }
    }

    /// The first related model with its join row.
    ///
    /// # Errors
    /// Fails with [`ModelNotFound`], a 404, when the parent is linked to no model the query
    /// matches. Also fails when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn first_or_fail(&self) -> impl Future<Output = Result<Joined<N, J>>> + Send + use<N, J> {
        let location = self.query.call_site();
        let first = self.first();
        async move {
            first
                .await?
                .ok_or_else(|| crate::Error::from(ModelNotFound::first::<N>()).at(location))
        }
    }

    /// The related model whose key is `key`, with its join row, or `None` when the parent isn't
    /// linked to it.
    ///
    /// ```no_run
    /// # use laravel::model::{BelongsToMany, join_row, model};
    /// # use laravel::time::Timestamp;
    /// # #[join_row(table = "role_user")] pub struct Membership { pub expires_at: Option<Timestamp> }
    /// # #[model] pub struct User { pub id: i64, #[belongs_to_many] pub roles: BelongsToMany<Role, Membership> }
    /// # #[model] pub struct Role { pub id: i64 }
    /// # async fn example(user: User, role: Role) -> laravel::Result<()> {
    /// let expires_at = user.roles().joined().find(role.id).await?.and_then(|role| role.join.expires_at);
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn find<K: Borrow<N::Key> + IntoExpr>(
        &self,
        key: K,
    ) -> impl Future<Output = Result<Option<Joined<N, J>>>> + Send + use<N, J, K> {
        Self::new(self.query.clone().filter(key_is::<N>(key))).first()
    }

    /// The related model whose key is `key`, with its join row.
    ///
    /// # Errors
    /// Fails with [`ModelNotFound`], a 404, when the parent isn't linked to the model. Also fails
    /// when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn find_or_fail<K: Borrow<N::Key> + IntoExpr>(
        &self,
        key: K,
    ) -> impl Future<Output = Result<Joined<N, J>>> + Send + use<N, J, K> {
        let location = Location::caller();
        let missing = ModelNotFound::new::<N>(key.borrow());
        let found = self.find(key);
        async move { found.await?.ok_or_else(|| crate::Error::from(missing).at(location)) }
    }

    /// Count the related models, then fetch the requested page of `per_page` of them with their
    /// join rows, as [`Builder::paginate`] does.
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn paginate(&self, per_page: u64) -> Paginate<Paginator<Joined<N, J>>> {
        let query = self.query.clone().called_at(self.query.call_site());
        crate::pagination::paginate(query, per_page, |page| Box::pin(Self::new(page).get()))
    }

    /// Fetch the requested page of `per_page` related models with their join rows, without
    /// counting them, as [`Builder::simple_paginate`] does.
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn simple_paginate(&self, per_page: u64) -> Paginate<SimplePaginator<Joined<N, J>>> {
        let query = self.query.clone().called_at(self.query.call_site());
        crate::pagination::simple_paginate(query, per_page, |page| Box::pin(Self::new(page).get()))
    }

    /// Stream the related models with their join rows from one query, without loading them all.
    ///
    /// # Errors
    /// Fails when the query loads relations, as [`Builder::cursor`] does.
    #[track_caller]
    pub fn cursor(&self) -> BoxStream<'static, Result<Joined<N, J>>> {
        if !self.query.eager.is_empty() {
            let message =
                "`cursor` reads one row at a time, so it can't load relations; use `get` or `paginate` instead";
            let error = crate::error::fail(message).at(Location::caller());
            return Box::pin(futures_util::stream::once(async { Err(error) }));
        }
        Box::pin(
            self.rows()
                .cursor::<Decoded<N, J>>()
                .map_ok(|Decoded(model, join)| Joined { model, join }),
        )
    }

    /// The query of the related rows with the join row's columns.
    fn rows(&self) -> Builder {
        let mut rows = self.query.model_rows();
        <J as JoinItem<N>>::__select(&mut rows.select.columns);
        rows
    }
}

/// A related model and its join row, as one row holds them.
struct Decoded<N, J>(N, J);

impl<N: Model, J: JoinRow> FromRow for Decoded<N, J> {
    fn from_row(row: &AnyRow) -> Result<Self> {
        Ok(Self(N::from_row(row)?, J::__from_row(row)?))
    }

    fn __read_from(&mut self, connection: &Arc<str>) {
        self.0.__read_from(connection);
    }
}

/// `rows` as joined models, with the relations of `loaders` loaded into the models.
async fn loaded<N: Model, J>(
    loaders: Vec<Arc<dyn Loader<N>>>,
    rows: Vec<Decoded<N, J>>,
    location: &'static Location<'static>,
) -> Result<Vec<Joined<N, J>>> {
    let (mut models, joins): (Vec<N>, Vec<J>) = rows.into_iter().map(|Decoded(model, join)| (model, join)).unzip();
    load_all(&loaders, &mut models, location).await?;
    Ok(models
        .into_iter()
        .zip(joins)
        .map(|(model, join)| Joined { model, join })
        .collect())
}
