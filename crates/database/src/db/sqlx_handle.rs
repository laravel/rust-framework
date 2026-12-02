use futures_util::TryStreamExt as _;
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;
use sqlx::pool::{MaybePoolConnection, PoolConnection};
use sqlx::{Acquire, Either, Execute, Executor, SqlStr};

use super::pools::Lease;
use super::{Backend, Connection};

/// A cloneable SQLx executor that resolves the connection's current writer pools on each operation.
/// Enable `database-sqlx` and obtain it with [`Connection::sqlx`]. Retain the handle instead of a
/// raw pool: a raw pool belongs to one generation and stays closed after a replacement.
///
/// Operations use independent checkouts. They skip Laravel query listeners, read routing, and
/// sticky tracking. Inside a Laravel transaction, use [`super::Transaction::native`], or explicitly
/// opt out with [`Connection::outside_transaction`]. Native transactions do not run Laravel callbacks.
///
/// Lost connections observed by this executor retire only their own pool generation. The failing
/// operation returns its original SQLx error and is never replayed. Errors after handing out a raw
/// connection or transaction cannot be observed here; checkout verification can detect a stale
/// connection on a later checkout. The handle keeps its original connection configuration even if
/// the manager replaces or purges the named connection.
///
/// ```no_run
/// # #[cfg(all(feature = "database-sqlx", feature = "database-postgres"))]
/// # async fn example() -> laravel::Result<()> {
/// use laravel::db::{self, sqlx::{self, Postgres}};
/// let handle = db::default_connection_for::<Postgres>()?.sqlx();
/// let (first, second) = tokio::try_join!(
///     sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(&handle),
///     sqlx::query_scalar::<_, i32>("SELECT 2").fetch_one(&handle),
/// )?;
/// assert_eq!((first, second), (1, 2));
/// # Ok(()) }
/// ```
pub struct SqlxHandle<DB: Backend> {
    connection: Connection<DB>,
}

impl<DB: Backend> Clone for SqlxHandle<DB> {
    fn clone(&self) -> Self {
        Self::new(self.connection.clone())
    }
}

impl<DB: Backend> std::fmt::Debug for SqlxHandle<DB> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SqlxHandle").field(&self.connection).finish()
    }
}

impl<DB: Backend> SqlxHandle<DB> {
    pub(super) const fn new(connection: Connection<DB>) -> Self {
        Self { connection }
    }

    /// Check out a writer connection from the current generation.
    ///
    /// # Errors
    /// Returns SQLx acquisition errors unchanged, or a configuration error for an invalid
    /// framework configuration or an attempt to bypass an enclosing Laravel transaction.
    pub async fn acquire(&self) -> sqlx::Result<PoolConnection<DB>> {
        Ok(self.connection.native_lease().await?.into_native())
    }

    /// Begin a native SQLx transaction on the current writer generation.
    ///
    /// # Errors
    /// Returns an acquisition or begin error without replaying the transaction.
    pub async fn begin(&self) -> sqlx::Result<sqlx::Transaction<'static, DB>> {
        let lease = self.connection.native_lease().await?;
        let generation = lease.generation.clone();
        let result = sqlx::Transaction::begin(MaybePoolConnection::PoolConnection(lease.into_native()), None).await;
        if let Err(error) = &result
            && super::diagnostics::is_lost_sqlx_connection(error)
            && let Some(generation) = generation
        {
            self.connection.entry.disconnect_if_current(&generation);
        }
        result
    }

    fn finish<T>(&self, lease: &mut Lease<DB>, result: &sqlx::Result<T>) {
        if let Err(error) = result {
            if super::diagnostics::is_lost_sqlx_connection(error) {
                lease.close_on_drop();
                if let Some(generation) = &lease.generation {
                    self.connection.entry.disconnect_if_current(generation);
                }
            }
        } else {
            lease.mark_clean();
        }
    }
}

impl<'c, DB: Backend> Acquire<'c> for &SqlxHandle<DB> {
    type Database = DB;
    type Connection = PoolConnection<DB>;

    fn acquire(self) -> BoxFuture<'c, sqlx::Result<Self::Connection>> {
        let handle = self.clone();
        Box::pin(async move { handle.acquire().await })
    }

    fn begin(self) -> BoxFuture<'c, sqlx::Result<sqlx::Transaction<'c, DB>>> {
        let handle = self.clone();
        Box::pin(async move { handle.begin().await })
    }
}

impl<'p, DB: Backend> Executor<'p> for &SqlxHandle<DB>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
{
    type Database = DB;

    fn fetch_many<'e, 'q: 'e, E>(self, query: E) -> BoxStream<'e, sqlx::Result<Either<DB::QueryResult, DB::Row>>>
    where
        E: 'q + Execute<'q, DB>,
    {
        let handle = self.clone();
        Box::pin(async_stream::try_stream! {
            let mut lease = handle.connection.native_lease().await?;
            let result = {
                let mut stream = (&mut **lease).fetch_many(query);
                let mut result = Ok(());
                loop {
                    match stream.try_next().await {
                        Ok(Some(value)) => yield value,
                        Ok(None) => break,
                        Err(error) => { result = Err(error); break; }
                    }
                }
                result
            };
            handle.finish(&mut lease, &result);
            result?;
        })
    }

    fn fetch_optional<'e, 'q: 'e, E>(self, query: E) -> BoxFuture<'e, sqlx::Result<Option<DB::Row>>>
    where
        E: 'q + Execute<'q, DB>,
    {
        let handle = self.clone();
        Box::pin(async move {
            let mut lease = handle.connection.native_lease().await?;
            let result = (&mut **lease).fetch_optional(query).await;
            handle.finish(&mut lease, &result);
            result
        })
    }

    fn prepare_with<'e>(self, sql: SqlStr, parameters: &'e [DB::TypeInfo]) -> BoxFuture<'e, sqlx::Result<DB::Statement>>
    where
        'p: 'e,
    {
        let handle = self.clone();
        Box::pin(async move {
            let mut lease = handle.connection.native_lease().await?;
            let result = (&mut **lease).prepare_with(sql, parameters).await;
            handle.finish(&mut lease, &result);
            result
        })
    }

    fn describe<'e>(self, sql: SqlStr) -> BoxFuture<'e, sqlx::Result<sqlx::Describe<DB>>> {
        let handle = self.clone();
        Box::pin(async move {
            let mut lease = handle.connection.native_lease().await?;
            let result = (&mut **lease).describe(sql).await;
            handle.finish(&mut lease, &result);
            result
        })
    }
}
