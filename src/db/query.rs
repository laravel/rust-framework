use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sqlx::pool::PoolConnection;
use sqlx::{Arguments, Encode, Execute, Executor, Type};

use crate::Result;

use super::routing::RoutingState;
use super::{Backend, Connection, Entry};

pub(super) enum Source<'c, DB: Backend> {
    Connection(Connection<DB>),
    Transaction {
        connection: &'c mut DB::Connection,
        entry: Arc<Entry>,
        invalidated: Arc<AtomicBool>,
        failed: Arc<AtomicBool>,
    },
}

enum Session<'c, DB: Backend> {
    Pooled(PoolConnection<DB>),
    Transaction(&'c mut DB::Connection, Arc<AtomicBool>, Arc<AtomicBool>),
}

impl<DB: Backend> Session<'_, DB> {
    fn finish<T>(&self, result: sqlx::Result<T>) -> Result<T> {
        result.map_err(|error| {
            let error = crate::Error::from(error);
            if let Self::Transaction(_, invalidated, failed) = self {
                if DB::invalidates_transaction(&error) {
                    invalidated.store(true, Ordering::Release);
                }
                if DB::aborts_transaction_scope(&error) {
                    failed.store(true, Ordering::Release);
                }
            }
            error
        })
    }
}

impl<DB: Backend> Deref for Session<'_, DB> {
    type Target = DB::Connection;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Pooled(connection) => connection,
            Self::Transaction(connection, _, _) => connection,
        }
    }
}

impl<DB: Backend> DerefMut for Session<'_, DB> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            Self::Pooled(connection) => connection,
            Self::Transaction(connection, _, _) => connection,
        }
    }
}

impl<'c, DB: Backend> Source<'c, DB> {
    async fn acquire(self, read: bool, force_write: bool) -> Result<(Session<'c, DB>, Option<Arc<RoutingState>>)> {
        match self {
            Self::Connection(connection) => {
                let state = connection.entry.routing();
                let physical = if read {
                    connection.acquire_read(state.as_deref(), force_write).await?
                } else {
                    connection.acquire().await?
                };
                Ok((Session::Pooled(physical), state))
            }
            Self::Transaction {
                connection,
                entry,
                invalidated,
                failed,
            } => {
                if invalidated.load(Ordering::Acquire) {
                    return Err(crate::Error::msg(
                        500,
                        "This physical transaction is no longer usable; discard it before continuing",
                    ));
                }
                if failed.load(Ordering::Acquire) {
                    return Err(crate::Error::msg(
                        500,
                        "This transaction scope failed; roll it back before continuing",
                    ));
                }
                Ok((Session::Transaction(connection, invalidated, failed), entry.routing()))
            }
        }
    }
}

/// A raw SQL query bound to a logical connection or a borrowed writer transaction.
#[must_use = "a query does nothing until it is executed"]
pub struct Query<'c, DB: Backend> {
    source: Source<'c, DB>,
    query: sqlx::query::Query<'static, DB, DB::Arguments>,
    force_write: bool,
}

impl<'c, DB: Backend> Query<'c, DB> {
    pub(super) fn new(source: Source<'c, DB>, sql: impl sqlx::SqlSafeStr) -> Self {
        Self {
            source,
            query: sqlx::query(sql),
            force_write: false,
        }
    }

    /// Bind a value using SQLx's native encoders. Never interpolate user input into SQL.
    pub fn bind<'t, T: Encode<'t, DB> + Type<DB>>(mut self, value: T) -> Self {
        self.query = self.query.bind(value);
        self
    }

    /// Use the writer for this query's reads, including locking reads and `INSERT ... RETURNING`.
    /// Writes and transaction queries always use the writer regardless of this setting.
    pub fn use_write_connection(mut self) -> Self {
        self.force_write = true;
        self
    }
}

impl<DB: Backend> Query<'_, DB>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: sqlx::IntoArguments<DB>,
{
    /// Fetch all rows using the reader unless this scope or query requires the writer.
    /// This method does not mark records modified, even for SQL with side effects.
    ///
    /// # Errors
    /// Fails on connection, binding, or SQL execution errors.
    pub async fn select(self) -> Result<Vec<DB::Row>> {
        let (mut session, _) = self.source.acquire(true, self.force_write).await?;
        let result = self.query.fetch_all(&mut *session).await;
        session.finish(result)
    }

    /// Fetch an optional row using the same routing as `select`.
    ///
    /// # Errors
    /// Fails on connection, binding, or SQL execution errors.
    pub async fn select_one(self) -> Result<Option<DB::Row>> {
        let (mut session, _) = self.source.acquire(true, self.force_write).await?;
        let result = self.query.fetch_optional(&mut *session).await;
        session.finish(result)
    }

    /// Execute on the writer and return the native result. Marks modified before execution,
    /// including zero-row statements and execution failures after acquisition.
    ///
    /// # Errors
    /// Fails on connection, binding, or SQL execution errors.
    pub async fn statement(self) -> Result<DB::QueryResult> {
        let (mut session, state) = self.source.acquire(false, true).await?;
        let mut query = self.query;
        let arguments = query.take_arguments().map_err(sqlx::Error::Encode)?.unwrap_or_default();
        let sql = query.sql();
        if let Some(state) = state {
            state.mark_modified(true);
        }
        let result = sqlx::query_with::<DB, _>(sql, arguments).execute(&mut *session).await;
        session.finish(result)
    }

    /// Execute unprepared SQL on the writer, including multiple statements where the backend permits them.
    /// Bindings are not accepted. Successful execution marks modified even when no rows are affected.
    ///
    /// # Errors
    /// Fails on bindings, connection, or SQL execution errors. Never retries SQL after execution begins.
    pub async fn unprepared(self) -> Result<DB::QueryResult> {
        let mut query = self.query;
        let arguments = query.take_arguments().map_err(sqlx::Error::Encode)?;
        if arguments.is_some_and(|arguments| arguments.len() != 0) {
            return Err(crate::Error::msg(
                500,
                "Unprepared database statements do not accept bindings",
            ));
        }
        let (mut session, state) = self.source.acquire(false, true).await?;
        let result = sqlx::raw_sql(query.sql()).execute(&mut *session).await;
        let result = session.finish(result)?;
        if let Some(state) = state {
            state.mark_modified(true);
        }
        Ok(result)
    }

    /// Execute an insert with statement-style routing and modification bookkeeping.
    ///
    /// # Errors
    /// Fails on connection, binding, or SQL execution errors.
    pub async fn insert(self) -> Result<DB::QueryResult> {
        self.statement().await
    }

    /// Execute on the writer, returning affected rows. Only a positive count marks modified.
    ///
    /// # Errors
    /// Fails on connection, binding, or SQL execution errors.
    pub async fn update(self) -> Result<u64> {
        let (mut session, state) = self.source.acquire(false, true).await?;
        let result = self.query.execute(&mut *session).await;
        let result = session.finish(result)?;
        let count = DB::rows_affected(&result);
        if let Some(state) = state {
            state.mark_modified(count > 0);
        }
        Ok(count)
    }

    /// Execute a delete with affected-row-style routing and modification bookkeeping.
    ///
    /// # Errors
    /// Fails on connection, binding, or SQL execution errors.
    pub async fn delete(self) -> Result<u64> {
        self.update().await
    }
}
