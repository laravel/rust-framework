//! Soft deletes, which mark a row as deleted with a timestamp instead of removing it.
//!
//! A `#[model(soft_deletes)]` model's queries leave out the rows whose `deleted_at` is set, and its
//! `delete` sets the column instead of removing the row.

use std::panic::Location;

use futures_util::future::Either;

use super::lifecycle::{Deleted, fire};
use super::query::{key_is, query_of};
use super::update::single_table;
use super::write::key_of;
use super::{Model, SoftDelete};
use crate::Result;
use crate::db::{Builder, Condition, Expr, Values};
use crate::time::Timestamp;

/// A model whose rows are soft deleted, which `#[model(soft_deletes)]` implements.
///
/// The model's queries leave out soft deleted rows, unless they call
/// [`with_trashed`](Builder::with_trashed) or [`only_trashed`](Builder::only_trashed).
pub trait SoftDeletes: Model {}

/// Returns the soft delete column of `M`, which `#[model(soft_deletes)]` always declares.
fn column<M: SoftDeletes>() -> SoftDelete<M> {
    M::META
        .deleted_at
        .expect("`#[model(soft_deletes)]` declares the `deleted_at` column")
}

/// Returns the condition that a row of `M` isn't soft deleted.
pub(crate) fn not_trashed<M: Model>(deleted_at: SoftDelete<M>) -> Condition {
    Expr::qualified(M::META.table, deleted_at.name).is_null()
}

/// Returns the values that soft delete a row at `now`, and touch its `updated_at`.
fn trashing<M: Model>(deleted_at: SoftDelete<M>, now: Timestamp) -> Values {
    let values = Values::new().set(deleted_at.name, now);
    match M::META.updated_at {
        Some(updated_at) => values.set(updated_at.name, now),
        None => values,
    }
}

/// Returns the values that restore a soft deleted row at `now`.
fn restoring<M: Model>(deleted_at: SoftDelete<M>, now: Timestamp) -> Values {
    let values = Values::new().set(deleted_at.name, None::<Timestamp>);
    match M::META.updated_at {
        Some(updated_at) => values.set(updated_at.name, now),
        None => values,
    }
}

/// Query methods of models whose rows are soft deleted.
impl<M: SoftDeletes> Builder<M> {
    /// Includes soft deleted rows in the query's results.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # use laravel::time::Timestamp;
    /// # #[model(soft_deletes)] pub struct Post { pub id: i64, pub deleted_at: Option<Timestamp> }
    /// # async fn example() -> laravel::Result<()> {
    /// let every_post = Post::query().with_trashed().get().await?;
    /// # Ok(()) }
    /// ```
    pub fn with_trashed(mut self) -> Self {
        self.without_trashed_scope();
        self
    }

    /// Returns only the soft deleted rows.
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
        self.with_trashed().filter(!not_trashed(column::<M>()))
    }

    /// Restores the soft deleted rows that the query matches, and returns the number of restored
    /// rows.
    ///
    /// The restore reaches soft deleted rows without [`only_trashed`](Self::only_trashed), and
    /// leaves rows that aren't deleted as they are. It runs no hooks and dispatches no events.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # use laravel::time::Timestamp;
    /// # #[model(soft_deletes)] pub struct Post { pub id: i64, pub user_id: i64, pub deleted_at: Option<Timestamp> }
    /// # async fn example() -> laravel::Result<()> {
    /// let restored = Post::query().filter(Post::user_id.eq(1)).restore().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`update_values`](Self::update_values).
    #[track_caller]
    pub fn restore(&self) -> impl Future<Output = Result<u64>> + use<M> {
        let location = self.call_site();
        self.clone()
            .called_at(location)
            .only_trashed()
            .update_values(restoring(column::<M>(), crate::now().timestamp()))
    }

    /// Removes every row that the query matches from the table, rather than soft deleting it,
    /// and returns the number of removed rows.
    ///
    /// The query leaves out soft deleted rows unless it calls [`with_trashed`](Self::with_trashed)
    /// or [`only_trashed`](Self::only_trashed) first. Like [`delete`](Self::delete), it runs no
    /// hooks and dispatches no events.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`delete`](Self::delete).
    #[track_caller]
    pub fn force_delete(&self) -> impl Future<Output = Result<u64>> + use<M> {
        single_table(self.clone().called_at(self.call_site())).delete_rows()
    }
}

impl<M: Model> Builder<M> {
    /// Deletes the rows the query matches: soft deletes them when the model has soft deletes, and
    /// removes them otherwise.
    pub(crate) fn delete_or_trash(&self) -> impl Future<Output = Result<u64>> + use<M> {
        let query = single_table(self.clone().called_at(self.call_site()));
        match M::META.deleted_at {
            Some(deleted_at) => Either::Left(query.update_rows(trashing(deleted_at, crate::now().timestamp()))),
            None => Either::Right(query.delete_rows()),
        }
    }
}

/// Deletes the model's row after the `deleting` hook, dispatches `Deleted`, and returns the number
/// of deleted rows.
///
/// A soft deleting model's row gets its `deleted_at`, unless `force` removes the row anyway.
pub(crate) async fn delete<M: Model>(mut model: M, force: bool, location: &'static Location<'static>) -> Result<u64> {
    model.deleting().await?;
    let query = query_of(&model).called_at(location).filter(key_is::<M>(key_of(&model)));
    let deleted = match M::META.deleted_at {
        Some(deleted_at) if !force => {
            let now = crate::now().timestamp();
            let deleted = query.update_rows(trashing(deleted_at, now)).await?;
            (deleted_at.set)(&mut model, Some(now));
            if let Some(updated_at) = M::META.updated_at {
                (updated_at.set)(&mut model, now);
            }
            deleted
        }
        _ => single_table(query).delete_rows().await?,
    };
    fire(Deleted { model }).await?;

    Ok(deleted)
}

#[doc(hidden)]
#[track_caller]
pub fn __force_delete<M: SoftDeletes>(model: M) -> impl Future<Output = Result<()>> + Send {
    let location = Location::caller();
    async move {
        delete(model, true, location).await?;
        Ok(())
    }
}

#[doc(hidden)]
#[track_caller]
pub fn __restore<M: SoftDeletes>(model: &mut M) -> impl Future<Output = Result<()>> + Send + '_ {
    let location = Location::caller();
    let now = crate::now().timestamp();
    let deleted_at = column::<M>();
    let write = query_of(model)
        .called_at(location)
        .filter(key_is::<M>(key_of(model)))
        .update_rows(restoring(deleted_at, now));
    async move {
        write.await?;
        (deleted_at.set)(model, None);
        if let Some(updated_at) = M::META.updated_at {
            (updated_at.set)(model, now);
        }
        Ok(())
    }
}
