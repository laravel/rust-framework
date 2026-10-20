//! The query builder: `db::table`, its inspectable state, and the operations that run it.

mod expr;
mod grammar;

use futures_util::stream::{self, BoxStream};
use futures_util::{StreamExt, TryStreamExt};

use crate::numeric::Decimal;
use crate::{Error, Result};

use super::sqlx::AssertSqlSafe;
use super::{AnyConnection, AnyQuery, AnyRow, AnyTransaction, Decode, Driver, FromRow, Value};

use self::expr::Node;
pub use self::expr::{Expr, InList, Operand, Order, col, exists};
use self::grammar::{Aggregate, Compiler, Insert};

/// The column that `lazy_by_id` and `chunk_by_id` page through.
const KEY: &str = "id";

/// Start a query on a table of the default connection, resolved when the query runs.
/// `"users as u"` aliases the table, and `"reporting.events"` qualifies it with a schema.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// use laravel::db::{self, col};
///
/// let users = db::table("users")
///     .filter(col("votes").gt(100))
///     .order_by(col("name").desc())
///     .limit(10)
///     .get()
///     .await?;
/// # Ok(()) }
/// ```
///
/// Subqueries can start from `db::table` anywhere, even inside a transaction, because they compile
/// into the query that contains them and never run on their own.
///
/// # Panics
/// Running or compiling the query panics outside an application context. Use
/// [`AnyConnection::table`] there.
pub fn table(table: impl Into<String>) -> Builder<'static> {
    Builder::new(Target::Default, table.into())
}

impl AnyConnection {
    /// Start a query on a table of this connection.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let events = laravel::db::named("reporting")?.table("events").count().await?;
    /// # Ok(()) }
    /// ```
    pub fn table(&self, table: impl Into<String>) -> Builder<'static> {
        Builder::new(Target::Connection(self.clone()), table.into())
    }
}

impl AnyTransaction<'_> {
    /// Start a query on a table, run through this transaction. The builder borrows the transaction
    /// until it runs or is dropped.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, col};
    ///
    /// db::connection()?.transaction(async |tx| {
    ///     tx.table("accounts").filter(col("id").eq(1)).decrement("balance", 25).await?;
    ///     tx.table("accounts").filter(col("id").eq(2)).increment("balance", 25).await?;
    ///     Ok(())
    /// }).await?;
    /// # Ok(()) }
    /// ```
    pub fn table(&mut self, table: impl Into<String>) -> Builder<'_> {
        Builder::new(Target::Transaction(self), table.into())
    }
}

/// Where a builder's queries run.
enum Target<'c> {
    Default,
    Connection(AnyConnection),
    Transaction(&'c mut (dyn Receiver + Send + 'c)),
}

/// A transaction that builders can borrow, whatever the lifetime of the connection it holds.
trait Receiver {
    fn driver(&self) -> Driver;
    fn prepare(&mut self, sql: String) -> AnyQuery<'_>;
}

impl Receiver for AnyTransaction<'_> {
    fn driver(&self) -> Driver {
        match self {
            #[cfg(feature = "database-postgres")]
            Self::Postgres(_) => Driver::Postgres,
            #[cfg(feature = "database-mysql")]
            Self::MySql(_) => Driver::MySql,
            #[cfg(feature = "database-sqlite")]
            Self::Sqlite(_) => Driver::Sqlite,
        }
    }

    fn prepare(&mut self, sql: String) -> AnyQuery<'_> {
        self.query(AssertSqlSafe(sql))
    }
}

impl<'c> Target<'c> {
    fn driver(&self) -> Result<Driver> {
        match self {
            Self::Default => Ok(super::connection()?.driver()),
            Self::Connection(connection) => Ok(connection.driver()),
            Self::Transaction(transaction) => Ok(transaction.driver()),
        }
    }

    /// Pin the default connection, so every query of a stream uses the same one.
    fn resolve(self) -> Result<Self> {
        match self {
            Self::Default => Ok(Self::Connection(super::connection()?)),
            target => Ok(target),
        }
    }

    fn query(&mut self, (sql, bindings): (String, Vec<Value<'static>>)) -> Result<AnyQuery<'_>> {
        let query = match self {
            Self::Default => super::connection()?.query(AssertSqlSafe(sql)),
            Self::Connection(connection) => connection.query(AssertSqlSafe(sql)),
            Self::Transaction(transaction) => transaction.prepare(sql),
        };

        Ok(bindings.into_iter().fold(query, AnyQuery::bind))
    }

    fn into_query(self, (sql, bindings): (String, Vec<Value<'static>>)) -> Result<AnyQuery<'c>> {
        let query = match self {
            Self::Default => super::connection()?.query(AssertSqlSafe(sql)),
            Self::Connection(connection) => connection.query(AssertSqlSafe(sql)),
            Self::Transaction(transaction) => transaction.prepare(sql),
        };

        Ok(bindings.into_iter().fold(query, AnyQuery::bind))
    }
}

/// A select query's clauses, kept as data so operations such as `count` and `lazy_by_id`
/// can rewrite them before compiling.
#[derive(Clone, Debug, Default)]
pub(super) struct Select {
    table: String,
    distinct: bool,
    columns: Vec<Expr>,
    joins: Vec<Join>,
    filters: Vec<Expr>,
    groups: Vec<Expr>,
    havings: Vec<Expr>,
    orders: Vec<Order>,
    limit: Option<u64>,
    offset: Option<u64>,
    unions: Vec<Union>,
    lock: Option<Lock>,
}

#[derive(Clone, Debug)]
struct Join {
    kind: JoinKind,
    source: JoinSource,
    on: Option<Expr>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum JoinKind {
    Inner,
    Left,
    Right,
    Cross,
}

#[derive(Clone, Debug)]
enum JoinSource {
    Table(String),
    Subquery(Box<Select>, String),
}

#[derive(Clone, Debug)]
struct Union {
    query: Select,
    all: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Lock {
    Update,
    Share,
}

/// A query on one table, built from chained clauses and run by an awaited operation.
///
/// Consecutive [`filter`](Self::filter) calls always combine with `and`; `or` exists only inside an
/// [`Expr`], so it's grouped by construction. Nothing runs until an operation such as
/// [`get`](Self::get) or [`update`](Self::update) is awaited. Reads use the connection's reader and
/// writes its writer, with the same routing, sticky reads and diagnostics as `db::query!`.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// use laravel::db::{self, col};
///
/// #[derive(db::FromRow)]
/// struct User { id: i64, name: String }
///
/// let users: Vec<User> = db::table("users")
///     .select(["id", "name"])
///     .filter(col("status").eq("active").or(col("name").eq("John")))
///     .get_as()
///     .await?;
///
/// db::table("users").insert([("email", "taylor@example.com")]).await?;
/// db::table("users").filter(col("votes").lt(10)).delete().await?;
/// # Ok(()) }
/// ```
#[must_use = "a query builder does nothing until an operation is awaited"]
pub struct Builder<'c> {
    target: Target<'c>,
    select: Select,
}

impl<'c> Builder<'c> {
    fn new(target: Target<'c>, table: String) -> Self {
        Self {
            target,
            select: Select {
                table,
                ..Select::default()
            },
        }
    }

    /// Select these columns instead of `*`, replacing earlier selections.
    /// Strings name columns, as in `"users.name as author"`; use `db::raw!` for computed columns.
    pub fn select<C: Into<Expr>>(mut self, columns: impl IntoIterator<Item = C>) -> Self {
        self.select.columns = columns.into_iter().map(Into::into).collect();
        self
    }

    /// Select these columns too, after any already selected.
    pub fn add_select<C: Into<Expr>>(mut self, columns: impl IntoIterator<Item = C>) -> Self {
        self.select.columns.extend(columns.into_iter().map(Into::into));
        self
    }

    /// Select a subquery's single value as a named column.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, col};
    ///
    /// let latest = db::table("posts")
    ///     .select(["created_at"])
    ///     .filter(col("posts.user_id").eq(col("users.id")))
    ///     .latest()
    ///     .limit(1);
    /// let users = db::table("users").add_select(["users.*"]).add_select_as(latest, "last_posted_at").get().await?;
    /// # Ok(()) }
    /// ```
    pub fn add_select_as(mut self, query: Builder<'_>, alias: impl Into<String>) -> Self {
        let subquery = Expr(Node::Subquery(Box::new(query.select)));
        self.select.columns.push(subquery.alias(alias));
        self
    }

    /// Return only distinct rows.
    pub fn distinct(mut self) -> Self {
        self.select.distinct = true;
        self
    }

    fn join_with(mut self, kind: JoinKind, source: JoinSource, on: Option<Expr>) -> Self {
        self.select.joins.push(Join { kind, source, on });
        self
    }

    /// Inner join a table on a condition. Combine conditions with `and` and `or`.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, col};
    ///
    /// let rows = db::table("users")
    ///     .join("contacts", col("users.id").eq(col("contacts.user_id")))
    ///     .select(["users.*", "contacts.phone"])
    ///     .get()
    ///     .await?;
    /// # Ok(()) }
    /// ```
    pub fn join(self, table: impl Into<String>, on: Expr) -> Self {
        self.join_with(JoinKind::Inner, JoinSource::Table(table.into()), Some(on))
    }

    /// Left join a table, keeping rows without a match.
    pub fn left_join(self, table: impl Into<String>, on: Expr) -> Self {
        self.join_with(JoinKind::Left, JoinSource::Table(table.into()), Some(on))
    }

    /// Right join a table, keeping its rows without a match.
    pub fn right_join(self, table: impl Into<String>, on: Expr) -> Self {
        self.join_with(JoinKind::Right, JoinSource::Table(table.into()), Some(on))
    }

    /// Cross join a table, pairing every row with every row of the table.
    pub fn cross_join(self, table: impl Into<String>) -> Self {
        self.join_with(JoinKind::Cross, JoinSource::Table(table.into()), None)
    }

    /// Inner join a subquery under an alias.
    pub fn join_sub(self, query: Builder<'_>, alias: impl Into<String>, on: Expr) -> Self {
        let source = JoinSource::Subquery(Box::new(query.select), alias.into());
        self.join_with(JoinKind::Inner, source, Some(on))
    }

    /// Keep rows matching a condition. Every filter must match.
    pub fn filter(mut self, condition: Expr) -> Self {
        self.select.filters.push(condition);
        self
    }

    /// Sort by a column or expression, after any earlier sorts.
    /// A column name sorts ascending; `col("name").desc()` reverses it.
    pub fn order_by(mut self, order: impl Into<Order>) -> Self {
        self.select.orders.push(order.into());
        self
    }

    /// Sort by `created_at`, newest first.
    pub fn latest(self) -> Self {
        self.order_by(col("created_at").desc())
    }

    /// Sort by `created_at`, oldest first.
    pub fn oldest(self) -> Self {
        self.order_by(col("created_at").asc())
    }

    /// Sort randomly.
    pub fn in_random_order(self) -> Self {
        self.order_by(Order::random())
    }

    /// Remove every sort, so later `order_by` calls start fresh.
    pub fn reorder(mut self) -> Self {
        self.select.orders.clear();
        self
    }

    /// Return at most this many rows. The number compiles into the SQL rather than binding.
    pub const fn limit(mut self, count: u64) -> Self {
        self.select.limit = Some(count);
        self
    }

    /// Skip this many rows. The number compiles into the SQL rather than binding.
    pub const fn offset(mut self, count: u64) -> Self {
        self.select.offset = Some(count);
        self
    }

    /// Group rows by these columns.
    pub fn group_by<C: Into<Expr>>(mut self, columns: impl IntoIterator<Item = C>) -> Self {
        self.select.groups.extend(columns.into_iter().map(Into::into));
        self
    }

    /// Keep groups matching a condition, such as `db::raw!("count(*)").gt(5)`.
    pub fn having(mut self, condition: Expr) -> Self {
        self.select.havings.push(condition);
        self
    }

    /// Apply `clauses` only when `condition` holds.
    ///
    /// ```
    /// use laravel::db::{self, col};
    ///
    /// let role: Option<&str> = Some("admin");
    /// let users = db::table("users").when(role.is_some(), |query| query.filter(col("role").eq(role)));
    /// ```
    pub fn when(self, condition: bool, clauses: impl FnOnce(Self) -> Self) -> Self {
        if condition { clauses(self) } else { self }
    }

    /// Apply reusable clauses, such as a function shared by several queries.
    pub fn tap(self, clauses: impl FnOnce(Self) -> Self) -> Self {
        clauses(self)
    }

    /// Combine with another query's distinct rows. This query's sorts, limit and offset apply to the
    /// combined result.
    pub fn union(mut self, query: Builder<'_>) -> Self {
        self.select.unions.push(Union {
            query: query.select,
            all: false,
        });
        self
    }

    /// Combine with all of another query's rows, keeping duplicates.
    pub fn union_all(mut self, query: Builder<'_>) -> Self {
        self.select.unions.push(Union {
            query: query.select,
            all: true,
        });
        self
    }

    /// Lock the selected rows for update until the transaction ends, reading from the writer.
    /// SQLite locks the whole database for writes instead, so it compiles no lock clause.
    pub const fn lock_for_update(mut self) -> Self {
        self.select.lock = Some(Lock::Update);
        self
    }

    /// Lock the selected rows against writes until the transaction ends, reading from the writer.
    /// SQLite compiles no lock clause.
    pub const fn shared_lock(mut self) -> Self {
        self.select.lock = Some(Lock::Share);
        self
    }

    /// Compile the select query, without running it, for the connection's dialect.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, col};
    ///
    /// let (sql, bindings) = db::table("users").filter(col("votes").gt(100)).to_sql()?;
    /// // PostgreSQL: select * from "users" where "votes" > $1
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the default connection is undefined, or the query uses a feature its dialect lacks.
    ///
    /// # Panics
    /// Panics outside an application context when the builder came from `db::table`.
    pub fn to_sql(&self) -> Result<(String, Vec<Value<'static>>)> {
        self.compile(|compiler, select| compiler.select(select))
    }

    /// Print the compiled select and its bindings to standard error, then continue building.
    pub fn dump_sql(self) -> Self {
        match self.to_sql() {
            Ok((sql, bindings)) => eprintln!("{sql} {bindings:?}"),
            Err(error) => eprintln!("{error}"),
        }
        self
    }

    fn compile(
        &self,
        statement: impl FnOnce(&mut Compiler, &Select) -> Result<()>,
    ) -> Result<(String, Vec<Value<'static>>)> {
        let mut compiler = Compiler::new(self.target.driver()?);
        statement(&mut compiler, &self.select)?;
        Ok(compiler.finish())
    }

    /// Compile and prepare a read, forcing the writer when the query locks rows.
    fn read(self, statement: impl FnOnce(&mut Compiler, &Select) -> Result<()>) -> Result<AnyQuery<'c>> {
        let compiled = self.compile(statement)?;
        let query = self.target.into_query(compiled)?;
        Ok(if self.select.lock.is_some() {
            query.use_write_connection()
        } else {
            query
        })
    }

    fn write(self, statement: impl FnOnce(&mut Compiler, &Select) -> Result<()>) -> Result<AnyQuery<'c>> {
        let compiled = self.compile(statement)?;
        self.target.into_query(compiled)
    }

    /// Fetch every matching row.
    ///
    /// # Errors
    /// Fails on compilation, acquisition or execution errors.
    pub async fn get(self) -> Result<Vec<AnyRow>> {
        self.read(Compiler::select)?.select().await
    }

    /// Fetch and map every matching row with [`FromRow`].
    ///
    /// # Errors
    /// Fails on query errors or the first row-mapping error.
    pub async fn get_as<T: FromRow>(self) -> Result<Vec<T>> {
        self.read(Compiler::select)?.select_as().await
    }

    /// Fetch the first matching row, limiting the query to one.
    ///
    /// # Errors
    /// Fails on compilation, acquisition or execution errors.
    pub async fn first(self) -> Result<Option<AnyRow>> {
        self.limit(1).read(Compiler::select)?.select_one().await
    }

    /// Fetch and map the first matching row with [`FromRow`].
    ///
    /// # Errors
    /// Fails on query or row-mapping errors.
    pub async fn first_as<T: FromRow>(self) -> Result<Option<T>> {
        self.limit(1).read(Compiler::select)?.select_one_as().await
    }

    /// Fetch one column of the first matching row. `None` means no row, or SQL NULL.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, col};
    ///
    /// let email: Option<String> = db::table("users").filter(col("id").eq(1)).value("email").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails on query or decoding errors.
    pub async fn value<T: Decode>(self, column: impl Into<Expr>) -> Result<Option<T>> {
        let query = self.select([column]).limit(1).read(Compiler::select)?;
        Ok(query.scalar::<Option<T>>().await?.flatten())
    }

    /// Fetch one column of every matching row.
    ///
    /// # Errors
    /// Fails on query or decoding errors, including SQL NULL for a non-optional `T`.
    pub async fn pluck<T: Decode>(self, column: impl Into<Expr>) -> Result<Vec<T>> {
        let rows = self.select([column]).read(Compiler::select)?.select().await?;
        rows.iter().map(|row| row.try_get(0_usize)).collect()
    }

    /// Whether any row matches.
    ///
    /// # Errors
    /// Fails on compilation, acquisition or execution errors.
    pub async fn exists(self) -> Result<bool> {
        let driver = self.target.driver()?;
        let row = self.read(Compiler::exists)?.select_one().await?;
        let Some(row) = row else { return Ok(false) };

        // PostgreSQL returns a boolean, while MySQL and SQLite return 0 or 1...
        match driver {
            Driver::Postgres => row.try_get(0_usize),
            Driver::MySql | Driver::Sqlite => Ok(row.try_get::<i64>(0_usize)? != 0),
        }
    }

    async fn aggregate<T: Decode>(self, aggregate: Aggregate, column: Option<Expr>) -> Result<Option<T>> {
        let query = self.read(|compiler, select| compiler.aggregate(select, aggregate, column.as_ref()))?;
        Ok(query.scalar::<Option<T>>().await?.flatten())
    }

    /// Count the matching rows. Grouped, distinct, limited and union queries count their result rows.
    ///
    /// # Errors
    /// Fails on compilation, acquisition or execution errors.
    pub async fn count(self) -> Result<i64> {
        Ok(self.aggregate(Aggregate::Count, None).await?.unwrap_or(0))
    }

    /// The smallest value of a column, or `None` when no non-NULL values match.
    ///
    /// # Errors
    /// Fails on query or decoding errors.
    pub async fn min<T: Decode>(self, column: impl Into<Expr>) -> Result<Option<T>> {
        self.aggregate(Aggregate::Min, Some(column.into())).await
    }

    /// The largest value of a column, or `None` when no non-NULL values match.
    ///
    /// # Errors
    /// Fails on query or decoding errors.
    pub async fn max<T: Decode>(self, column: impl Into<Expr>) -> Result<Option<T>> {
        self.aggregate(Aggregate::Max, Some(column.into())).await
    }

    /// The sum of a column, or zero when no rows match. Integer, decimal and floating-point
    /// results all decode exactly as they print.
    ///
    /// # Errors
    /// Fails on query or decoding errors.
    pub async fn sum(self, column: impl Into<Expr>) -> Result<Decimal> {
        let total = self.aggregate::<Number>(Aggregate::Sum, Some(column.into())).await?;
        Ok(total.map_or_else(|| Decimal::from(0), |total| total.0))
    }

    /// The average of a column, or `None` when no non-NULL values match.
    ///
    /// # Errors
    /// Fails on query or decoding errors.
    pub async fn avg(self, column: impl Into<Expr>) -> Result<Option<Decimal>> {
        let average = self.aggregate::<Number>(Aggregate::Avg, Some(column.into())).await?;
        Ok(average.map(|average| average.0))
    }

    /// Stream matching rows from one query, without collecting them. The stream holds its connection
    /// until it ends or is dropped.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use futures_util::TryStreamExt;
    ///
    /// let mut users = laravel::db::table("users").order_by("id").cursor();
    /// while let Some(user) = users.try_next().await? {
    ///     let email: String = user.try_get("email")?;
    /// }
    /// # Ok(()) }
    /// ```
    pub fn cursor(self) -> BoxStream<'c, Result<AnyRow>> {
        match self.read(Compiler::select) {
            Ok(query) => query.cursor(),
            Err(error) => stream::once(async { Err(error) }).boxed(),
        }
    }

    /// Stream mapped rows from one query. The stream ends after its first error.
    pub fn cursor_as<T: FromRow + Send + 'c>(self) -> BoxStream<'c, Result<T>> {
        match self.read(Compiler::select) {
            Ok(query) => query.cursor_as(),
            Err(error) => stream::once(async { Err(error) }).boxed(),
        }
    }

    /// Stream every matching row, fetching `count` rows per query, ordered by `id`.
    ///
    /// Each query continues after the last `id` it returned, so rows written meanwhile don't shift
    /// pages, and no connection is held between queries. Rows must include their `id` column, and
    /// the query's limit and offset are respected.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use futures_util::TryStreamExt;
    /// use laravel::db::{self, col};
    ///
    /// let mut users = db::table("users").filter(col("active").eq(true)).lazy_by_id(500);
    /// while let Some(user) = users.try_next().await? {
    ///     let id: i64 = user.try_get("id")?;
    /// }
    /// # Ok(()) }
    /// ```
    pub fn lazy_by_id(self, count: u64) -> BoxStream<'c, Result<AnyRow>> {
        self.chunks(count)
            .map_ok(|rows| stream::iter(rows.into_iter().map(Ok::<_, Error>)))
            .try_flatten()
            .boxed()
    }

    /// Await a callback for each chunk of up to `count` rows, ordered by `id` as in
    /// [`lazy_by_id`](Self::lazy_by_id). Stop early by breaking out of `lazy_by_id` instead.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// laravel::db::table("users").chunk_by_id(500, async |users| {
    ///     for user in users {
    ///         let email: String = user.try_get("email")?;
    ///     }
    ///     Ok(())
    /// }).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Returns the first query, decoding or callback error.
    pub async fn chunk_by_id(self, count: u64, mut callback: impl AsyncFnMut(Vec<AnyRow>) -> Result<()>) -> Result<()> {
        let mut chunks = self.chunks(count);
        while let Some(rows) = chunks.try_next().await? {
            callback(rows).await?;
        }

        Ok(())
    }

    fn chunks(self, count: u64) -> BoxStream<'c, Result<Vec<AnyRow>>> {
        let Self { target, select } = self;
        Box::pin(async_stream::try_stream! {
            if count == 0 {
                Err(Error::msg(500, "The chunk size must be at least 1"))?;
            }
            let mut target = target.resolve()?;
            let driver = target.driver()?;
            let mut remaining = select.limit;
            let mut last: Option<Value<'static>> = None;
            let mut first_page = true;

            loop {
                let limit = remaining.map_or(count, |remaining| remaining.min(count));
                if limit == 0 {
                    break;
                }

                let page = select.page_after(last.take(), limit, first_page);
                let mut compiler = Compiler::new(driver);
                compiler.select(&page)?;
                let rows = target.query(compiler.finish())?.select().await?;

                let fetched = rows.len() as u64;
                if let Some(remaining) = remaining.as_mut() {
                    *remaining = remaining.saturating_sub(fetched);
                }
                let next = rows.last().map(key_of).transpose()?;
                if !rows.is_empty() {
                    yield rows;
                }
                if fetched < count {
                    break;
                }
                last = next;
                first_page = false;
            }
        })
    }

    /// Insert one row of column and value pairs. An array holds one type, so a row whose values have
    /// different types names [`Value`] as its type and converts each value with `.into()`.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, Value};
    ///
    /// db::table("users").insert([("email", "taylor@example.com")]).await?;
    ///
    /// let user: [(&str, Value); 2] = [("email", "jess@example.com".into()), ("votes", 0.into())];
    /// db::table("users").insert(user).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails on duplicate columns, compilation, acquisition or execution errors.
    pub async fn insert<'a, K, V>(self, row: impl IntoIterator<Item = (K, V)>) -> Result<u64>
    where
        K: Into<String>,
        V: Into<Value<'a>>,
    {
        self.insert_many([row]).await
    }

    /// Insert several rows in one statement. Every row must have the same columns, in any order.
    /// An empty list runs no query.
    ///
    /// # Errors
    /// Fails on mismatched columns, compilation, acquisition or execution errors.
    pub async fn insert_many<'a, K, V, R>(self, rows: impl IntoIterator<Item = R>) -> Result<u64>
    where
        K: Into<String>,
        V: Into<Value<'a>>,
        R: IntoIterator<Item = (K, V)>,
    {
        self.insert_rows(Rows::new(rows)?, Insert::Plain).await
    }

    /// Insert rows, skipping any that would violate a unique constraint.
    /// MySQL also skips rows with other errors that `insert ignore` downgrades to warnings.
    ///
    /// # Errors
    /// Fails on mismatched columns, compilation, acquisition or execution errors.
    pub async fn insert_or_ignore<'a, K, V, R>(self, rows: impl IntoIterator<Item = R>) -> Result<u64>
    where
        K: Into<String>,
        V: Into<Value<'a>>,
        R: IntoIterator<Item = (K, V)>,
    {
        self.insert_rows(Rows::new(rows)?, Insert::Ignore).await
    }

    /// Insert rows, or update the given columns of rows that already exist.
    ///
    /// `unique_by` names the columns of the unique index that detects existing rows; MySQL uses every
    /// unique index of the table instead. An empty `update` list inserts without updating.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, Value};
    ///
    /// let flights: [[(&str, Value); 3]; 2] = [
    ///     [("departure", "Oakland".into()), ("destination", "San Diego".into()), ("price", 99.into())],
    ///     [("departure", "Chicago".into()), ("destination", "New York".into()), ("price", 150.into())],
    /// ];
    /// db::table("flights").upsert(flights, ["departure", "destination"], ["price"]).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails without unique columns, on mismatched columns, compilation, acquisition or execution errors.
    pub async fn upsert<'a, K, V, R, U, C>(
        self,
        rows: impl IntoIterator<Item = R>,
        unique_by: impl IntoIterator<Item = U>,
        update: impl IntoIterator<Item = C>,
    ) -> Result<u64>
    where
        K: Into<String>,
        V: Into<Value<'a>>,
        R: IntoIterator<Item = (K, V)>,
        U: Into<String>,
        C: Into<String>,
    {
        let unique_by: Vec<String> = unique_by.into_iter().map(Into::into).collect();
        let update: Vec<String> = update.into_iter().map(Into::into).collect();
        if unique_by.is_empty() {
            return Err(Error::msg(500, "An upsert needs at least one unique column"));
        }

        let insert = if update.is_empty() {
            Insert::Plain
        } else {
            Insert::Upsert { unique_by, update }
        };
        self.insert_rows(Rows::new(rows)?, insert).await
    }

    async fn insert_rows(self, rows: Rows, insert: Insert) -> Result<u64> {
        if rows.values.is_empty() {
            return Ok(0);
        }

        let query = self.write(|compiler, select| compiler.insert(select, &rows, &insert))?;
        Ok(query.insert().await?.rows_affected())
    }

    /// Insert one row and return its generated integer `id`.
    ///
    /// # Errors
    /// Fails on compilation or execution errors, or when the database returns no ID.
    pub async fn insert_get_id<'a, K, V>(self, row: impl IntoIterator<Item = (K, V)>) -> Result<i64>
    where
        K: Into<String>,
        V: Into<Value<'a>>,
    {
        let rows = Rows::new([row])?;
        let query = self.write(|compiler, select| compiler.insert(select, &rows, &Insert::ReturningId(KEY)))?;
        query
            .insert_returning_id()
            .await?
            .ok_or_else(|| Error::msg(500, "The insert returned no generated ID"))
    }

    /// Insert the rows a select query returns into these columns.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::db::{self, col};
    ///
    /// let pruned = db::table("users").select(["id", "email"]).filter(col("pruned").eq(true));
    /// db::table("pruned_users").insert_using(["id", "email"], pruned).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails on compilation, acquisition or execution errors.
    pub async fn insert_using<C: Into<String>>(
        self,
        columns: impl IntoIterator<Item = C>,
        query: Builder<'_>,
    ) -> Result<u64> {
        let columns: Vec<String> = columns.into_iter().map(Into::into).collect();
        let source = query.select;
        let query = self.write(|compiler, select| compiler.insert_using(select, &columns, &source))?;
        Ok(query.insert().await?.rows_affected())
    }

    /// Update the matching rows' columns, returning how many rows the database reports as affected.
    ///
    /// # Errors
    /// Fails without columns, or on compilation, acquisition or execution errors.
    pub async fn update<'a, K, V>(self, row: impl IntoIterator<Item = (K, V)>) -> Result<u64>
    where
        K: Into<String>,
        V: Into<Value<'a>>,
    {
        let assignments = row
            .into_iter()
            .map(|(column, value)| (column.into(), Expr(Node::Value(value.into().into_static()))))
            .collect();
        self.assign(assignments).await
    }

    /// Add to a numeric column of the matching rows, in one atomic statement.
    ///
    /// # Errors
    /// Fails for a non-numeric amount, or on compilation, acquisition or execution errors.
    pub async fn increment<'a>(self, column: impl Into<String>, amount: impl Into<Value<'a>>) -> Result<u64> {
        let column = column.into();
        let amount = numeric(amount.into())?;
        let sum = col(column.as_str()).add(amount);
        self.assign(vec![(column, sum)]).await
    }

    /// Subtract from a numeric column of the matching rows, in one atomic statement.
    ///
    /// # Errors
    /// Fails for a non-numeric amount, or on compilation, acquisition or execution errors.
    pub async fn decrement<'a>(self, column: impl Into<String>, amount: impl Into<Value<'a>>) -> Result<u64> {
        let column = column.into();
        let amount = numeric(amount.into())?;
        let difference = col(column.as_str()).subtract(amount);
        self.assign(vec![(column, difference)]).await
    }

    async fn assign(self, assignments: Vec<(String, Expr)>) -> Result<u64> {
        if assignments.is_empty() {
            return Err(Error::msg(500, "An update needs at least one column"));
        }

        self.write(|compiler, select| compiler.update(select, &assignments))?
            .update()
            .await
    }

    /// Delete the matching rows, returning how many were deleted.
    ///
    /// # Errors
    /// Fails on compilation, acquisition or execution errors.
    pub async fn delete(self) -> Result<u64> {
        self.write(Compiler::delete)?.delete().await
    }
}

impl Select {
    /// The next keyset page: rows after the last key, sorted by the key.
    fn page_after(&self, last: Option<Value<'static>>, limit: u64, first_page: bool) -> Self {
        let mut page = self.clone();
        page.orders
            .retain(|order| order.expr.column_name().is_none_or(|name| name != KEY));
        if !first_page {
            page.offset = None;
        }
        page.filters.push(match last {
            Some(last) => col(KEY).gt(last),
            None => col(KEY).is_not_null(),
        });
        page.orders.push(col(KEY).asc());
        page.limit = Some(limit);

        page
    }
}

/// Read a row's key as whichever type the column holds, to bind it in the next page's filter.
fn key_of(row: &AnyRow) -> Result<Value<'static>> {
    let missing = || {
        Error::msg(
            500,
            format!("Paging by `{KEY}` requires each row to include a non-NULL `{KEY}` column"),
        )
    };

    match row.try_get::<Option<i64>>(KEY) {
        Ok(Some(key)) => return Ok(key.into()),
        Ok(None) => return Err(missing()),
        Err(_) if !row.column_names().contains(&KEY) => return Err(missing()),
        Err(_) => {}
    }
    if let Ok(key) = row.try_get::<uuid::Uuid>(KEY) {
        return Ok(key.into());
    }

    row.try_get::<String>(KEY).map(Into::into).map_err(|_| missing())
}

fn numeric(amount: Value<'_>) -> Result<Expr> {
    if !amount.is_numeric() {
        return Err(Error::msg(500, "Increment and decrement amounts must be numbers"));
    }

    Ok(Expr(Node::Value(amount.into_static())))
}

/// Rows to insert, with the first row's column order.
pub(super) struct Rows {
    columns: Vec<String>,
    values: Vec<Vec<Value<'static>>>,
}

impl Rows {
    fn new<'a, K, V, R>(rows: impl IntoIterator<Item = R>) -> Result<Self>
    where
        K: Into<String>,
        V: Into<Value<'a>>,
        R: IntoIterator<Item = (K, V)>,
    {
        let mut columns: Option<Vec<String>> = None;
        let mut values = Vec::new();
        for row in rows {
            let mut row: Vec<(String, Value<'static>)> = row
                .into_iter()
                .map(|(column, value)| (column.into(), value.into().into_static()))
                .collect();
            let names: Vec<String> = row.iter().map(|(column, _)| column.clone()).collect();
            if (1..names.len()).any(|index| names[..index].contains(&names[index])) {
                return Err(Error::msg(500, "An inserted row names a column more than once"));
            }

            let columns = columns.get_or_insert(names);
            if row.len() != columns.len() || row.iter().any(|(column, _)| !columns.contains(column)) {
                return Err(Error::msg(500, "Every inserted row must have the same columns"));
            }
            row.sort_by_key(|(column, _)| columns.iter().position(|name| name == column));
            values.push(row.into_iter().map(|(_, value)| value).collect());
        }

        Ok(Self {
            columns: columns.unwrap_or_default(),
            values,
        })
    }
}

/// An aggregate's result, decoded from whichever numeric type the database returns.
struct Number(Decimal);

impl Decode for Number {
    fn decode(row: &AnyRow, index: usize) -> Result<Self> {
        if let Ok(decimal) = Decimal::decode(row, index) {
            return Ok(Self(decimal));
        }
        if let Ok(integer) = i64::decode(row, index) {
            return Ok(Self(integer.into()));
        }

        let float = f64::decode(row, index)?;
        float
            .to_string()
            .parse()
            .map(Self)
            .map_err(|_| Error::msg(500, format!("The aggregate {float} is not a finite number")))
    }
}
