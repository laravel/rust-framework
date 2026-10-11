use std::ops::{Deref, DerefMut};

use crate::Result;

use super::query::Source;
use super::routing::ActiveTransaction;
use super::{Backend, Connection, Query};

/// An owned writer transaction, or a borrowed savepoint. Unfinished transactions roll back on drop.
/// Use `query` for routing bookkeeping; native access through `&mut *transaction` bypasses it.
///
/// ```no_run
/// # #[cfg(feature = "database-sqlite")]
/// # async fn example(connection: laravel::db::Connection<laravel::db::sqlx::Sqlite>) -> laravel::Result<()> {
/// let mut transaction = connection.begin().await?;
/// transaction.query("INSERT INTO notes (body) VALUES (?)")
///     .bind("Keep this note").insert().await?;
/// let mut savepoint = transaction.begin().await?;
/// savepoint.query("INSERT INTO notes (body) VALUES (?)")
///     .bind("Discard this note").insert().await?;
/// savepoint.rollback().await?;
/// transaction.commit().await?;
/// # Ok(()) }
/// ```
pub struct Transaction<'c, DB: Backend> {
    connection: Connection<DB>,
    inner: sqlx::Transaction<'c, DB>,
    active: ActiveTransaction,
}

impl<'c, DB: Backend> Transaction<'c, DB> {
    pub(super) fn new(connection: Connection<DB>, inner: sqlx::Transaction<'c, DB>) -> Self {
        let active = ActiveTransaction::new(connection.entry.routing());
        Self {
            connection,
            inner,
            active,
        }
    }

    /// Prepare SQL on this transaction's pinned writer, never on another pooled connection.
    pub fn query(&mut self, sql: impl sqlx::SqlSafeStr) -> Query<'_, DB> {
        Query::new(
            Source::Transaction {
                connection: &mut self.inner,
                entry: self.connection.entry.clone(),
            },
            sql,
        )
    }

    /// Create a nested savepoint on this writer. Its commit releases the savepoint, not the outer transaction.
    ///
    /// # Errors
    /// Fails when the database cannot establish the savepoint.
    pub async fn begin(&mut self) -> Result<Transaction<'_, DB>> {
        let inner = sqlx::Transaction::begin(&mut *self.inner, None).await?;
        Ok(Transaction::new(self.connection.clone(), inner))
    }

    /// Commit the transaction or release a savepoint. Modification state remains set after completion.
    ///
    /// # Errors
    /// Fails when the database cannot commit or release the savepoint.
    pub async fn commit(self) -> Result<()> {
        self.inner.commit().await?;
        drop(self.active);
        Ok(())
    }

    /// Roll back the transaction or savepoint. This does not clear the scope's modification state.
    ///
    /// # Errors
    /// Fails when the database cannot roll back.
    pub async fn rollback(self) -> Result<()> {
        self.inner.rollback().await?;
        drop(self.active);
        Ok(())
    }
}

impl<DB: Backend> Deref for Transaction<'_, DB> {
    type Target = DB::Connection;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl<DB: Backend> DerefMut for Transaction<'_, DB> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}
