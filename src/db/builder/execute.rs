//! Running queries: retrieval, aggregates, streaming, and writes.

use std::panic::Location;
use std::sync::Arc;

use futures_util::TryStreamExt as _;
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;

use super::compile::{Conflict, Returning, Sql, Statement, compile};
use super::expr::{
    Aggregate, Direction, Expr, ExprKind, IntoColumn, IntoExpr, Order, Selection, Source, SourceKind, Values, col,
};
use super::{Builder, Select};
use crate::Result;
use crate::db::sqlx::AssertSqlSafe;
use crate::db::{AnyConnection, AnyQuery, AnyRow, Decode, Driver, FromRow, RowReader, read};
use crate::pagination::{CursorPaginator, Paginate, Paginator, SimplePaginator};

/// The error when no row matched a query that needed one, such as [`Builder::sole`]. It responds
/// with a 404.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, crate::exceptions::Status)]
#[error("No query results.")]
#[status(404)]
pub struct RecordNotFound;

/// The error when several rows matched a query that needed exactly one, such as [`Builder::sole`].
/// It responds with a 500.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, crate::exceptions::Status)]
#[error("several records match the query")]
#[status(500)]
pub struct MultipleRecordsFound;

/// A query's connection and the application's call site, captured before the first `.await`.
struct Execution {
    connection: AnyConnection,
    location: &'static Location<'static>,
    use_write_connection: bool,
}

impl Execution {
    fn query(&self, statement: Statement<'_>) -> AnyQuery<'static> {
        let sql = match compile(self.connection.driver(), statement) {
            Ok(sql) => sql,
            Err(error) => return AnyQuery::Failed(error.at(self.location)),
        };
        let mut query = self.connection.query(AssertSqlSafe(sql.text)).at(self.location);
        for value in sql.bindings {
            query = query.bind(value);
        }
        if self.use_write_connection {
            query = query.use_write_connection();
        }

        query
    }
}

impl Builder {
    /// Run the query and map every row with [`FromRow`].
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, col};
    ///
    /// #[derive(db::FromRow)]
    /// struct User { id: i64, name: String }
    ///
    /// let users: Vec<User> = db::table("users").filter(col("active").eq(true)).get().await?;
    /// let names: Vec<String> = db::table("users").select(["name"]).get().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn get<T: FromRow>(&self) -> impl Future<Output = Result<Vec<T>>> + use<T> {
        let query = self.prepare(Statement::Select(&self.select));
        async move { query.select_as::<T>().await }
    }

    /// Count the matching rows, then fetch the requested page of `per_page` rows, mapped with
    /// [`FromRow`]. The page comes from the current request's `page` query parameter, and a page
    /// size of 0 is 1. When nothing matches, it runs only the count. Order the query, so each row
    /// appears on one page.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, col};
    ///
    /// #[derive(db::FromRow, serde::Serialize)]
    /// struct User { id: i64, name: String }
    ///
    /// let users = db::table("users").filter(col("active").eq(true)).order_by("name").paginate::<User>(15).await?;
    /// let admins = db::table("users").order_by("name").paginate::<User>(15).page_name("admins").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn paginate<T: FromRow + Send + 'static>(&self, per_page: u64) -> Paginate<Paginator<T>> {
        let query = self.clone().called_at(self.call_site());
        crate::pagination::paginate(query, per_page, |page| Box::pin(page.get::<T>()))
    }

    /// Fetch the requested page of `per_page` rows, mapped with [`FromRow`], without counting every
    /// matching row. It fetches one row more than the page holds, to learn whether another page
    /// follows. The page comes from the request as for [`Self::paginate`].
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn simple_paginate<T: FromRow + Send + 'static>(&self, per_page: u64) -> Paginate<SimplePaginator<T>> {
        let query = self.clone().called_at(self.call_site());
        crate::pagination::simple_paginate(query, per_page, |page| Box::pin(page.get::<T>()))
    }

    /// Fetch the page of `per_page` rows after the current request's `cursor` query parameter,
    /// mapped with [`FromRow`]. A page's cursor holds the ordered columns' values of its last row,
    /// so the next page starts after that row without counting or skipping rows. Rows inserted
    /// while a reader pages through the results don't shift the pages.
    ///
    /// Order the query by columns that together hold a different value for each row and can't be
    /// NULL, such as `created_at` and then `id`, and select those columns. An ordered column may be
    /// a select alias. A missing cursor, and text that isn't a cursor of this ordering, is the
    /// first page.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, col};
    ///
    /// #[derive(db::FromRow, serde::Serialize)]
    /// struct Post { id: i64, title: String }
    ///
    /// let posts = db::table("posts").order_by(col("id").desc()).cursor_paginate::<Post>(15).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the query has no `order_by`, orders by an expression that isn't a column or an
    /// alias, doesn't select an ordered column, or has a `union`, and when a fetched row holds NULL
    /// in an ordered column. Also fails when the connection can't be resolved, or on query or
    /// mapping errors.
    #[track_caller]
    pub fn cursor_paginate<T: FromRow + Send + 'static>(&self, per_page: u64) -> Paginate<CursorPaginator<T>> {
        let query = self.clone().called_at(self.call_site());
        let connection = self.connection_name();
        crate::pagination::cursor_paginate(
            query,
            per_page,
            |page| Box::pin(page.into_query().select()),
            move |rows| Box::pin(async move { rows.iter().map(|row| read(row, connection.as_ref())).collect() }),
        )
    }

    /// Run the query and return the first row, or `None` when no row matches.
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn first<T: FromRow>(&self) -> impl Future<Output = Result<Option<T>>> + use<T> {
        let query = self.prepare(Statement::Select(&self.limited(1)));
        async move { query.select_one_as::<T>().await }
    }

    /// Run the query and return the row whose `id` column equals `id`, or `None`.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// # use laravel::db;
    /// # #[derive(db::FromRow)] struct User { id: i64 }
    /// let user: Option<User> = db::table("users").find(42).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn find<T: FromRow + Send + 'static>(&self, id: impl IntoExpr) -> BoxFuture<'static, Result<Option<T>>> {
        // A filter applies to a union's first query only...
        let query = if self.select.unions.is_empty() {
            let mut query = self.limited(1);
            query.filter.push(col("id").eq(id));
            self.prepare(Statement::Select(&query))
        } else {
            self.failed("`find` can't filter a `union`; filter each query".into())
        };
        Box::pin(async move { query.select_one_as::<T>().await })
    }

    /// Run the query and return the only matching row.
    ///
    /// # Errors
    /// Fails with [`RecordNotFound`], a 404, when no row matches, and with [`MultipleRecordsFound`], a
    /// 500, when several rows match. Match them with `error.is::<db::RecordNotFound>()`.
    /// Also fails when the connection can't be resolved, or on query or mapping errors.
    #[track_caller]
    pub fn sole<T: FromRow>(&self) -> impl Future<Output = Result<T>> + use<T> {
        let location = Location::caller();
        let query = self.prepare(Statement::Select(&self.limited(2)));
        async move {
            let mut rows = query.select_as::<T>().await?;
            match (rows.pop(), rows.is_empty()) {
                (Some(row), true) => Ok(row),
                (None, _) => Err(crate::Error::from(RecordNotFound).at(location)),
                (Some(_), false) => Err(crate::Error::from(MultipleRecordsFound).at(location)),
            }
        }
    }

    /// Run the query and return one column of the first row, or `None` when no row matches or the
    /// value is NULL. When the query's select returns the column, such as an alias, the query keeps
    /// its select.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, col};
    ///
    /// let email: Option<String> = db::table("users").filter(col("name").eq("Taylor")).value("email").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or decoding errors.
    #[track_caller]
    pub fn value<T: Decode + Send + 'static>(&self, column: impl IntoColumn) -> BoxFuture<'static, Result<Option<T>>> {
        let values = self.clone().limit(1).pluck::<Option<T>>(column);
        Box::pin(async move { Ok(values.await?.into_iter().next().flatten()) })
    }

    /// Run the query and return one column of every row. Use `Option<T>` when the column can be
    /// NULL. When the query's select returns the column, such as an alias, the query keeps its
    /// select.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, col};
    ///
    /// let titles: Vec<String> = db::table("posts").filter(col("featured").eq(true)).pluck("title").await?;
    /// let loud: Vec<String> = db::table("posts").select([db::raw!("upper(title)").alias("loud")]).pluck("loud").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or decoding errors.
    #[track_caller]
    pub fn pluck<T: Decode + Send + 'static>(&self, column: impl IntoColumn) -> BoxFuture<'static, Result<Vec<T>>> {
        let column = Selection::from(column.into_column());
        if let Some(name) = self.selected_name(&column) {
            let location = Location::caller();
            let query = self.prepare(Statement::Select(&self.select));
            return Box::pin(async move {
                let rows = query.select().await?;
                rows.iter()
                    .map(|row| row.try_get::<T>(name.as_str()).map_err(|error| error.at(location)))
                    .collect()
            });
        }
        // A union's other queries keep their own columns, so it can't replace them...
        let query = if self.select.unions.is_empty() {
            let mut query = self.select.clone();
            query.columns = vec![column];
            self.prepare(Statement::Select(&query))
        } else {
            self.failed("`pluck` can't select one column of a `union`; select it in each query".into())
        };
        Box::pin(async move { query.select_as::<T>().await })
    }
}

impl<M> Builder<M> {
    /// Return whether any row matches.
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query errors.
    #[track_caller]
    pub fn exists(&self) -> impl Future<Output = Result<bool>> + use<M> {
        let mut query = self.select.clone();
        query.order_by.clear();
        let query = self.prepare(Statement::Exists(&query));
        async move { Ok(query.scalar::<bool>().await?.unwrap_or(false)) }
    }

    /// Return the number of matching rows. With `distinct`, grouping, unions, a limit, or an offset, it
    /// counts the rows the query returns.
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query errors.
    #[track_caller]
    pub fn count(&self) -> impl Future<Output = Result<u64>> + use<M> {
        let query = self.prepare(Statement::Select(&self.aggregate(Aggregate::Count, col("*"))));
        async move { Ok(query.scalar::<u64>().await?.unwrap_or(0)) }
    }

    /// Return the smallest value of a column, or `None` when no row matches.
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or decoding errors.
    #[track_caller]
    pub fn min<T: Decode + Send + 'static>(&self, column: impl IntoColumn) -> BoxFuture<'static, Result<Option<T>>> {
        self.aggregate_value(Aggregate::Min, column.into_column())
    }

    /// Return the largest value of a column, or `None` when no row matches.
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or decoding errors.
    #[track_caller]
    pub fn max<T: Decode + Send + 'static>(&self, column: impl IntoColumn) -> BoxFuture<'static, Result<Option<T>>> {
        self.aggregate_value(Aggregate::Max, column.into_column())
    }

    /// Return the sum of a column, or `None` when no row matches. A sum of integers decodes into `i64` or
    /// [`Decimal`](crate::numeric::Decimal) on every driver, though PostgreSQL and MySQL return it
    /// as a decimal.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::{db::{self, col}, numeric::Decimal};
    ///
    /// let revenue: Option<Decimal> = db::table("orders").filter(col("status").eq("paid")).sum("total").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query or decoding errors.
    #[track_caller]
    pub fn sum<T: Decode + Send + 'static>(&self, column: impl IntoColumn) -> BoxFuture<'static, Result<Option<T>>> {
        self.aggregate_value(Aggregate::Sum, column.into_column())
    }

    /// Return the average of a column as a float, or `None` when no row matches.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let rating: Option<f64> = laravel::db::table("reviews").avg("stars").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the connection can't be resolved, or on query errors.
    #[track_caller]
    pub fn avg(&self, column: impl IntoColumn) -> BoxFuture<'static, Result<Option<f64>>> {
        self.aggregate_value(Aggregate::Avg, column.into_column())
    }

    #[track_caller]
    fn aggregate_value<T: Decode + Send + 'static>(
        &self,
        aggregate: Aggregate,
        expr: Expr,
    ) -> BoxFuture<'static, Result<Option<T>>> {
        let query = if self.select.group_by.is_empty() {
            self.prepare(Statement::Select(&self.aggregate(aggregate, expr)))
        } else {
            self.failed(format!(
                "`{}` can't aggregate a grouped query; select the aggregate and `get` each group instead",
                aggregate.name()
            ))
        };
        Box::pin(async move { Ok(query.scalar::<Option<T>>().await?.flatten()) })
    }

    /// The name to read `column` under when the query's own select returns it. Then `pluck` and
    /// `value` keep that select, so they can read an alias it defines.
    fn selected_name(&self, column: &Selection) -> Option<String> {
        let name = column.output_name()?;
        self.select
            .columns
            .iter()
            .any(|selection| selection.output_name() == Some(name))
            .then(|| name.to_owned())
    }

    #[track_caller]
    fn failed(&self, message: String) -> AnyQuery<'static> {
        AnyQuery::Failed(crate::error::fail(message).at(Location::caller()))
    }
}

/// Methods that map rows into a type the caller names.
impl Builder {
    /// Stream mapped rows from one query, without loading them all.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db;
    /// use laravel::stream::TryStreamExt;
    ///
    /// let mut emails = db::table("users").select(["email"]).cursor::<String>();
    /// while let Some(email) = emails.try_next().await? {
    ///     println!("{email}");
    /// }
    /// # Ok(()) }
    /// ```
    #[track_caller]
    pub fn cursor<T: FromRow + Send + 'static>(&self) -> BoxStream<'static, Result<T>> {
        self.prepare(Statement::Select(&self.select)).cursor_as::<T>()
    }

    /// Stream pages of `size` rows, fetched with a limit and an offset. The query needs an
    /// `order_by`, so pages don't overlap. Each page is fetched when the stream is polled for it, so
    /// the loop body runs between queries. When the body changes the rows the query matches, use
    /// [`Self::chunk_by_id`] instead.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db;
    /// use laravel::stream::TryStreamExt;
    ///
    /// let mut total = 0;
    /// let mut pages = db::table("users").select(["email"]).order_by("id").chunk::<String>(100);
    /// while let Some(emails) = pages.try_next().await? {
    ///     total += emails.len();
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// The stream's first item is an error, without a query, when the query has no `order_by` or
    /// `size` is 0. The stream ends after the first query or mapping error.
    #[track_caller]
    pub fn chunk<T: FromRow + Send + 'static>(&self, size: u64) -> BoxStream<'static, Result<Vec<T>>> {
        let execution = self.execution();
        let query = self.select.clone();
        let location = Location::caller();
        Box::pin(async_stream::try_stream! {
            let execution = execution?;
            if query.order_by.is_empty() {
                Err(crate::error::fail("`chunk` needs an `order_by`, so pages don't overlap").at(location))?;
            }
            if size == 0 {
                Err(crate::error::fail("`chunk` needs a size of at least 1").at(location))?;
            }
            let mut offset = query.offset.unwrap_or(0);
            let mut remaining = query.limit;
            loop {
                let page_size = remaining.map_or(size, |remaining| remaining.min(size));
                if page_size == 0 {
                    break;
                }
                let mut page = query.clone();
                page.limit = Some(page_size);
                page.offset = Some(offset);
                let rows = execution.query(Statement::Select(&page)).select_as::<T>().await?;
                let complete = rows.len() as u64 == page_size;
                if !rows.is_empty() {
                    yield rows;
                }
                if !complete {
                    break;
                }
                offset += page_size;
                remaining = remaining.map(|remaining| remaining - page_size);
            }
        })
    }

    /// Stream pages of `size` rows ordered by an integer key column, each starting after the last
    /// key of the previous page. Pages stay correct when the loop body updates or deletes rows.
    /// Pass the column name for ascending keys, or `col("id").desc()` for descending ones. The
    /// selected columns must include the key, and this replaces the query's ordering.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, col, values};
    /// use laravel::stream::TryStreamExt;
    ///
    /// #[derive(db::FromRow)]
    /// struct User { id: i64 }
    ///
    /// let mut pages = db::table("users").filter(col("active").eq(false)).chunk_by_id::<User>(100, "id");
    /// while let Some(users) = pages.try_next().await? {
    ///     let ids: Vec<i64> = users.iter().map(|user| user.id).collect();
    ///     db::table("users").filter(col("id").is_in(&ids)).update(values! { archived: true }).await?;
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// The stream's first item is an error, without a query, when `size` is 0 or the key isn't a
    /// column name. The stream ends after the first query, key decoding, or mapping error.
    #[track_caller]
    pub fn chunk_by_id<T: FromRow + Send + 'static>(
        &self,
        size: u64,
        key: impl Into<Order>,
    ) -> BoxStream<'static, Result<Vec<T>>> {
        let execution = self.execution();
        let Order {
            expr: column,
            direction,
            ..
        } = key.into();
        let mut query = self.select.clone();
        query.order_by = vec![column.clone().order(direction)];
        let mut remaining = query.limit;
        let mut offset = query.offset.take();
        // The key comes back under its column's name, without a table...
        let key = match &column.0 {
            ExprKind::Column(column) => column.named().map(str::to_owned),
            _ => None,
        };
        let location = Location::caller();
        Box::pin(async_stream::try_stream! {
            let execution = execution?;
            let connection: Arc<str> = execution.connection.name().into();
            if size == 0 {
                Err(crate::error::fail("`chunk_by_id` needs a size of at least 1").at(location))?;
            }
            if !query.unions.is_empty() {
                Err(crate::error::fail("`chunk_by_id` can't filter a `union`; filter each query").at(location))?;
            }
            let Some(key) = key else {
                Err(crate::error::fail("the `chunk_by_id` key must be a column name, such as `\"id\"`").at(location))?;
                return;
            };
            let mut after: Option<i64> = None;
            loop {
                let page_size = remaining.map_or(size, |remaining| remaining.min(size));
                if page_size == 0 {
                    break;
                }
                let mut page = query.clone();
                page.limit = Some(page_size);
                // The query's offset skips rows before the first page only...
                page.offset = offset.take();
                if let Some(after) = after {
                    page.filter.push(match direction {
                        Direction::Asc => column.clone().gt(after),
                        Direction::Desc => column.clone().lt(after),
                    });
                }
                let rows: Vec<AnyRow> = execution.query(Statement::Select(&page)).select().await?;
                let complete = rows.len() as u64 == page_size;
                remaining = remaining.map(|remaining| remaining - rows.len() as u64);
                let Some(last) = rows.last() else { break };
                after = Some(last.try_get::<i64>(key.as_str()).map_err(|error| error.at(location))?);
                let rows = rows
                    .iter()
                    .map(|row| read(row, Some(&connection)).map_err(|error| error.at(location)))
                    .collect::<Result<Vec<_>>>()?;
                yield rows;
                if !complete {
                    break;
                }
            }
        })
    }

    /// Stream rows one at a time, fetched in pages of `size` like [`Self::chunk_by_id`], with the
    /// same key rules: a column name for ascending keys, or `col("id").desc()` for descending ones.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, col};
    /// use laravel::stream::TryStreamExt;
    ///
    /// #[derive(db::FromRow)]
    /// struct User { id: i64, email: String }
    ///
    /// let mut newest_first = db::table("users").lazy_by_id::<User>(500, col("id").desc());
    /// while let Some(user) = newest_first.try_next().await? {
    ///     println!("{}", user.email);
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails as [`Self::chunk_by_id`] does.
    #[track_caller]
    pub fn lazy_by_id<T: FromRow + Send + 'static>(
        &self,
        size: u64,
        key: impl Into<Order>,
    ) -> BoxStream<'static, Result<T>> {
        let mut pages = self.chunk_by_id::<T>(size, key);
        Box::pin(async_stream::try_stream! {
            while let Some(page) = pages.try_next().await? {
                for row in page {
                    yield row;
                }
            }
        })
    }
}

/// Writes of plain rows, which only `db::table` queries take. A model writes rows with its own
/// typed functions, such as `Post::insert` and `Post::upsert`.
impl Builder {
    /// Insert one row, or several rows from an array or a `Vec`, and return the number of rows
    /// inserted. Inserting no rows runs no query.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, values};
    ///
    /// db::table("users").insert([
    ///     values! { name: "Taylor", votes: 0 },
    ///     values! { name: "Abigail", votes: 3 },
    /// ]).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when rows have different columns, or on query errors.
    #[track_caller]
    pub fn insert<R: IntoRows>(&self, rows: R) -> impl Future<Output = Result<u64>> + use<R> {
        self.insert_rows(&rows.into_rows(), Conflict::Fail)
    }

    /// Insert rows, skipping rows that would violate a unique index, and return the number of
    /// rows inserted.
    ///
    /// # Errors
    /// Fails when rows have different columns, or on query errors.
    #[track_caller]
    pub fn insert_or_ignore<R: IntoRows>(&self, rows: R) -> impl Future<Output = Result<u64>> + use<R> {
        self.insert_rows(&rows.into_rows(), Conflict::Ignore)
    }

    /// Insert rows, and update the rows that conflict on the `unique_by` columns instead.
    /// `updates` lists the columns to copy from the incoming row, or is a [`Values`] map that can
    /// use [`excluded`](crate::db::excluded) for the incoming value. Returns the driver's affected
    /// row count, which counts an updated row twice on MySQL.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, values};
    ///
    /// db::table("flights")
    ///     .upsert(
    ///         [
    ///             values! { departure: "Oakland", destination: "San Diego", price: 99 },
    ///             values! { departure: "Chicago", destination: "New York", price: 150 },
    ///         ],
    ///         ["departure", "destination"],
    ///         ["price"],
    ///     )
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// MySQL updates rows that conflict on any unique index, whatever `unique_by` says, and needs
    /// version 8.0.19 or later. PostgreSQL and SQLite need a unique index on exactly the `unique_by`
    /// columns.
    ///
    /// # Errors
    /// Fails when `unique_by` or `updates` is empty, when rows have different columns, or on query
    /// errors.
    #[track_caller]
    pub fn upsert<R, K, U>(&self, rows: R, unique_by: K, updates: U) -> impl Future<Output = Result<u64>> + use<R, K, U>
    where
        R: IntoRows,
        K: IntoIterator<Item: IntoColumn>,
        U: IntoUpdates,
    {
        let mut rows = rows.into_rows();
        let unique_by: Vec<Expr> = unique_by.into_iter().map(IntoColumn::into_column).collect();
        let mut updates = updates.into_updates();
        self.timestamps.inserting(&mut rows);
        self.timestamps.upserting(&mut updates);
        self.insert_rows(
            &rows,
            Conflict::Update {
                unique_by: &unique_by,
                updates: &updates,
            },
        )
    }

    #[track_caller]
    fn insert_rows(&self, rows: &[Values], conflict: Conflict<'_>) -> impl Future<Output = Result<u64>> + use<> {
        let query = if rows.is_empty() {
            None
        } else {
            Some(self.prepare(Statement::Insert {
                table: &self.select.from,
                rows,
                conflict,
                returning: Returning::Nothing,
            }))
        };
        async move {
            match query {
                Some(query) => Ok(query.insert().await?.rows_affected()),
                None => Ok(0),
            }
        }
    }

    /// Insert the rows that `query` returns, and return the number of rows inserted. `columns`
    /// names the columns to fill, in the order `query` selects them. With no columns, the selected
    /// columns fill the table's columns in order. `query` runs on this query's connection.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, col};
    ///
    /// let inactive = db::table("users").select(["id", "email"]).filter(col("active").eq(false));
    /// let archived = db::table("archived_users").insert_using(["user_id", "email"], inactive).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when a column isn't a plain column name, or on query errors.
    #[track_caller]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "callers build the query inline, as for `union`"
    )]
    pub fn insert_using<K, N>(&self, columns: K, query: Builder<N>) -> impl Future<Output = Result<u64>> + use<K, N>
    where
        K: IntoIterator<Item: IntoColumn>,
    {
        let columns: Vec<Expr> = columns.into_iter().map(IntoColumn::into_column).collect();
        let query = self.prepare(Statement::InsertSelect {
            table: &self.select.from,
            columns: &columns,
            source: &query.select,
        });
        async move { Ok(query.insert().await?.rows_affected()) }
    }

    /// Insert one row and return the value of its integer key column, `column`. PostgreSQL and
    /// SQLite return it with `returning`, and MySQL and MariaDB report the row's auto-increment
    /// value.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, values};
    ///
    /// let id = db::table("users").insert_get_id(values! { name: "Taylor", email: "taylor@example.com" }, "id").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the insert returns no key, or on query errors.
    #[track_caller]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "callers pass `values!` without a reference"
    )]
    pub fn insert_get_id(&self, row: Values, column: &str) -> impl Future<Output = Result<i64>> + use<> {
        let location = Location::caller();
        let query = self.prepare(Statement::Insert {
            table: &self.select.from,
            rows: std::slice::from_ref(&row),
            conflict: Conflict::Fail,
            returning: Returning::Id(column),
        });
        let missing = format!("the insert didn't return `{column}`");
        async move {
            query
                .insert_returning_id()
                .await?
                .ok_or_else(|| crate::error::fail(missing).at(location))
        }
    }

    /// Update the rows that match `attributes` with `values`, or insert `attributes` and `values`
    /// together as a new row when none match. This checks, then writes, so concurrent callers can
    /// both insert. Use [`Self::upsert`] for an atomic write.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, values};
    ///
    /// db::table("users")
    ///     .update_or_insert(values! { email: "taylor@example.com" }, values! { name: "Taylor" })
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails like [`Self::update`] and [`Self::insert`].
    #[track_caller]
    pub fn update_or_insert(&self, attributes: Values, values: Values) -> impl Future<Output = Result<()>> + use<> {
        let execution = self.execution();
        let mut matching = self.select.clone();
        matching.filter.extend(attributes.conditions());
        let mut row = attributes;
        row.merge(&values);
        async move {
            let execution = execution?;
            let exists = execution
                .query(Statement::Exists(&matching))
                .use_write_connection()
                .scalar::<bool>()
                .await?
                .unwrap_or(false);
            if !exists {
                let rows = [row];
                let insert = Statement::Insert {
                    table: &matching.from,
                    rows: &rows,
                    conflict: Conflict::Fail,
                    returning: Returning::Nothing,
                };
                execution.query(insert).insert().await?;
            } else if !values.0.is_empty() {
                let update = Statement::Update {
                    query: &matching,
                    values: &values,
                };
                execution.query(update).update().await?;
            }

            Ok(())
        }
    }
}

impl<M> Builder<M> {
    /// Insert one row and return it as the database stored it, with its defaults and generated key.
    /// Only a driver that [returns inserted rows](Driver::returns_inserted_rows) can.
    #[track_caller]
    pub(crate) fn insert_returning(&self, row: &Values) -> impl Future<Output = Result<(AnyRow, RowReader)>> + use<M> {
        let location = Location::caller();
        let query = self.prepare(Statement::Insert {
            table: &self.select.from,
            rows: std::slice::from_ref(row),
            conflict: Conflict::Fail,
            returning: Returning::Row,
        });
        let reader = query.row_reader();
        async move {
            let row = query
                .insert_returning()
                .await?
                .ok_or_else(|| crate::error::fail("the insert returned no row").at(location))?;
            Ok((row, reader))
        }
    }

    /// Run the query and return every row, with what maps them.
    #[track_caller]
    pub(crate) fn rows(&self) -> impl Future<Output = Result<(Vec<AnyRow>, RowReader)>> + use<M> {
        let query = self.prepare(Statement::Select(&self.select));
        let reader = query.row_reader();
        async move { Ok((query.select().await?, reader)) }
    }

    /// Run the query and return its first row, with what maps it.
    #[track_caller]
    pub(crate) fn first_row(&self) -> impl Future<Output = Result<Option<(AnyRow, RowReader)>>> + use<M> {
        let query = self.prepare(Statement::Select(&self.limited(1)));
        let reader = query.row_reader();
        async move { Ok(query.select_one().await?.map(|row| (row, reader))) }
    }

    /// Update matching rows with `values`, and a model query's `updated_at` unless `values` sets
    /// it, and return how many changed.
    #[track_caller]
    pub(crate) fn update_rows(&self, mut values: Values) -> impl Future<Output = Result<u64>> + use<M> {
        self.timestamps.updating(&mut values);
        let query = self.prepare(Statement::Update {
            query: &self.select,
            values: &values,
        });
        async move { query.update().await }
    }

    /// Delete matching rows and return how many were deleted.
    #[track_caller]
    pub(crate) fn delete_rows(&self) -> impl Future<Output = Result<u64>> + use<M> {
        let query = self.prepare(Statement::Delete(&self.select));
        async move { query.delete().await }
    }

    /// Delete every row of the table and reset its auto-increment counter. On PostgreSQL this
    /// also truncates tables with foreign keys to it.
    ///
    /// # Errors
    /// Fails when the query's source isn't a table, or on query errors.
    #[track_caller]
    pub fn truncate(&self) -> impl Future<Output = Result<()>> + use<M> {
        let execution = self.execution();
        let query = self.select.clone();
        async move {
            let execution = execution?;
            execution.query(Statement::Truncate(&query.from)).statement().await?;
            if execution.connection.driver() == Driver::Sqlite
                && let SourceKind::Table { name, .. } = &query.from.0
            {
                let schemas = execution
                    .connection
                    .query(concat!(
                        "select 'main' from sqlite_master where name = 'sqlite_sequence' ",
                        "union all select 'temp' from sqlite_temp_master where name = 'sqlite_sequence'",
                    ))
                    .at(execution.location)
                    .select_as::<String>()
                    .await?;
                for schema in schemas {
                    let sql = match schema.as_str() {
                        "temp" => "delete from temp.sqlite_sequence where name = ?",
                        _ => "delete from main.sqlite_sequence where name = ?",
                    };
                    execution
                        .connection
                        .query(sql)
                        .at(execution.location)
                        .bind(name.name.as_str())
                        .delete()
                        .await?;
                }
            }

            Ok(())
        }
    }

    /// Return the SQL and bindings this query runs as a select on its connection, for debugging and
    /// tests.
    ///
    /// ```
    /// # #[cfg(feature = "database-sqlite")]
    /// # fn example() -> laravel::Result<()> {
    /// use laravel::config::database::{ConnectionConfig, Database};
    /// use laravel::db::{DatabaseManager, Value, col};
    ///
    /// let connection = DatabaseManager::new(&Database::default(), "/tmp").connect(ConnectionConfig::new("sqlite::memory:"))?;
    /// let sql = connection.table("users").filter(col("votes").gt(100)).to_sql()?;
    /// assert_eq!(sql.text(), "select * from `users` where `votes` > ?");
    /// let votes: Value = 100.into();
    /// assert_eq!(sql.bindings(), [votes]);
    /// # Ok(()) }
    /// # #[cfg(feature = "database-sqlite")]
    /// # example().unwrap();
    /// ```
    ///
    /// # Errors
    /// Fails when the connection can't be resolved or the query can't compile.
    #[track_caller]
    pub fn to_sql(&self) -> Result<Sql> {
        let location = Location::caller();
        let execution = self.execution()?;
        compile(execution.connection.driver(), Statement::Select(&self.select)).map_err(|error| error.at(location))
    }

    /// Return the compiled select as a raw query, for reading [`AnyRow`]s or setting [`AnyQuery`]
    /// options. When the connection can't be resolved or the query can't compile, the returned
    /// query returns that error when it runs.
    #[track_caller]
    pub fn into_query(self) -> AnyQuery<'static> {
        self.prepare(Statement::Select(&self.select))
    }

    /// The name of the connection the query runs on, when it resolves, for the models it reads.
    pub(crate) fn connection_name(&self) -> Option<Arc<str>> {
        self.on.connection().ok().map(|connection| connection.name().into())
    }

    /// Resolve the connection now, so the default connection and scoped overrides at the call site apply.
    #[track_caller]
    fn execution(&self) -> Result<Execution> {
        Ok(Execution {
            connection: self.on.connection()?,
            location: self.call_site(),
            use_write_connection: self.use_write_connection || self.select.lock.is_some(),
        })
    }

    /// Resolve, compile, and bind. A failure becomes a query that returns the error when it runs.
    #[track_caller]
    fn prepare(&self, statement: Statement<'_>) -> AnyQuery<'static> {
        match self.execution() {
            Ok(execution) => execution.query(statement),
            Err(error) => AnyQuery::Failed(error),
        }
    }

    fn limited(&self, limit: u64) -> Select {
        let mut query = self.select.clone();
        query.limit = Some(limit);
        query
    }

    /// Select one aggregate. Distinct rows, groups, unions, limits, and offsets change which rows
    /// the aggregate sees, so those queries become a derived table.
    fn aggregate(&self, aggregate: Aggregate, mut expr: Expr) -> Select {
        let query = &self.select;
        let derived = query.distinct
            || !query.group_by.is_empty()
            || !query.unions.is_empty()
            || query.limit.is_some()
            || query.offset.is_some();
        if derived {
            // The derived table's columns have no table, so `scores.points` is `points` there...
            match &mut expr.0 {
                ExprKind::Column(column) => column.qualifiers.clear(),
                ExprKind::Json(path) => path.column.qualifiers.clear(),
                _ => {}
            }
        }
        let selection = Expr(ExprKind::Aggregate(aggregate, Box::new(expr))).alias("aggregate");
        if derived {
            let mut inner = query.clone();
            // A model query returns its table's columns, so distinct rows are distinct models...
            if query.distinct
                && let Some(table) = self.model_table
            {
                inner.columns.insert(0, col(format!("{table}.*")).into());
            }
            if inner.columns.is_empty() {
                inner.columns = inner.group_by.iter().cloned().map(Selection::from).collect();
            }
            if inner.limit.is_none() && inner.offset.is_none() {
                inner.order_by.clear();
            }
            let mut outer = Select::new(Source(SourceKind::Subquery {
                query: Arc::new(inner),
                alias: "aggregate_table".into(),
            }));
            outer.columns = vec![selection];
            return outer;
        }
        let mut query = query.clone();
        query.columns = vec![selection];
        query.order_by.clear();
        query.lock = None;
        query
    }
}

/// One row or several, for [`Builder::insert`] and [`Builder::upsert`].
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be the rows of an insert",
    label = "expected one row or a list of rows",
    note = "pass `db::values! {{ .. }}` for one row, or an array or `Vec` of them for several"
)]
pub trait IntoRows {
    /// Return the rows to insert.
    fn into_rows(self) -> Vec<Values>;
}

impl IntoRows for Values {
    fn into_rows(self) -> Vec<Values> {
        vec![self]
    }
}

impl<const N: usize> IntoRows for [Values; N] {
    fn into_rows(self) -> Vec<Values> {
        self.into()
    }
}

impl IntoRows for Vec<Values> {
    fn into_rows(self) -> Vec<Values> {
        self
    }
}

/// What [`Builder::upsert`] sets on a conflicting row: column names, each copied from the incoming
/// row, or a [`Values`] map.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be the updates of an upsert",
    label = "expected column names or values",
    note = "pass names such as `[\"price\"]`, or `db::values! {{ .. }}` that can use `db::excluded(..)`"
)]
pub trait IntoUpdates {
    /// Return the values to set.
    fn into_updates(self) -> Values;
}

impl<const N: usize> IntoUpdates for [&str; N] {
    fn into_updates(self) -> Values {
        self.into_iter().collect::<Vec<_>>().into_updates()
    }
}

impl IntoUpdates for Vec<&str> {
    fn into_updates(self) -> Values {
        self.into_iter().fold(Values::new(), |values, column| {
            values.set(column, super::excluded(column))
        })
    }
}

impl IntoUpdates for Values {
    fn into_updates(self) -> Values {
        self
    }
}

/// Writes that name columns by string. A model query takes typed columns instead, through its own
/// `update`, `increment`, and `decrement`, and string-keyed values through `update_values`.
impl Builder {
    /// Update matching rows and return how many changed. Values are expressions, so
    /// `col("votes") + 1` increments, and a JSON path key sets one key of a JSON column.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, col, values};
    ///
    /// db::table("users")
    ///     .filter(col("id").eq(1))
    ///     .update(values! { votes: col("votes") + 1, "options->theme": "dark" })
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when `values` is empty, when the query has joins, a `having`, a union, an ordering, a
    /// limit, or an offset, or on query errors.
    #[track_caller]
    pub fn update(&self, values: Values) -> impl Future<Output = Result<u64>> + use<> {
        self.update_rows(values)
    }

    /// Add `amount` to a column of matching rows, and return how many changed.
    ///
    /// # Errors
    /// Fails like [`Self::update`].
    #[track_caller]
    pub fn increment<A: IntoExpr>(&self, column: &str, amount: A) -> impl Future<Output = Result<u64>> + use<A> {
        self.update(Values::new().set(column, col(column) + amount))
    }

    /// Subtract `amount` from a column of matching rows, and return how many changed.
    ///
    /// # Errors
    /// Fails like [`Self::update`].
    #[track_caller]
    pub fn decrement<A: IntoExpr>(&self, column: &str, amount: A) -> impl Future<Output = Result<u64>> + use<A> {
        self.update(Values::new().set(column, col(column) - amount))
    }

    /// Delete matching rows and return how many were deleted.
    ///
    /// # Errors
    /// Fails when the query has joins, a `having`, a union, an ordering, a limit, or an offset, or on
    /// query errors.
    #[track_caller]
    pub fn delete(&self) -> impl Future<Output = Result<u64>> + use<> {
        self.delete_rows()
    }
}
