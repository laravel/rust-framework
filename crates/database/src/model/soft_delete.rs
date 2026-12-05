//! Soft deletes, which mark a model's row as deleted by setting its `deleted_at` column instead of
//! removing the row.
//!
//! `#[model(soft_deletes)]` turns them on. Each query of the model then leaves out the rows whose
//! `deleted_at` is set, unless it calls [`with_trashed`](Builder::with_trashed) or
//! [`only_trashed`](Builder::only_trashed).

use std::panic::Location;
use std::sync::Arc;

use super::Model;
use super::lifecycle::{Deleted, Restored, fire};
use super::query::{key_is, query_of};
use super::write::key_of;
use crate::Result;
use crate::db::{Builder, Condition, ConditionKind, Values, col};
use crate::time::Timestamp;

/// The `deleted_at` column of a model declared with `#[model(soft_deletes)]`, with functions that
/// read and set the column's value on a model.
pub struct SoftDelete<M> {
    /// The column's name.
    pub name: &'static str,
    /// Sets the model's field to a time, or to `None`.
    pub set: fn(&mut M, Option<Timestamp>),
    /// Whether the model's field holds a time.
    pub trashed: fn(&M) -> bool,
}

impl<M> std::fmt::Debug for SoftDelete<M> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_tuple("SoftDelete").field(&self.name).finish()
    }
}

/// A model declared with `#[model(soft_deletes)]`, whose queries leave out soft-deleted rows.
///
/// `#[model(soft_deletes)]` implements this trait.
#[diagnostic::on_unimplemented(
    message = "`{Self}` doesn't soft delete",
    label = "expected a model declared with `#[model(soft_deletes)]`",
    note = "add `soft_deletes` to `#[model(..)]` and a `deleted_at: Option<Timestamp>` field"
)]
pub trait SoftDeletes: Model {}

/// Marks the condition that leaves soft-deleted rows out of a query, so that `with_trashed` can
/// remove it.
struct Scope;

/// Returns the condition on `M`'s `deleted_at` column, qualified by the model's table so that it
/// still names the model's column in a query that joins other tables.
fn deleted_at<M: Model>(soft: &SoftDelete<M>) -> crate::db::Expr {
    col(format!("{}.{}", M::META.table, soft.name))
}

/// Leaves out `M`'s soft-deleted rows from `query`, when `M` soft deletes.
pub(crate) fn scoped<M: Model>(query: Builder<M>) -> Builder<M> {
    match &M::META.deleted_at {
        Some(soft) => query.filter(deleted_at(soft).is_null().typed(Arc::new(Scope))),
        None => query,
    }
}

/// Removes the condition that [`scoped`] adds, so `query` also returns soft-deleted rows.
pub(crate) fn unscoped<M>(mut query: Builder<M>) -> Builder<M> {
    query.select.filter.retain(|condition| !is_scope(condition));
    query
}

fn is_scope(condition: &Condition) -> bool {
    matches!(&condition.0, ConditionKind::Typed(_, marker) if (**marker).is::<Scope>())
}

/// Query methods of a model declared with `#[model(soft_deletes)]`.
impl<M: SoftDeletes> Builder<M> {
    /// Includes soft-deleted rows in the query's results.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # use laravel::time::Timestamp;
    /// # #[model(soft_deletes)] pub struct Post { pub id: i64, pub deleted_at: Option<Timestamp> }
    /// # async fn example() -> laravel::Result<()> {
    /// let posts = Post::query().with_trashed().get().await?;
    /// # Ok(()) }
    /// ```
    pub fn with_trashed(self) -> Self {
        unscoped(self)
    }

    /// Returns only soft-deleted rows.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # use laravel::time::Timestamp;
    /// # #[model(soft_deletes)] pub struct Post { pub id: i64, pub deleted_at: Option<Timestamp> }
    /// # async fn example() -> laravel::Result<()> {
    /// let trashed = Post::query().only_trashed().get().await?;
    /// # Ok(()) }
    /// ```
    pub fn only_trashed(self) -> Self {
        let query = unscoped(self);
        match &M::META.deleted_at {
            Some(soft) => query.filter(deleted_at(soft).is_not_null()),
            None => query,
        }
    }

    /// Clears `deleted_at` on every row the query matches, including soft-deleted rows, and
    /// returns the number of rows it changed.
    ///
    /// Like [`update`](Self::update), the restore runs no hooks and dispatches no events.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # use laravel::time::Timestamp;
    /// # #[model(soft_deletes)] pub struct Post { pub id: i64, pub user_id: i64, pub deleted_at: Option<Timestamp> }
    /// # async fn example() -> laravel::Result<()> {
    /// let restored: u64 = Post::query().filter(Post::user_id.eq(1)).restore().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`update_values`](Self::update_values).
    #[track_caller]
    pub fn restore(&self) -> impl Future<Output = Result<u64>> + use<M> {
        let location = self.call_site();
        let name = M::META.deleted_at.as_ref().map_or("deleted_at", |soft| soft.name);
        unscoped(self.clone())
            .called_at(location)
            .update_values(Values::new().set(name, None::<Timestamp>))
    }

    /// Removes every row the query matches from the database, instead of setting their
    /// `deleted_at`, and returns the number of deleted rows.
    ///
    /// Like Eloquent's `forceDelete`, it removes soft-deleted rows that match too, without calling
    /// [`with_trashed`](Self::with_trashed). Like [`delete`](Self::delete), it runs no hooks and
    /// dispatches no events.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`delete`](Self::delete).
    #[track_caller]
    pub fn force_delete(&self) -> impl Future<Output = Result<u64>> + use<M> {
        super::update::delete_rows(unscoped(self.clone()).called_at(self.call_site()))
    }
}

/// Returns whether `model`'s row is soft deleted.
#[doc(hidden)]
pub fn __trashed<M: Model>(model: &M) -> bool {
    M::META.deleted_at.as_ref().is_some_and(|soft| (soft.trashed)(model))
}

/// Clears `model`'s `deleted_at`, after the `restoring` hook, and dispatches `Restored`.
#[doc(hidden)]
#[track_caller]
pub fn __restore<M: Model>(model: &mut M) -> impl Future<Output = Result<()>> + Send + '_ {
    let location = Location::caller();
    async move {
        let Some(soft) = &M::META.deleted_at else {
            return Ok(());
        };
        model.restoring().await?;
        let now = crate::now().timestamp();
        query_of(model)
            .called_at(location)
            .filter(key_is::<M>(key_of(model)))
            .update_values(touched::<M>(Values::new().set(soft.name, None::<Timestamp>), now))
            .await?;
        (soft.set)(model, None);
        touch(model, now);
        fire(Restored { model: model.clone() }).await
    }
}

/// Sets `model`'s `deleted_at` to now, and returns the number of rows it changed.
pub(crate) async fn trash<M: Model>(model: &mut M, location: &'static Location<'static>) -> Result<u64> {
    let Some(soft) = &M::META.deleted_at else {
        return Ok(0);
    };
    let now = crate::now().timestamp();
    let trashed = query_of(model)
        .called_at(location)
        .filter(key_is::<M>(key_of(model)))
        .update_values(touched::<M>(Values::new().set(soft.name, now), now))
        .await?;
    (soft.set)(model, Some(now));
    touch(model, now);
    Ok(trashed)
}

/// `values`, with the model's `updated_at` set to `now`, so the row and the model get the same
/// time.
fn touched<M: Model>(values: Values, now: Timestamp) -> Values {
    match &M::META.updated_at {
        Some(stamp) => values.set(stamp.name, now),
        None => values,
    }
}

/// Sets the model's `updated_at` to `now`, as the write that [`touched`] built set the row's.
fn touch<M: Model>(model: &mut M, now: Timestamp) {
    if let Some(stamp) = &M::META.updated_at {
        (stamp.set)(model, now);
    }
}

/// Removes `model`'s row, even when the model soft deletes, after the `deleting` hook, and
/// dispatches `Deleted`.
#[doc(hidden)]
#[track_caller]
pub fn __force_delete<M: Model>(model: M) -> impl Future<Output = Result<()>> + Send {
    let location = Location::caller();
    async move {
        model.deleting().await?;
        let query = query_of(&model).called_at(location).filter(key_is::<M>(key_of(&model)));
        super::update::delete_rows(query).await?;
        fire(Deleted { model }).await
    }
}
