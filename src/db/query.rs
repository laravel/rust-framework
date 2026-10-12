use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures_util::TryStreamExt;
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;
use sqlx::pool::PoolConnection;
use sqlx::{Column, ColumnIndex, Decode, Either, Encode, Execute, Executor, Row, Type, ValueRef};
#[cfg(feature = "otel")]
use tracing::Instrument;

use crate::Result;

use super::routing::RoutingState;
use super::transaction::Invalidation;
use super::{Backend, Binding, Connection, Entry, QueryInfo};

pub(super) enum Source<'c, DB: Backend> {
    Connection(Connection<DB>),
    Transaction {
        connection: &'c mut DB::Connection,
        entry: Arc<Entry>,
        invalidated: Arc<Invalidation>,
        failed: Arc<AtomicBool>,
    },
}

enum Session<'c, DB: Backend> {
    Pooled(PoolConnection<DB>),
    Transaction(&'c mut DB::Connection, Arc<Invalidation>, Arc<AtomicBool>),
}

impl<DB: Backend> Session<'_, DB> {
    fn finish<T>(&self, result: sqlx::Result<T>, info: &QueryInfo) -> Result<T> {
        result.map_err(|error| {
            let error = crate::Error::from(anyhow::Error::new(error).context(info.clone()));
            if let Self::Transaction(_, invalidated, failed) = self {
                invalidated.record::<DB>(&error);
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
    fn entry(&self) -> Arc<Entry> {
        match self {
            Self::Connection(connection) => Arc::clone(&connection.entry),
            Self::Transaction { entry, .. } => Arc::clone(entry),
        }
    }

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
                if invalidated.is_set() {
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
    sql: sqlx::SqlStr,
    force_write: bool,
    bindings: Vec<Binding>,
    replay: bool,
}

impl<'c, DB: Backend> Query<'c, DB> {
    pub(super) fn new(source: Source<'c, DB>, sql: impl sqlx::SqlSafeStr) -> Self {
        let sql = sql.into_sql_str();
        Self {
            source,
            query: sqlx::query(sql.clone()),
            sql,
            force_write: false,
            bindings: Vec::new(),
            replay: false,
        }
    }

    /// Bind a value using SQLx's native encoders. Never interpolate user input into SQL.
    pub fn bind<'t, T: Encode<'t, DB> + Type<DB>>(mut self, value: T) -> Self {
        self.bindings.push(Binding {
            type_name: std::any::type_name::<T>(),
            value: None,
        });
        self.query = self.query.bind(value);
        self
    }

    #[doc(hidden)]
    pub fn __bind_template<'t, T: Encode<'t, DB> + Type<DB>>(self, sql: &mut String, value: T) -> Self {
        use std::fmt::Write;

        if DB::NAME == "PostgreSQL" {
            write!(sql, "${}", self.bindings.len() + 1).expect("writing to a String cannot fail");
        } else {
            sql.push('?');
        }

        self.bind(value)
    }

    #[doc(hidden)]
    pub fn __finish_template(mut self, sql: impl sqlx::SqlSafeStr, empty_list: bool) -> Self
    where
        DB::Arguments: sqlx::IntoArguments<DB>,
    {
        let arguments = if empty_list {
            Err("SQL expansion requires at least one value or row".into())
        } else {
            self.query
                .take_arguments()
                .map(|arguments| arguments.unwrap_or_default())
        };
        self.sql = sql.into_sql_str();
        self.query = sqlx::__query_with_result(self.sql.clone(), arguments);

        self
    }

    /// Explicitly disclose a binding's Debug representation in diagnostics. Never use for secrets.
    pub fn bind_visible<'t, T: Encode<'t, DB> + Type<DB> + std::fmt::Debug>(mut self, value: T) -> Self {
        self.bindings.push(Binding {
            type_name: std::any::type_name::<T>(),
            value: Some(format!("{value:?}")),
        });
        self.query = self.query.bind(value);
        self
    }

    /// Replay this complete non-streaming query once after a classified lost connection.
    /// Only use for idempotent operations: a disconnected server may already have applied the first attempt.
    /// Transactions and cursors never replay, even when this option is requested.
    pub fn retry_on_lost_connection(mut self) -> Self {
        self.replay = true;
        self
    }

    /// Use the writer for this query's reads, including locking reads and `INSERT ... RETURNING`.
    /// Writes and transaction queries always use the writer regardless of this setting.
    pub fn use_write_connection(mut self) -> Self {
        self.force_write = true;
        self
    }

    fn info(&self, read: bool) -> QueryInfo {
        let entry = self.source.entry();
        QueryInfo {
            connection: entry.name.clone(),
            driver: DB::NAME,
            sql: self.sql.as_str().to_owned(),
            bindings: self.bindings.clone(),
            read,
            elapsed: Duration::ZERO,
        }
    }
}

enum Modification<T> {
    None,
    Before,
    After(fn(&T) -> bool),
}

/// One native completion group, including empty groups and affected-only completions.
pub struct ResultSet<DB: Backend> {
    /// Rows preceding this completion.
    pub rows: Vec<DB::Row>,
    /// Native completion metadata, including affected rows and driver-specific insert IDs.
    pub result: DB::QueryResult,
}

impl<'c, DB: Backend> Query<'c, DB>
where
    for<'s> &'s mut DB::Connection: Executor<'s, Database = DB>,
    DB::Arguments: sqlx::IntoArguments<DB>,
{
    /// Fetch all rows using the reader unless this scope or query requires the writer.
    /// This method does not mark records modified, even for SQL with side effects.
    ///
    /// # Errors
    /// Fails on connection, binding, or SQL execution errors.
    pub async fn select(self) -> Result<Vec<DB::Row>> {
        self.run(true, Modification::None, |connection, query| {
            Box::pin(query.fetch_all(connection))
        })
        .await
    }

    /// Fetch an optional row using the same routing as `select`.
    ///
    /// # Errors
    /// Fails on connection, binding, or SQL execution errors.
    pub async fn select_one(self) -> Result<Option<DB::Row>> {
        self.run(true, Modification::None, |connection, query| {
            Box::pin(query.fetch_optional(connection))
        })
        .await
    }

    /// Fetch the first row's only column, or `None` for no rows. SQL NULL requires an optional value type.
    ///
    /// ```no_run
    /// # #[cfg(feature = "database-sqlite")]
    /// # async fn example(connection: laravel::db::Connection<laravel::db::sqlx::Sqlite>) -> laravel::Result<()> {
    /// let count = connection.query("SELECT COUNT(*) FROM users").scalar::<i64>().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails on execution/decoding errors or when the first row contains more than one column.
    pub async fn scalar<T>(self) -> Result<Option<T>>
    where
        T: for<'r> Decode<'r, DB> + Type<DB>,
        usize: ColumnIndex<DB::Row>,
    {
        self.select_one()
            .await?
            .map(|row| {
                if row.columns().len() != 1 {
                    return Err(crate::Error::msg(
                        500,
                        "A scalar database query must return exactly one column",
                    ));
                }
                row.try_get(0).map_err(Into::into)
            })
            .transpose()
    }

    /// Collect every native result completion from a prepared query (including stored procedures).
    /// Empty result sets, affected-only groups and a procedure's final completion are retained.
    /// Use `use_write_connection` for calls with side effects; this read operation does not mark modified.
    ///
    /// # Errors
    /// Fails on acquisition, bindings or query execution errors.
    pub async fn select_result_sets(self) -> Result<Vec<ResultSet<DB>>> {
        self.run(true, Modification::None, |connection, query| {
            Box::pin(collect_sets(connection.fetch_many(query)))
        })
        .await
    }

    /// Collect native result groups from unprepared SQL, supporting batches where the driver permits them.
    /// Bindings are rejected. Routing/modification semantics match `select_result_sets`.
    ///
    /// # Errors
    /// Fails on bindings, acquisition or execution errors.
    pub async fn unprepared_result_sets(self) -> Result<Vec<ResultSet<DB>>> {
        if !self.bindings.is_empty() {
            return Err(crate::Error::msg(
                500,
                "Unprepared database statements do not accept bindings",
            ));
        }
        self.run(true, Modification::None, |connection, query| {
            Box::pin(collect_sets(sqlx::raw_sql(query.sql()).fetch_many(connection)))
        })
        .await
    }

    /// Execute on the writer and return the native result. Marks modified before execution,
    /// including zero-row statements and execution failures after acquisition.
    ///
    /// # Errors
    /// Fails on connection, binding, or SQL execution errors.
    pub async fn statement(self) -> Result<DB::QueryResult> {
        self.run(false, Modification::Before, |connection, query| {
            Box::pin(query.execute(connection))
        })
        .await
    }

    /// Execute unprepared SQL on the writer, including multiple statements where the backend permits them.
    /// Bindings are not accepted. Successful execution marks modified even when no rows are affected.
    ///
    /// # Errors
    /// Fails on bindings, connection, or SQL execution errors.
    pub async fn unprepared(self) -> Result<DB::QueryResult> {
        if !self.bindings.is_empty() {
            return Err(crate::Error::msg(
                500,
                "Unprepared database statements do not accept bindings",
            ));
        }
        self.run(false, Modification::After(|_| true), |connection, query| {
            Box::pin(sqlx::raw_sql(query.sql()).execute(connection))
        })
        .await
    }

    /// Execute an insert with statement-style routing and modification bookkeeping.
    ///
    /// # Errors
    /// Fails on connection, binding, or SQL execution errors.
    pub async fn insert(self) -> Result<DB::QueryResult> {
        self.statement().await
    }

    /// Execute an insert on the writer and fetch its first returned row, or `None` for no rows.
    /// Supply the SQL's `RETURNING` clause explicitly on a backend that supports it.
    /// Modification bookkeeping matches [`Self::insert`], including failures and zero-row inserts.
    ///
    /// ```no_run
    /// # #[cfg(feature = "database-sqlite")]
    /// # async fn example(connection: laravel::db::Connection<laravel::db::sqlx::Sqlite>) -> laravel::Result<()> {
    /// let user = connection.query("INSERT INTO users (name) VALUES (?) RETURNING id, name")
    ///     .bind("Taylor").insert_returning().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails on acquisition, binding or execution errors, including unsupported SQL syntax.
    pub async fn insert_returning(self) -> Result<Option<DB::Row>> {
        Ok(self.returning(true, 1).await?.into_iter().next())
    }

    /// Execute an insert and collect every returned row. Supply `RETURNING` explicitly.
    /// Routing and modification bookkeeping match [`Self::insert_returning`].
    ///
    /// # Errors
    /// Fails on acquisition, binding or execution errors, including unsupported SQL syntax.
    pub async fn insert_returning_all(self) -> Result<Vec<DB::Row>> {
        self.returning(true, usize::MAX).await
    }

    /// Execute an update on the writer and return its first row, or `None`.
    /// Supply `RETURNING` explicitly. Only positive native affected rows mark modified.
    /// All results are consumed before returning; additional rows are discarded.
    ///
    /// # Errors
    /// Fails on acquisition, binding or execution errors, including unsupported SQL syntax.
    pub async fn update_returning(self) -> Result<Option<DB::Row>> {
        Ok(self.returning(false, 1).await?.into_iter().next())
    }

    /// Execute an update and collect every returned row, with [`Self::update_returning`] bookkeeping.
    ///
    /// # Errors
    /// Fails on acquisition, binding or execution errors, including unsupported SQL syntax.
    pub async fn update_returning_all(self) -> Result<Vec<DB::Row>> {
        self.returning(false, usize::MAX).await
    }

    /// Execute a delete and return its first row, with [`Self::update_returning`] bookkeeping.
    ///
    /// # Errors
    /// Fails on acquisition, binding or execution errors, including unsupported SQL syntax.
    pub async fn delete_returning(self) -> Result<Option<DB::Row>> {
        self.update_returning().await
    }

    /// Execute a delete and collect every returned row, with [`Self::update_returning`] bookkeeping.
    ///
    /// # Errors
    /// Fails on acquisition, binding or execution errors, including unsupported SQL syntax.
    pub async fn delete_returning_all(self) -> Result<Vec<DB::Row>> {
        self.update_returning_all().await
    }

    async fn returning(self, insert: bool, limit: usize) -> Result<Vec<DB::Row>> {
        let modification = if insert {
            Modification::Before
        } else {
            Modification::After(|(_, modified)| *modified)
        };
        self.run(false, modification, move |connection, query| {
            Box::pin(async move {
                let mut stream = connection.fetch_many(query);
                let mut rows = Vec::new();
                let mut modified = false;
                while let Some(result) = stream.try_next().await? {
                    match result {
                        Either::Left(result) => modified |= DB::rows_affected(&result) > 0,
                        Either::Right(row) if rows.len() < limit => rows.push(row),
                        Either::Right(_) => {}
                    }
                }
                Ok((rows, modified))
            })
        })
        .await
        .map(|(rows, _)| rows)
    }

    /// Execute an insert on the writer and return its first generated integer ID.
    /// PostgreSQL/SQLite require an explicit `RETURNING` clause with exactly one integer column.
    /// MySQL uses native auto-increment metadata instead, without a `RETURNING` clause.
    /// `None` means no returned row, or no MySQL generated ID. No SQL rewriting is performed.
    /// Use [`Self::insert_returning`] for UUIDs, other key types or multiple returned columns.
    /// Modification bookkeeping matches [`Self::insert`].
    ///
    /// ```no_run
    /// # #[cfg(feature = "database-sqlite")]
    /// # async fn example(connection: laravel::db::Connection<laravel::db::sqlx::Sqlite>) -> laravel::Result<()> {
    /// let id = connection.query("INSERT INTO users (name) VALUES (?) RETURNING id")
    ///     .bind("Taylor").insert_returning_id().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails on execution/decoding errors, multiple returned columns or MySQL IDs above `i64::MAX`.
    pub async fn insert_returning_id(self) -> Result<Option<i64>>
    where
        i64: for<'r> Decode<'r, DB> + Type<DB>,
        i32: for<'r> Decode<'r, DB> + Type<DB>,
        i16: for<'r> Decode<'r, DB> + Type<DB>,
        usize: ColumnIndex<DB::Row>,
    {
        if DB::INSERT_ID_FROM_RESULT {
            return DB::last_insert_id(&self.insert().await?);
        }

        self.insert_returning()
            .await?
            .map(|row| {
                if row.columns().len() != 1 {
                    return Err(crate::Error::msg(
                        500,
                        "An insert returning ID must return exactly one column",
                    ));
                }
                if row.try_get_raw(0)?.is_null() {
                    return Err(sqlx::Error::ColumnDecode {
                        index: "0".into(),
                        source: sqlx::error::UnexpectedNullError.into(),
                    }
                    .into());
                }
                let type_info = row.columns()[0].type_info();
                if <i64 as Type<DB>>::compatible(type_info) {
                    row.try_get::<i64, _>(0).map_err(Into::into)
                } else if <i32 as Type<DB>>::compatible(type_info) {
                    row.try_get::<i32, _>(0).map(i64::from).map_err(Into::into)
                } else {
                    row.try_get::<i16, _>(0).map(i64::from).map_err(Into::into)
                }
            })
            .transpose()
    }

    /// Execute on the writer, returning affected rows. Only a positive count marks modified.
    ///
    /// # Errors
    /// Fails on connection, binding, or SQL execution errors.
    pub async fn update(self) -> Result<u64> {
        self.run(false, Modification::After(|count| *count > 0), |connection, query| {
            Box::pin(async move { query.execute(connection).await.map(|result| DB::rows_affected(&result)) })
        })
        .await
    }

    /// Execute a delete with affected-row-style routing and modification bookkeeping.
    ///
    /// # Errors
    /// Fails on connection, binding, or SQL execution errors.
    pub async fn delete(self) -> Result<u64> {
        self.update().await
    }

    async fn run<T: Send>(
        self,
        read: bool,
        modification: Modification<T>,
        execute: impl for<'s> Fn(
            &'s mut DB::Connection,
            sqlx::query::Query<'static, DB, DB::Arguments>,
        ) -> BoxFuture<'s, sqlx::Result<T>>,
    ) -> Result<T> {
        let entry = self.source.entry();
        let mut info = self.info(read);
        #[cfg(feature = "otel")]
        let span = crate::telemetry::query(info.driver, &info.connection, &info.sql);
        let result = async {
            entry.before_query(&info)?;
            let mut query = self.query;
            let arguments = query
                .take_arguments()
                .map_err(|error| {
                    crate::Error::from(anyhow::Error::new(sqlx::Error::Encode(error)).context(info.clone()))
                })?
                .unwrap_or_default();
            let sql = query.sql();
            let reconnect = match &self.source {
                Source::Connection(connection) if self.replay => Some(connection.clone()),
                _ => None,
            };
            let retry_arguments = reconnect.as_ref().map(|_| DB::clone_arguments(&arguments));
            let (mut session, state) = self.source.acquire(read, self.force_write).await?;
            if matches!(modification, Modification::Before)
                && let Some(state) = &state
            {
                state.mark_modified(true);
            }
            let started = Instant::now();
            let result = execute(&mut session, sqlx::query_with(sql.clone(), arguments)).await;
            info.elapsed = started.elapsed();
            let result = session.finish(result, &info);
            drop(session);
            let result = match result {
                Err(error) if reconnect.is_some() && super::is_lost_connection(&error) => {
                    let connection = reconnect.expect("only replayable connection queries enter this branch");
                    connection.disconnect();
                    let (mut session, _) = Source::Connection(connection).acquire(read, self.force_write).await?;
                    let started = Instant::now();
                    let result = execute(
                        &mut session,
                        sqlx::query_with(sql, retry_arguments.expect("replay arguments were saved")),
                    )
                    .await;
                    info.elapsed += started.elapsed();
                    session.finish(result, &info)
                }
                result => result,
            };
            let value = result?;
            if let Modification::After(modified) = modification
                && let Some(state) = state
            {
                state.mark_modified(modified(&value));
            }
            entry.record_query(&info);
            Ok(value)
        };
        #[cfg(feature = "otel")]
        let result = result.instrument(span.clone());
        let result = result.await;
        #[cfg(feature = "otel")]
        {
            if result.is_err() {
                crate::telemetry::failure(&span, "database_error");
            }
            crate::telemetry::end(&span);
        }
        result
    }

    /// Stream rows to an async callback sequentially, without collecting the complete result.
    /// Pool leases remain checked out while callbacks run and are released on completion,
    /// error or cancellation. Transaction queries borrow their transaction's connection instead.
    /// Routing and replay behavior match [`Self::cursor`].
    ///
    /// ```no_run
    /// # #[cfg(feature = "database-sqlite")]
    /// # async fn example(connection: laravel::db::Connection<laravel::db::sqlx::Sqlite>) -> laravel::Result<()> {
    /// use laravel::db::sqlx::Row;
    /// connection.query("SELECT email FROM users").each(|row| async move {
    ///     let email: String = row.try_get("email")?;
    ///     println!("{email}");
    ///     Ok(())
    /// }).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Stops at the first acquisition, binding, query or callback error and returns it.
    pub async fn each<F, Fut>(self, mut callback: F) -> Result<()>
    where
        F: FnMut(DB::Row) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        let mut cursor = self.cursor();
        while let Some(row) = cursor.try_next().await? {
            callback(row).await?;
        }

        Ok(())
    }

    /// Stream rows incrementally, retaining one physical lease until exhaustion or drop.
    /// Polling restores the creating application context and tracing span. Cursors never replay SQL.
    /// Successful execution is observed at the first row (or empty completion), not after consumer delays.
    /// Errors are yielded once and the stream ends; transaction errors retain failure tracking.
    pub fn cursor(self) -> BoxStream<'c, Result<DB::Row>> {
        let context = crate::context::Context::current();
        let span = tracing::Span::current();
        #[cfg(feature = "otel")]
        let (entry, sql, mut query_span) = (self.source.entry(), self.sql.clone(), None);
        let stream = async_stream::try_stream! {
            let entry = self.source.entry();
            let mut info = self.info(true);
            entry.before_query(&info)?;
            let mut query = self.query;
            let arguments = query.take_arguments()
                .map_err(|error| crate::Error::from(anyhow::Error::new(sqlx::Error::Encode(error)).context(info.clone())))?
                .unwrap_or_default();
            let query = sqlx::query_with(query.sql(), arguments);
            let (mut session, _) = self.source.acquire(true, self.force_write).await?;
            let started = Instant::now();
            let mut observed = false;
            let mut rows = query.fetch(&mut *session);
            let error = loop {
                match rows.try_next().await {
                    Ok(row) => {
                        if !observed {
                            info.elapsed = started.elapsed();
                            entry.record_query(&info);
                            observed = true;
                        }
                        match row {
                            Some(row) => yield row,
                            None => break None,
                        }
                    }
                    Err(error) => break Some(error),
                }
            };
            drop(rows);
            if let Some(error) = error {
                info.elapsed = started.elapsed();
                session.finish::<()>(Err(error), &info)?;
            }
        };
        let mut stream = Box::pin(stream);
        Box::pin(futures_util::stream::poll_fn(move |cx| {
            let _entered = span.enter();
            #[cfg(feature = "otel")]
            let query_span =
                query_span.get_or_insert_with(|| crate::telemetry::query(DB::NAME, &entry.name, sql.as_str()));
            #[cfg(feature = "otel")]
            let _query = query_span.enter();
            let result = match &context {
                Some(context) => context
                    .clone()
                    .sync_scope(|| futures_util::Stream::poll_next(stream.as_mut(), cx)),
                None => futures_util::Stream::poll_next(stream.as_mut(), cx),
            };
            #[cfg(feature = "otel")]
            if let std::task::Poll::Ready(row) = &result {
                if matches!(row, Some(Err(_))) {
                    crate::telemetry::failure(query_span, "database_error");
                }
                if row.is_none() || matches!(row, Some(Err(_))) {
                    crate::telemetry::end(query_span);
                }
            }
            result
        }))
    }
}

async fn collect_sets<DB: Backend>(
    mut stream: BoxStream<'_, sqlx::Result<Either<DB::QueryResult, DB::Row>>>,
) -> sqlx::Result<Vec<ResultSet<DB>>> {
    let mut sets = Vec::new();
    let mut rows = Vec::new();
    while let Some(item) = stream.try_next().await? {
        match item {
            Either::Right(row) => rows.push(row),
            Either::Left(result) => sets.push(ResultSet {
                rows: std::mem::take(&mut rows),
                result,
            }),
        }
    }
    Ok(sets)
}
