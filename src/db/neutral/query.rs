use futures_util::stream::BoxStream;
use futures_util::{StreamExt, TryStreamExt};

use crate::{Error, Result};

use super::super::{Query, sqlx};
use super::row::FromRow;
use super::{AnyRow, Decode, Value, temporal};

macro_rules! bind_unsigned {
    ($query:expr, $method:ident, $value:expr, MySql $(, $sql:expr)?) => {
        $query.$method($($sql,)? $value)
    };
    ($query:expr, $method:ident, $value:expr, $driver:ident $(, $sql:expr)?) => {
        $query.$method($($sql,)? $value.map(super::value::SignedInteger))
    };
}

macro_rules! bind_uuid {
    ($query:expr, $method:ident, $value:expr, Postgres $(, $sql:expr)?) => {
        $query.$method($($sql,)? $value)
    };
    ($query:expr, $method:ident, $value:expr, $driver:ident $(, $sql:expr)?) => {
        $query.$method($($sql,)? $value.map(|value| value.to_string()))
    };
}

macro_rules! bind_decimal {
    ($query:expr, $method:ident, $value:expr, Sqlite $(, $sql:expr)?) => {
        $query.$method($($sql,)? $value.map(|value| value.to_string()))
    };
    ($query:expr, $method:ident, $value:expr, $driver:ident $(, $sql:expr)?) => {
        $query.$method($($sql,)? $value.as_deref())
    };
}

macro_rules! bind_value {
    ($query:expr, $method:ident, $value:expr, $driver:ident $(, $sql:expr)?) => {
        match $value {
            Value::Boolean(value) => $query.$method($($sql,)? value),
            Value::SmallInteger(value) => $query.$method($($sql,)? value),
            Value::Integer(value) => $query.$method($($sql,)? value),
            Value::BigInteger(value) => $query.$method($($sql,)? value),
            Value::UnsignedInteger(value) => bind_unsigned!($query, $method, value, $driver $(, $sql)?),
            Value::Real(value) => $query.$method($($sql,)? value),
            Value::Double(value) => $query.$method($($sql,)? value),
            Value::Text(value) => $query.$method($($sql,)? value.as_deref()),
            Value::Binary(value) => $query.$method($($sql,)? value.as_deref()),
            Value::Date(value) => $query.$method($($sql,)? value.map(temporal::date)),
            Value::Time(value) => $query.$method($($sql,)? value.map(temporal::time)),
            Value::DateTime(value) => $query.$method($($sql,)? value.map(temporal::datetime)),
            Value::Timestamp(value) => $query.$method($($sql,)? value.map(temporal::timestamp)),
            Value::Decimal(value) => bind_decimal!($query, $method, value, $driver $(, $sql)?),
            Value::Json(value) => $query.$method($($sql,)? value.map(sqlx::types::Json)),
            Value::Uuid(value) => bind_uuid!($query, $method, value, $driver $(, $sql)?),
            Value::Ulid(value) => $query.$method($($sql,)? value.map(|value| value.to_string())),
        }
    };
}

macro_rules! bind_query {
    ($query:expr, $method:ident, $value:expr $(, $sql:expr)?) => {
        match $query {
            #[cfg(feature = "database-postgres")]
            AnyQuery::Postgres(query) => bind_value!(query, $method, $value, Postgres $(, $sql)?).into(),
            #[cfg(feature = "database-mysql")]
            AnyQuery::MySql(query) => bind_value!(query, $method, $value, MySql $(, $sql)?).into(),
            #[cfg(feature = "database-sqlite")]
            AnyQuery::Sqlite(query) => bind_value!(query, $method, $value, Sqlite $(, $sql)?).into(),
            AnyQuery::Failed(error) => AnyQuery::Failed(error),
        }
    };
}

/// A driver-neutral raw query using the selected backend's existing execution path.
#[derive(Debug)]
#[must_use = "a query does nothing until it is executed"]
#[non_exhaustive]
pub enum AnyQuery<'c> {
    /// A managed PostgreSQL query.
    #[cfg(feature = "database-postgres")]
    Postgres(Query<'c, sqlx::Postgres>),
    /// A managed MySQL query.
    #[cfg(feature = "database-mysql")]
    MySql(Query<'c, sqlx::MySql>),
    /// A managed SQLite query.
    #[cfg(feature = "database-sqlite")]
    Sqlite(Query<'c, sqlx::Sqlite>),
    /// A query without a connection, such as `db::query!` on an undefined default connection.
    /// Running it returns the error.
    #[doc(hidden)]
    Failed(Error),
}

native_from!(
    AnyQuery<'c>,
    Query<'c, sqlx::Postgres>,
    Query<'c, sqlx::MySql>,
    Query<'c, sqlx::Sqlite>
);

impl<'c> AnyQuery<'c> {
    /// Encode a supported or nullable parameter immediately. Borrowed values remain usable.
    pub fn bind<'a>(self, value: impl Into<Value<'a>>) -> Self {
        let value = value.into();
        bind_query!(self, bind, value)
    }

    /// Bind a parameter while explicitly disclosing its debug value in diagnostics.
    /// Never use this for credentials or other secrets.
    pub fn bind_visible<'a>(self, value: impl Into<Value<'a>>) -> Self {
        let value = value.into();
        bind_query!(self, bind_visible, value)
    }

    #[doc(hidden)]
    pub fn __bind_template<'a>(self, sql: &mut String, value: impl Into<Value<'a>>) -> Self {
        let value = value.into();
        bind_query!(self, __bind_template, value, sql)
    }

    #[doc(hidden)]
    pub fn __finish_template(self, sql: impl sqlx::SqlSafeStr, empty_list: bool) -> Self {
        dispatch!(self, AnyQuery, query => query.__finish_template(sql, empty_list).into(), error => AnyQuery::Failed(error))
    }

    /// Route reads for this query to the writer. Writes and transactions already use it.
    pub fn use_write_connection(self) -> Self {
        dispatch!(self, AnyQuery, query => query.use_write_connection().into(), error => AnyQuery::Failed(error))
    }

    /// Permit one lost-connection replay of an idempotent non-streaming query outside transactions.
    pub fn retry_on_lost_connection(self) -> Self {
        dispatch!(self, AnyQuery, query => query.retry_on_lost_connection().into(), error => AnyQuery::Failed(error))
    }

    /// Fetch all native-backed rows using managed read routing.
    ///
    /// # Errors
    /// Fails on acquisition, binding or execution errors.
    pub async fn select(self) -> Result<Vec<AnyRow>> {
        dispatch!(self, AnyQuery, query => query.select().await.map(|rows| rows.into_iter().map(Into::into).collect()), error => Err(error))
    }

    /// Fetch an optional native-backed row using managed read routing.
    ///
    /// # Errors
    /// Fails on acquisition, binding or execution errors.
    pub async fn select_one(self) -> Result<Option<AnyRow>> {
        dispatch!(self, AnyQuery, query => query.select_one().await.map(|row| row.map(Into::into)), error => Err(error))
    }

    /// Fetch and map all rows using the same managed read routing as [`Self::select`].
    ///
    /// ```no_run
    /// # async fn example(connection: laravel::db::AnyConnection) -> laravel::Result<()> {
    /// #[derive(laravel::db::FromRow)]
    /// struct User { id: i64, name: String }
    /// let users = connection.query("SELECT id, name FROM users").select_as::<User>().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Returns query errors or the first row-mapping error.
    pub async fn select_as<T: FromRow>(self) -> Result<Vec<T>> {
        self.select().await?.iter().map(T::from_row).collect()
    }

    /// Fetch and map the first row, returning `None` when no rows match.
    /// See [`Self::select_as`] for a derived mapping example.
    ///
    /// # Errors
    /// Returns query or row-mapping errors.
    pub async fn select_one_as<T: FromRow>(self) -> Result<Option<T>> {
        self.select_one().await?.as_ref().map(T::from_row).transpose()
    }

    /// Decode the first row's only column. Nullable decoding distinguishes SQL NULL from no row.
    ///
    /// # Errors
    /// Fails on execution or decoding errors, or when a returned row has multiple columns.
    pub async fn scalar<T: Decode>(self) -> Result<Option<T>> {
        self.select_one()
            .await?
            .map(|row| {
                if row.len() != 1 {
                    return Err(Error::msg(
                        500,
                        "a scalar database query must return exactly one column",
                    ));
                }
                row.try_get(0_usize)
            })
            .transpose()
    }

    /// Execute on the writer with statement-style modification bookkeeping.
    ///
    /// # Errors
    /// Fails on acquisition, binding or execution errors.
    pub async fn statement(self) -> Result<AnyQueryResult> {
        dispatch!(self, AnyQuery, query => query.statement().await.map(Into::into), error => Err(error))
    }

    /// Execute an insert on the writer, retaining native completion metadata.
    ///
    /// # Errors
    /// Fails on acquisition, binding or execution errors.
    pub async fn insert(self) -> Result<AnyQueryResult> {
        dispatch!(self, AnyQuery, query => query.insert().await.map(Into::into), error => Err(error))
    }

    /// Execute an insert on the writer and fetch its first returned row, or `None` for no rows.
    /// Supply `RETURNING` explicitly where the backend supports it. This method does not rewrite SQL.
    /// Modification bookkeeping matches [`Self::insert`].
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let name = "Taylor";
    /// let user = laravel::db::query!("INSERT INTO users (name) VALUES ({name}) RETURNING id, name")
    ///     .insert_returning().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails on acquisition, binding or execution errors, including unsupported SQL syntax.
    pub async fn insert_returning(self) -> Result<Option<AnyRow>> {
        dispatch!(self, AnyQuery, query => query.insert_returning().await.map(|row| row.map(Into::into)), error => Err(error))
    }

    /// Execute an insert and collect all returned rows, with [`Self::insert`] bookkeeping.
    /// Supply `RETURNING` explicitly on a backend that supports it.
    ///
    /// # Errors
    /// Returns acquisition, binding or SQL execution errors.
    pub async fn insert_returning_all(self) -> Result<Vec<AnyRow>> {
        dispatch!(self, AnyQuery, query => query.insert_returning_all().await.map(|rows| rows.into_iter().map(Into::into).collect()), error => Err(error))
    }

    /// Execute an insert and map its first returned row, or `None`.
    /// Mapping happens after execution. Use a transaction to roll back on mapping failure.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db;
    /// #[derive(db::FromRow)]
    /// struct User { id: i64, name: String }
    /// let name = "Taylor";
    /// let user = db::query!("INSERT INTO users (name) VALUES ({name}) RETURNING id, name")
    ///     .insert_returning_as::<User>().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Returns execution or row-mapping errors. The backend must support `RETURNING`.
    pub async fn insert_returning_as<T: FromRow>(self) -> Result<Option<T>> {
        self.insert_returning().await?.as_ref().map(T::from_row).transpose()
    }

    /// Execute an insert and map every returned row. See [`Self::insert_returning_as`].
    ///
    /// # Errors
    /// Returns execution errors or the first mapping error, after the write executes.
    pub async fn insert_returning_all_as<T: FromRow>(self) -> Result<Vec<T>> {
        self.insert_returning_all().await?.iter().map(T::from_row).collect()
    }

    /// Execute an update on the writer and return its first row, or `None`.
    /// Supply `RETURNING` explicitly. Only a positive native affected-row count marks the scope modified.
    /// The method consumes all results before returning and discards additional rows.
    ///
    /// # Errors
    /// Returns acquisition, binding or SQL execution errors, including unsupported syntax.
    pub async fn update_returning(self) -> Result<Option<AnyRow>> {
        dispatch!(self, AnyQuery, query => query.update_returning().await.map(|row| row.map(Into::into)), error => Err(error))
    }

    /// Execute an update and collect every returned row. See [`Self::update_returning`].
    ///
    /// # Errors
    /// Returns acquisition, binding or SQL execution errors.
    pub async fn update_returning_all(self) -> Result<Vec<AnyRow>> {
        dispatch!(self, AnyQuery, query => query.update_returning_all().await.map(|rows| rows.into_iter().map(Into::into).collect()), error => Err(error))
    }

    /// Execute an update and map its first returned row, or `None`.
    /// See [`Self::insert_returning_as`] for mapping and [`Self::update_returning`] for bookkeeping.
    ///
    /// # Errors
    /// Returns execution or mapping errors. A mapping failure does not undo the write.
    pub async fn update_returning_as<T: FromRow>(self) -> Result<Option<T>> {
        self.update_returning().await?.as_ref().map(T::from_row).transpose()
    }

    /// Execute an update and map every returned row. See [`Self::update_returning_as`].
    ///
    /// # Errors
    /// Returns execution errors or the first mapping error, after the write executes.
    pub async fn update_returning_all_as<T: FromRow>(self) -> Result<Vec<T>> {
        self.update_returning_all().await?.iter().map(T::from_row).collect()
    }

    /// Execute a delete and return its first row, with [`Self::update_returning`] bookkeeping.
    ///
    /// # Errors
    /// Returns acquisition, binding or SQL execution errors, including unsupported syntax.
    pub async fn delete_returning(self) -> Result<Option<AnyRow>> {
        dispatch!(self, AnyQuery, query => query.delete_returning().await.map(|row| row.map(Into::into)), error => Err(error))
    }

    /// Execute a delete and collect every returned row, with [`Self::update_returning`] bookkeeping.
    ///
    /// # Errors
    /// Returns acquisition, binding or SQL execution errors.
    pub async fn delete_returning_all(self) -> Result<Vec<AnyRow>> {
        dispatch!(self, AnyQuery, query => query.delete_returning_all().await.map(|rows| rows.into_iter().map(Into::into).collect()), error => Err(error))
    }

    /// Execute a delete and map its first returned row, or `None`.
    /// See [`Self::insert_returning_as`] for mapping and [`Self::update_returning`] for bookkeeping.
    ///
    /// # Errors
    /// Returns execution or mapping errors. A mapping failure does not undo the write.
    pub async fn delete_returning_as<T: FromRow>(self) -> Result<Option<T>> {
        self.delete_returning().await?.as_ref().map(T::from_row).transpose()
    }

    /// Execute a delete and map every returned row. See [`Self::delete_returning_as`].
    ///
    /// # Errors
    /// Returns execution errors or the first mapping error, after the write executes.
    pub async fn delete_returning_all_as<T: FromRow>(self) -> Result<Vec<T>> {
        self.delete_returning_all().await?.iter().map(T::from_row).collect()
    }

    /// Execute an insert on the writer and return its first generated integer ID.
    /// PostgreSQL and SQLite require `RETURNING` with one integer column. MySQL uses native
    /// auto-increment metadata without `RETURNING`. This method does not rewrite SQL.
    /// `None` means no returned row or no MySQL generated ID. Use [`Self::insert_returning`]
    /// for UUIDs, other key types or multiple columns. Modification bookkeeping matches [`Self::insert`].
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let name = "Taylor";
    /// let id = laravel::db::query!("INSERT INTO users (name) VALUES ({name}) RETURNING id")
    ///     .insert_returning_id().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails on execution or decoding errors, multiple returned columns, or MySQL IDs above `i64::MAX`.
    pub async fn insert_returning_id(self) -> Result<Option<i64>> {
        dispatch!(self, AnyQuery, query => query.insert_returning_id().await, error => Err(error))
    }

    /// Execute an update on the writer. A positive affected-row count marks the scope modified.
    ///
    /// # Errors
    /// Fails on acquisition, binding or execution errors.
    pub async fn update(self) -> Result<u64> {
        dispatch!(self, AnyQuery, query => query.update().await, error => Err(error))
    }

    /// Execute a delete with affected-row-style modification bookkeeping.
    ///
    /// # Errors
    /// Fails on acquisition, binding or execution errors.
    pub async fn delete(self) -> Result<u64> {
        dispatch!(self, AnyQuery, query => query.delete().await, error => Err(error))
    }

    /// Execute unbound SQL on the writer, including batches where supported by the driver.
    ///
    /// # Errors
    /// Rejects bindings and returns acquisition or execution errors.
    pub async fn unprepared(self) -> Result<AnyQueryResult> {
        dispatch!(self, AnyQuery, query => query.unprepared().await.map(Into::into), error => Err(error))
    }

    /// Collect prepared native result groups. Use `use_write_connection` for side effects. This read
    /// does not mark the scope modified.
    ///
    /// # Errors
    /// Fails on acquisition, binding or execution errors.
    pub async fn select_result_sets(self) -> Result<Vec<AnyResultSet>> {
        dispatch!(self, AnyQuery, query => query.select_result_sets().await.map(|sets| sets.into_iter().map(|set| AnyResultSet {
            rows: set.rows.into_iter().map(Into::into).collect(),
            result: set.result.into(),
        }).collect()), error => Err(error))
    }

    /// Collect unbound native batch results using the same read routing as `select_result_sets`.
    ///
    /// # Errors
    /// Rejects bindings and returns acquisition or execution errors.
    pub async fn unprepared_result_sets(self) -> Result<Vec<AnyResultSet>> {
        dispatch!(self, AnyQuery, query => query.unprepared_result_sets().await.map(|sets| sets.into_iter().map(|set| AnyResultSet {
            rows: set.rows.into_iter().map(Into::into).collect(),
            result: set.result.into(),
        }).collect()), error => Err(error))
    }

    /// Stream native-backed rows. The stream keeps the managed cursor's connection and context.
    pub fn cursor(self) -> BoxStream<'c, Result<AnyRow>> {
        dispatch!(self, AnyQuery, query => query.cursor().map_ok(AnyRow::from).boxed(), error => futures_util::stream::once(async move { Err(error) }).boxed())
    }

    /// Stream mapped rows. The stream keeps the managed cursor's connection and context.
    /// The stream ends after its first query or decoding error.
    /// See [`Self::select_as`] for a derived mapping example.
    pub fn cursor_as<T: FromRow + Send + 'c>(self) -> BoxStream<'c, Result<T>> {
        let mut cursor = self.cursor();
        Box::pin(async_stream::try_stream! {
            while let Some(row) = cursor.try_next().await? {
                yield T::from_row(&row)?;
            }
        })
    }

    /// Await a callback sequentially for each streamed row. Stop on the first query or callback error.
    ///
    /// # Errors
    /// Returns query, decoding or callback errors. The query holds its connection while callbacks await.
    pub async fn each<F, Fut>(self, mut callback: F) -> Result<()>
    where
        F: FnMut(AnyRow) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        let mut cursor = self.cursor();
        while let Some(row) = cursor.try_next().await? {
            callback(row).await?;
        }

        Ok(())
    }
}

/// Native completion metadata behind a driver-neutral interface.
#[derive(Debug)]
#[non_exhaustive]
pub enum AnyQueryResult {
    /// PostgreSQL completion metadata.
    #[cfg(feature = "database-postgres")]
    Postgres(sqlx::postgres::PgQueryResult),
    /// MySQL completion metadata.
    #[cfg(feature = "database-mysql")]
    MySql(sqlx::mysql::MySqlQueryResult),
    /// SQLite completion metadata.
    #[cfg(feature = "database-sqlite")]
    Sqlite(sqlx::sqlite::SqliteQueryResult),
}

native_from!(
    AnyQueryResult,
    sqlx::postgres::PgQueryResult,
    sqlx::mysql::MySqlQueryResult,
    sqlx::sqlite::SqliteQueryResult
);

impl AnyQueryResult {
    /// The driver's affected-row count.
    #[must_use]
    pub fn rows_affected(&self) -> u64 {
        dispatch!(self, AnyQueryResult, result => result.rows_affected())
    }

    /// The native last-insert ID when available. Use it on insert results, not unrelated statements.
    /// PostgreSQL returns `None`, so use `RETURNING`. SQLite keeps its native last-insert-rowid semantics.
    ///
    /// # Errors
    /// Rejects a MySQL unsigned ID above `i64::MAX`. The enum still holds the full native result.
    pub fn last_insert_id(&self) -> Result<Option<i64>> {
        match self {
            #[cfg(feature = "database-postgres")]
            Self::Postgres(result) => <sqlx::Postgres as super::super::Backend>::last_insert_id(result),
            #[cfg(feature = "database-mysql")]
            Self::MySql(result) => <sqlx::MySql as super::super::Backend>::last_insert_id(result),
            #[cfg(feature = "database-sqlite")]
            Self::Sqlite(result) => <sqlx::Sqlite as super::super::Backend>::last_insert_id(result),
        }
    }
}

/// A native result completion group, including empty and affected-only groups.
#[derive(Debug)]
#[non_exhaustive]
pub struct AnyResultSet {
    /// Native-backed rows preceding this completion.
    pub rows: Vec<AnyRow>,
    /// Native completion metadata.
    pub result: AnyQueryResult,
}
