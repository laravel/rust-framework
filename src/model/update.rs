//! Updating models: the builders that `#[model]` wraps, for one model and for the rows a query
//! matches, and the write of a model's changed columns.

use std::any::Any;
use std::ops::{Add, Sub};
use std::panic::Location;

use super::lifecycle::{Change, Changes, ColumnValues, Updated, fire};
use super::loaded::Slot;
use super::morph::{IntoMorph, MorphField, MorphSlot};
use super::query::{key_is, query_of};
use super::write::{Assignments, FillValue, Pending, key_of};
use super::{Column, ColumnsOf, Fill, ForeignKey, Model, Timestamp};
use crate::Result;
use crate::db::{Builder, Condition, Expr, IntoExpr, Value, Values, col};
use futures_util::future::BoxFuture;

/// What the setters of `#[model]`'s update builders write into: an update of one model, or a mass
/// update of the rows a query matches.
#[doc(hidden)]
pub trait Updates<M: Model>: Sized {
    #[must_use]
    fn __set<C: ColumnsOf<M>, V: FillValue<C::Value>>(self, column: C, value: V) -> Self;

    #[must_use]
    fn __increment<T>(self, column: Column<M, T>, amount: T) -> Self
    where
        T: Add<Output = T> + IntoExpr + Clone + Send + Sync + 'static;

    #[must_use]
    fn __decrement<T>(self, column: Column<M, T>, amount: T) -> Self
    where
        T: Sub<Output = T> + IntoExpr + Clone + Send + Sync + 'static;
}

/// The changes to make to a model, and how to write them. `#[model]` wraps it in the model's
/// update builder, such as `PostUpdate`, which adds a setter per column.
#[doc(hidden)]
#[must_use = "an update does nothing until it's awaited"]
pub struct UpdateBuilder<'a, M: Model> {
    model: &'a mut M,
    values: Assignments<M>,
    /// The columns to add to or subtract from in the database, after the values are set.
    arithmetic: Vec<(&'static str, ApplyArithmetic)>,
    /// The `#[belongs_to]` relations to hold the models that the update refers to.
    parents: Vec<SetParent<M>>,
    quietly: bool,
    location: &'static Location<'static>,
}

/// Apply an addition or a subtraction to the field of the model, which is the update's, and to
/// the column's expression so far.
type ApplyArithmetic = Box<dyn FnOnce(&mut (dyn Any + Send), Expr) -> Arithmetic + Send>;

type SetParent<M> = Box<dyn FnOnce(&mut M) -> Result<()> + Send>;

/// A column that an update adds to or subtracts from in the database, with the value it gave the
/// model's field.
pub(super) struct Arithmetic {
    column: &'static str,
    expr: Expr,
    value: Value<'static>,
}

impl<'a, M: Model> UpdateBuilder<'a, M> {
    #[track_caller]
    pub fn new(model: &'a mut M) -> Self {
        Self::at(model, Assignments::default(), Location::caller())
    }

    pub(super) fn at(model: &'a mut M, values: Assignments<M>, location: &'static Location<'static>) -> Self {
        Self {
            model,
            values,
            arithmetic: Vec::new(),
            parents: Vec::new(),
            quietly: false,
            location,
        }
    }

    /// Set `column` to `value`: one column, or each column of a
    /// [`db::Embed`](crate::db::Embed) field.
    pub fn set<C: ColumnsOf<M>, V: FillValue<C::Value>>(mut self, column: C, value: V) -> Self {
        self.values.__set(column, value);
        self
    }

    /// Set the values of `input`. Pass `&input` to keep `input`, which clones the filled fields.
    pub fn fill(mut self, input: impl Fill<M>) -> Self {
        input.__fill(&mut self.values);
        self
    }

    /// Set `foreign`, the column of a `#[belongs_to]` relation, to the key of `parent`, and put
    /// `parent` into the relation's `field`.
    pub fn belongs_to<N, K, F, S>(
        mut self,
        foreign: Column<M, F>,
        owner: Column<N, K>,
        parent: &N,
        field: fn(&mut M) -> &mut S,
        relation: &'static str,
    ) -> Self
    where
        N: Model,
        K: Clone + Send + Sync + 'static,
        F: ForeignKey<K> + IntoExpr + Clone + Send + Sync + 'static,
        S: Slot<N, Join = ()>,
    {
        let loaded = parent.clone();
        self.parents
            .push(Box::new(move |model| field(model).fill(vec![(loaded, ())], relation)));
        self.set(foreign, F::__from_key(owner.get(parent).clone()))
    }

    /// Set the type and key columns of the `#[morph_to]` relation `K` to `value`'s, and put
    /// `value` into the relation's field.
    pub fn morph_to<K: MorphField<Parent = M>>(mut self, value: impl IntoMorph<K::Enum>) -> Self {
        let value = value.__morph();
        let (morph, key) = super::morph::columns::<K>(&value);
        self.parents.push(Box::new(move |model| {
            MorphSlot::fill(K::field(model), Some(value), K::NAME)
        }));
        self.set(K::TYPE, morph).set(K::ID, key)
    }

    /// Add `amount` to `column`, as `column = column + amount` in the database, and to the model.
    pub fn increment<T>(self, column: Column<M, T>, amount: T) -> Self
    where
        T: Add<Output = T> + IntoExpr + Clone + Send + Sync + 'static,
    {
        self.arithmetic(
            column,
            |value, amount| value + amount,
            |expr, amount| expr + amount,
            amount,
        )
    }

    /// Subtract `amount` from `column`, as `column = column - amount` in the database, and from
    /// the model.
    pub fn decrement<T>(self, column: Column<M, T>, amount: T) -> Self
    where
        T: Sub<Output = T> + IntoExpr + Clone + Send + Sync + 'static,
    {
        self.arithmetic(
            column,
            |value, amount| value - amount,
            |expr, amount| expr - amount,
            amount,
        )
    }

    fn arithmetic<T>(
        mut self,
        column: Column<M, T>,
        apply: fn(T, T) -> T,
        write: fn(Expr, T) -> Expr,
        amount: T,
    ) -> Self
    where
        T: IntoExpr + Clone + Send + Sync + 'static,
    {
        let step = Box::new(move |model: &mut (dyn Any + Send), current: Expr| {
            let model: &mut M = model.downcast_mut().expect("an update changes its own model");
            let field = column.__get_mut(model);
            *field = apply(field.clone(), amount.clone());
            let value = M::META
                .columns
                .iter()
                .find(|field| field.name == column.name())
                .map(|field| (field.value)(model).into_owned())
                .expect("a model's column is in its `META`");
            Arithmetic {
                column: column.name(),
                expr: write(current, amount),
                value,
            }
        });
        self.arithmetic.push((column.name(), step));
        self
    }

    /// Update without dispatching `Updated`, as [`without_events`](super::without_events) does.
    /// The `updating` hook still runs.
    pub fn quietly(mut self) -> Self {
        self.quietly = true;
        self
    }
}

impl<M: Model> Updates<M> for UpdateBuilder<'_, M> {
    fn __set<C: ColumnsOf<M>, V: FillValue<C::Value>>(self, column: C, value: V) -> Self {
        self.set(column, value)
    }

    fn __increment<T>(self, column: Column<M, T>, amount: T) -> Self
    where
        T: Add<Output = T> + IntoExpr + Clone + Send + Sync + 'static,
    {
        self.increment(column, amount)
    }

    fn __decrement<T>(self, column: Column<M, T>, amount: T) -> Self
    where
        T: Sub<Output = T> + IntoExpr + Clone + Send + Sync + 'static,
    {
        self.decrement(column, amount)
    }
}

impl<'a, M: Model> IntoFuture for UpdateBuilder<'a, M> {
    type Output = Result<()>;
    type IntoFuture = BoxFuture<'a, Result<()>>;

    fn into_future(self) -> Self::IntoFuture {
        let Self {
            model,
            values,
            arithmetic,
            parents,
            quietly,
            location,
        } = self;
        let updated = async move {
            let key = key_of(model);
            let before = model.clone();
            let set = set_values(model, values.pending).await?;
            for parent in parents {
                parent(model)?;
            }
            let applied = apply_arithmetic(model, arithmetic, &set);

            save(model, key, before, applied, location).await
        };
        if quietly {
            Box::pin(super::without_events(updated))
        } else {
            Box::pin(updated)
        }
    }
}

/// Resolve `values` and set them on `model`, which is their model, and return the columns they
/// set. It names no model, so it compiles once for every model.
async fn set_values(model: &mut (dyn Any + Send), values: Pending) -> Result<Vec<&'static str>> {
    let mut set = Vec::new();
    for value in values.resolve().await? {
        set.push(value.column());
        value.apply(model);
    }

    Ok(set)
}

/// Apply each addition and subtraction to `model`, and return one per column that `set` doesn't
/// name, with the column's whole expression.
fn apply_arithmetic(
    model: &mut (dyn Any + Send),
    arithmetic: Vec<(&'static str, ApplyArithmetic)>,
    set: &[&'static str],
) -> Vec<Arithmetic> {
    let mut applied: Vec<Arithmetic> = Vec::new();
    for (column, apply) in arithmetic {
        let current = match applied.iter().position(|earlier| earlier.column == column) {
            Some(earlier) => applied.remove(earlier).expr,
            None => col(column),
        };
        applied.push(apply(model, current));
    }
    applied.retain(|arithmetic| !set.contains(&arithmetic.column));

    applied
}

impl<M: Model> std::fmt::Debug for UpdateBuilder<'_, M> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("UpdateBuilder")
            .field("model", &M::META.name)
            .field("values", &self.values)
            .field("arithmetic", &self.arithmetic.len())
            .field("parents", &self.parents.len())
            .field("quietly", &self.quietly)
            .finish()
    }
}

/// The columns to set on every row that a model query matches, without loading the rows.
/// `#[model]` wraps it in the model's mass update builder, such as `PostMassUpdate`, which adds a
/// setter per column.
#[doc(hidden)]
#[must_use = "an update does nothing until it's awaited"]
pub struct MassUpdateBuilder<M: Model> {
    query: Builder<M>,
    values: Assignments<M>,
    /// The columns to add to or subtract from in the database after the values are set, as a
    /// model's update does, with how and by how much.
    arithmetic: Vec<(&'static str, Operator, Expr)>,
}

/// Adds or subtracts an amount from a column's expression.
type Operator = fn(Expr, Expr) -> Expr;

impl<M: Model> MassUpdateBuilder<M> {
    pub(super) fn new(query: Builder<M>) -> Self {
        Self {
            query,
            values: Assignments::default(),
            arithmetic: Vec::new(),
        }
    }

    /// Set `column` to `value`: one column, or each column of a
    /// [`db::Embed`](crate::db::Embed) field.
    pub fn set<C: ColumnsOf<M>, V: FillValue<C::Value>>(mut self, column: C, value: V) -> Self {
        self.values.__set(column, value);
        self
    }

    /// Set the values of `input`. Pass `&input` to keep `input`, which clones the filled fields.
    pub fn fill(mut self, input: impl Fill<M>) -> Self {
        input.__fill(&mut self.values);
        self
    }

    /// Set `foreign`, the column of a `#[belongs_to]` relation, to the key of `parent`.
    pub fn belongs_to<N, K, F, S>(
        self,
        foreign: Column<M, F>,
        owner: Column<N, K>,
        parent: &N,
        _field: fn(&mut M) -> &mut S,
        _relation: &'static str,
    ) -> Self
    where
        N: Model,
        K: Clone + Send + Sync + 'static,
        F: ForeignKey<K> + IntoExpr + Clone + Send + Sync + 'static,
        S: Slot<N, Join = ()>,
    {
        self.set(foreign, F::__from_key(owner.get(parent).clone()))
    }

    /// Set the type and key columns of the `#[morph_to]` relation `K` to `value`'s.
    pub fn morph_to<K: MorphField<Parent = M>>(self, value: impl IntoMorph<K::Enum>) -> Self {
        let (morph, key) = super::morph::columns::<K>(&value.__morph());
        self.set(K::TYPE, morph).set(K::ID, key)
    }

    /// Add `amount` to `column`, as `column = column + amount` in the database, or to the value
    /// that a setter sets.
    pub fn increment<T: Add<Output = T> + IntoExpr>(mut self, column: Column<M, T>, amount: T) -> Self {
        self.arithmetic
            .push((column.name(), |value, amount| value + amount, amount.into_expr()));
        self
    }

    /// Subtract `amount` from `column`, as `column = column - amount` in the database, or from
    /// the value that a setter sets.
    pub fn decrement<T: Sub<Output = T> + IntoExpr>(mut self, column: Column<M, T>, amount: T) -> Self {
        self.arithmetic
            .push((column.name(), |value, amount| value - amount, amount.into_expr()));
        self
    }
}

impl<M: Model> Updates<M> for MassUpdateBuilder<M> {
    fn __set<C: ColumnsOf<M>, V: FillValue<C::Value>>(self, column: C, value: V) -> Self {
        self.set(column, value)
    }

    fn __increment<T>(self, column: Column<M, T>, amount: T) -> Self
    where
        T: Add<Output = T> + IntoExpr + Clone + Send + Sync + 'static,
    {
        self.increment(column, amount)
    }

    fn __decrement<T>(self, column: Column<M, T>, amount: T) -> Self
    where
        T: Sub<Output = T> + IntoExpr + Clone + Send + Sync + 'static,
    {
        self.decrement(column, amount)
    }
}

impl<M: Model> IntoFuture for MassUpdateBuilder<M> {
    type Output = Result<u64>;
    type IntoFuture = BoxFuture<'static, Result<u64>>;

    fn into_future(self) -> Self::IntoFuture {
        let Self {
            query,
            values,
            arithmetic,
        } = self;
        let query = single_table(query.untyped(), M::META.table, M::META.key.name());

        Box::pin(update_matching(query, values.pending, arithmetic))
    }
}

/// Update the rows that `query` matches with `values`, then `arithmetic`. It names no model, so
/// it compiles once for every model.
async fn update_matching(
    query: Builder,
    values: Pending,
    arithmetic: Vec<(&'static str, Operator, Expr)>,
) -> Result<u64> {
    let mut draft = ColumnValues::default();
    for value in values.resolve().await? {
        value.put(&mut draft);
    }
    let mut values = draft.values();
    for (column, apply, amount) in arithmetic {
        let current = values.get(column).cloned().unwrap_or_else(|| col(column));
        values = values.set(column, apply(current, amount));
    }
    if values.0.is_empty() {
        return Ok(0);
    }

    query.update_rows(values).await
}

impl<M: Model> std::fmt::Debug for MassUpdateBuilder<M> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MassUpdateBuilder")
            .field("query", &self.query)
            .field("values", &self.values)
            .field("arithmetic", &self.arithmetic.len())
            .finish()
    }
}

/// `query`, or, when it joins other tables, filters with a subquery, orders, or limits, the query
/// of the rows whose keys it selects. An update changes one table's filtered rows, so a join, such
/// as to the join table of a `#[belongs_to_many]` relation's query, an ordering, a limit, and an
/// offset move into the subquery. The subquery reads the keys through a derived table, since MySQL
/// can't update a table that a subquery reads directly, as a self-relation's `has` does, and
/// rejects a `LIMIT` directly inside `IN`. `table` is the model's table and `key` its key column.
fn single_table(query: Builder, table: &'static str, key: &str) -> Builder {
    let select = &query.select;
    let filters_its_table = select.joins.is_empty()
        && !select.filter.iter().any(Condition::has_subquery)
        && select.order_by.is_empty()
        && select.limit.is_none()
        && select.offset.is_none();
    if filters_its_table {
        return query;
    }
    let key = format!("{table}.{key}");
    let mut keys = query.clone();
    keys.select.columns = vec![col(key.as_str()).alias("laravel_key")];
    let keys = keys.wrapped("laravel_keys").select(["laravel_key"]);
    query.reading(table).filter(col(key).is_in(keys))
}

/// Write the columns whose values differ from `before`, after the `updating` hook, with
/// `updated_at` unless the update or the hook set it, and dispatch `Updated`. A column of
/// `arithmetic` is written as its expression instead, unless the hook changed the column's value.
pub(super) async fn save<M: Model>(
    model: &mut M,
    key: M::Key,
    before: M,
    arithmetic: Vec<Arithmetic>,
    location: &'static Location<'static>,
) -> Result<()> {
    (M::META.keep_ciphertexts)(model, &before);
    let changes = Changes::between(before, model.clone());
    if changes.is_empty() {
        return Ok(());
    }
    model.updating(&changes).await?;
    if changes.undone_by(model) {
        return Ok(());
    }

    let stamp = M::META
        .updated_at
        .filter(|stamp| !changes.changed_by(model, stamp.name))
        .map(|stamp| {
            let now = super::now();
            (stamp.set)(model, now);
            (stamp.name, now)
        });
    let changes = changes.to(model.clone());
    let values = written(changes.iter().as_slice(), stamp, arithmetic);
    query_of(model)
        .called_at(location)
        .untyped()
        .filter(key_is::<M>(key))
        .update_rows(values)
        .await?;

    fire(Updated {
        model: model.clone(),
        changes,
    })
    .await
}

/// The values that write `changes`, with `stamp`, the `updated_at` column and its time. A column
/// of `arithmetic` is written as its expression, unless a hook changed the column's value.
fn written(changes: &[Change], stamp: Option<(&'static str, Timestamp)>, arithmetic: Vec<Arithmetic>) -> Values {
    let mut values = changes.iter().fold(Values::new(), |values, change| {
        values.set(change.column, change.new.clone())
    });
    if let Some((column, now)) = stamp {
        values = values.set(column, now);
    }
    for arithmetic in arithmetic {
        let unchanged_by_hook = changes
            .iter()
            .any(|change| change.column == arithmetic.column && change.new == arithmetic.value);
        if unchanged_by_hook {
            values = values.set(arithmetic.column, arithmetic.expr);
        }
    }

    values
}

/// Update `model`'s row with `values`, as a query's `update_values` does.
#[doc(hidden)]
#[track_caller]
pub fn __update_values<M: Model>(model: &M, values: Values) -> impl Future<Output = Result<u64>> + use<M> {
    query_of(model)
        .called_at(Location::caller())
        .filter(key_is::<M>(key_of(model)))
        .update_values(values)
}

/// Methods that update every row a model query matches.
impl<M: Model> Builder<M> {
    /// Start an update of every row that the query matches, without loading the rows. Set the
    /// columns with the model's setters, then await it for the number of rows it changed. It also
    /// sets `updated_at`, unless a setter does, and it runs no hooks and dispatches no events.
    /// [`update!`](super::update) builds one from a struct literal.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] pub struct Post { pub id: i64, pub featured: bool, pub votes: i64 }
    /// # async fn example() -> laravel::Result<()> {
    /// let featured: u64 = Post::query().filter(Post::votes.gt(100)).update().featured(true).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// A query that joins other tables, such as a `#[belongs_to_many]` relation's query, or that
    /// orders, limits, or offsets, updates the rows whose keys it selects.
    ///
    /// # Errors
    /// Fails when the query has a `having` or a union, or on query errors. A setter's value fails as it does in a model's update, such as a password that
    /// can't be hashed.
    #[track_caller]
    pub fn update(&self) -> M::MassUpdate {
        MassUpdateBuilder::new(self.clone().called_at(self.call_site())).into()
    }

    /// Update every row that the query matches with `values`, whose columns and values aren't
    /// checked at compile time, and return how many rows changed. It's for writes that the model's
    /// setters can't express, such as one key of a JSON column or a value that SQL computes. It
    /// sets `updated_at` unless `values` does, runs no hooks, dispatches no events, and treats
    /// joins and subqueries as [`update`](Self::update) does. Empty `values` run no query.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # use laravel::db::Json;
    /// # #[model] pub struct Post { pub id: i64, pub votes: i64, pub score: i64, pub options: Json<serde_json::Value> }
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{col, values};
    ///
    /// Post::query()
    ///     .filter(Post::votes.gt(100))
    ///     .update_values(values! { "options->theme": "dark", score: col("votes") * 2 })
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails like [`update`](Self::update), and when the database rejects a column or a value.
    #[track_caller]
    pub fn update_values(&self, values: Values) -> impl Future<Output = Result<u64>> + use<M> {
        let query = single_table(
            self.untyped().called_at(self.call_site()),
            M::META.table,
            M::META.key.name(),
        );
        async move {
            if values.0.is_empty() {
                return Ok(0);
            }
            query.update_rows(values).await
        }
    }

    /// Delete every row that the query matches, without loading the rows, and return how many were
    /// deleted. It runs no hooks and dispatches no events. A query that joins other tables, filters
    /// with a subquery, orders, limits, or offsets, such as a `#[belongs_to_many]` relation's query
    /// or `Post::query().oldest(Post::created_at).limit(1000)`, deletes the rows whose keys it
    /// selects, as [`update`](Self::update) does.
    ///
    /// ```no_run
    /// # use laravel::model::{HasMany, model};
    /// # #[model] pub struct User { pub id: i64, #[has_many] pub posts: HasMany<Post> }
    /// # #[model] pub struct Post { pub id: i64, pub user_id: i64, pub votes: i64 }
    /// # async fn example(user: User) -> laravel::Result<()> {
    /// let deleted: u64 = user.posts().filter(Post::votes.lt(-10)).delete().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the query has a `having` or a union, or on query errors.
    #[track_caller]
    pub fn delete(&self) -> impl Future<Output = Result<u64>> + use<M> {
        single_table(
            self.untyped().called_at(self.call_site()),
            M::META.table,
            M::META.key.name(),
        )
        .delete_rows()
    }

    /// Start an update that adds `amount` to `column` of every row the query matches, as
    /// `column = column + amount`.
    ///
    /// # Errors
    /// Fails like [`update`](Self::update).
    #[track_caller]
    pub fn increment<T: Add<Output = T> + IntoExpr>(&self, column: Column<M, T>, amount: T) -> M::MassUpdate {
        MassUpdateBuilder::new(self.clone().called_at(self.call_site()))
            .increment(column, amount)
            .into()
    }

    /// Start an update that subtracts `amount` from `column` of every row the query matches, as
    /// `column = column - amount`.
    ///
    /// # Errors
    /// Fails like [`update`](Self::update).
    #[track_caller]
    pub fn decrement<T: Sub<Output = T> + IntoExpr>(&self, column: Column<M, T>, amount: T) -> M::MassUpdate {
        MassUpdateBuilder::new(self.clone().called_at(self.call_site()))
            .decrement(column, amount)
            .into()
    }
}
