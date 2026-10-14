use std::sync::Arc;

use futures_util::future::BoxFuture;

use crate::{Error, Result};

use super::super::callbacks::{self, Frame};
use super::super::transaction::ManagedTransaction;
use super::super::{Transaction, sqlx};
use super::AnyQuery;

/// An owned writer transaction or borrowed savepoint, dispatching to the existing typed lifecycle.
/// Unfinished transactions retain native rollback-on-drop and cancellation handling.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// let connection = laravel::db::connection()?;
/// connection.transaction(|tx| Box::pin(async move {
///     let name = "Taylor";
///     laravel::db::query!(tx, "INSERT INTO users (name) VALUES ({name})").insert().await?;
///     laravel::db::after_commit(|| async { Ok(()) }).await?;
///     Ok(())
/// })).await?;
/// # Ok(()) }
/// ```
pub enum AnyTransaction<'c> {
    /// A managed PostgreSQL transaction.
    #[cfg(feature = "database-postgres")]
    Postgres(Transaction<'c, sqlx::Postgres>),
    /// A managed MySQL transaction.
    #[cfg(feature = "database-mysql")]
    MySql(Transaction<'c, sqlx::MySql>),
    /// A managed SQLite transaction.
    #[cfg(feature = "database-sqlite")]
    Sqlite(Transaction<'c, sqlx::Sqlite>),
}

native_from!(
    AnyTransaction<'c>,
    Transaction<'c, sqlx::Postgres>,
    Transaction<'c, sqlx::MySql>,
    Transaction<'c, sqlx::Sqlite>
);

impl AnyTransaction<'_> {
    /// Prepare a query borrowing this transaction's pinned writer.
    pub fn query(&mut self, sql: impl sqlx::SqlSafeStr) -> AnyQuery<'_> {
        dispatch!(self, AnyTransaction, tx => tx.query(sql).into())
    }

    /// Current physical nesting level, with one for a root transaction.
    #[must_use]
    pub fn level(&self) -> usize {
        dispatch!(self, AnyTransaction, tx => tx.level())
    }

    /// Borrow this writer for a nested savepoint using the native lifecycle.
    ///
    /// # Errors
    /// Fails on invalidated state or savepoint startup; cancellation invalidates the parent.
    pub async fn begin(&mut self) -> Result<AnyTransaction<'_>> {
        dispatch!(self, AnyTransaction, tx => tx.begin().await.map(Into::into))
    }

    /// Run a callback in this transaction's after-commit/rollback registration context.
    /// The caller retains responsibility for committing or rolling back.
    ///
    /// # Errors
    /// Returns callback errors without automatically finishing the transaction.
    pub async fn scope<T, F>(&mut self, callback: F) -> Result<T>
    where
        F: for<'tx> FnOnce(&'tx mut Self) -> BoxFuture<'tx, Result<T>>,
    {
        callbacks::scope(Some(self.frame()), async move { callback(self).await }).await
    }

    /// Register deferred work owned by this transaction, waiting for outermost commit.
    ///
    /// # Errors
    /// Rejects registration through an aborted parent context.
    pub async fn after_commit<F, Fut>(&self, callback: F) -> Result<()>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        dispatch!(self, AnyTransaction, tx => tx.after_commit(callback).await)
    }

    /// Register work for awaited rollback; drop and cancellation discard callbacks.
    ///
    /// # Errors
    /// Rejects registration through an aborted parent context.
    pub fn after_rollback<F, Fut>(&self, callback: F) -> Result<()>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        dispatch!(self, AnyTransaction, tx => tx.after_rollback(callback))
    }

    /// Commit the root transaction or release a savepoint, retaining native callback semantics.
    ///
    /// # Errors
    /// Returns commit or deferred-work errors. An `AfterCommitError` means data is already committed.
    pub async fn commit(self) -> Result<()> {
        dispatch!(self, AnyTransaction, tx => tx.commit().await)
    }

    /// Roll back the transaction or savepoint and run awaited rollback callbacks.
    ///
    /// # Errors
    /// Returns rollback or deferred-work errors.
    pub async fn rollback(self) -> Result<()> {
        dispatch!(self, AnyTransaction, tx => tx.rollback().await)
    }
}

impl ManagedTransaction for AnyTransaction<'_> {
    fn frame(&self) -> Arc<Frame> {
        dispatch!(self, AnyTransaction, tx => tx.frame())
    }

    async fn commit(self) -> Result<()> {
        self.commit().await
    }

    async fn rollback_after_error(self, error: &Error) -> Result<()> {
        dispatch!(self, AnyTransaction, tx => tx.rollback_after_error(error).await)
    }
}
