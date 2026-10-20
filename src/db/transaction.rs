use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use sqlx::pool::PoolConnection;
use sqlx_core::transaction::TransactionManager;

use crate::{Error, Result};

use super::callbacks::{self, Callbacks, Frame};
use super::query::Source;
use super::routing::ActiveTransaction;
use super::{Backend, Connection, Query};

#[derive(Default)]
pub(super) struct Invalidation(AtomicU8);

impl Invalidation {
    const VALID: u8 = 0;
    const UNCERTAIN: u8 = 1;
    const ROLLED_BACK: u8 = 2;

    pub(super) fn is_set(&self) -> bool {
        self.0.load(Ordering::Acquire) != Self::VALID
    }

    fn rollback_confirmed(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::ROLLED_BACK
    }

    fn uncertain(&self) {
        self.0.store(Self::UNCERTAIN, Ordering::Release);
    }

    fn clear(&self) {
        self.0.store(Self::VALID, Ordering::Release);
    }

    pub(super) fn record<DB: Backend>(&self, error: &Error) {
        if DB::invalidates_transaction(error) {
            self.0.store(Self::ROLLED_BACK, Ordering::Release);
        } else if super::is_lost_connection(error) {
            self.uncertain();
        }
    }
}

pub(super) trait ManagedTransaction: Sized {
    fn frame(&self) -> Arc<Frame>;
    fn commit(self) -> impl Future<Output = Result<()>>;
    fn rollback_after_error(self, error: &Error) -> impl Future<Output = Result<()>>;
}

pub(super) async fn run_once<T, Tx, F>(begin: impl Future<Output = Result<Tx>>, callback: F) -> Result<T>
where
    Tx: ManagedTransaction,
    F: AsyncFnOnce(&mut Tx) -> Result<T>,
{
    let mut transaction = begin.await?;
    match callbacks::scope(Some(transaction.frame()), callback(&mut transaction)).await {
        Ok(value) => transaction.commit().await.map(|()| value),
        Err(error) => {
            transaction.rollback_after_error(&error).await?;
            Err(error)
        }
    }
}

// Each attempt calls a fresh clone, since stable Rust can't prove an `AsyncFnMut` future is `Send`...
pub(super) async fn run<T, Tx, F, BeginFuture>(
    attempts: u32,
    mut begin: impl FnMut() -> BeginFuture,
    callback: F,
    retryable: impl Fn(&Error) -> bool,
) -> Result<T>
where
    Tx: ManagedTransaction,
    BeginFuture: Future<Output = Result<Tx>>,
    F: AsyncFnOnce(&mut Tx) -> Result<T> + Clone,
{
    if attempts == 0 {
        return Err(Error::msg(500, "Transaction attempts must be positive"));
    }
    for attempt in 1..=attempts {
        match run_once(begin(), callback.clone()).await {
            Err(error) if attempt < attempts && retryable(&error) => {}
            result => return result,
        }
    }
    unreachable!("positive attempt count returns on its final attempt")
}

/// An owned writer transaction, or a borrowed savepoint. Unfinished transactions roll back on drop.
/// Use `query` for routing bookkeeping; native access through `&mut *transaction` bypasses it.
/// Use transaction/savepoint methods for lifecycle control, not raw SQL transaction-control statements.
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
    inner: Physical<'c, DB>,
    active: ActiveTransaction,
    callbacks: Callbacks,
}

impl<'c, DB: Backend> Transaction<'c, DB> {
    pub(super) async fn new(
        connection: Connection<DB>,
        lease: Lease<'c, DB>,
        parent: Option<Arc<Frame>>,
        invalidated: Arc<Invalidation>,
    ) -> Result<Self> {
        let callbacks = Callbacks::new(connection.entry.id, parent)?;
        let mut inner = Physical {
            lease,
            open: false,
            invalidated,
            failed: Arc::new(AtomicBool::new(false)),
        };
        inner.ensure_valid()?;

        // An interrupted begin leaves server state uncertain, including the parent of a savepoint...
        inner.invalidated.uncertain();
        DB::TransactionManager::begin(&mut inner, None).await?;
        inner.open = true;
        inner.invalidated.clear();

        let active = ActiveTransaction::new(connection.entry.routing());
        callbacks::scope(
            Some(Arc::clone(&callbacks.frame)),
            super::events::observe(|| super::events::TransactionBeginning {
                connection: connection.name().to_owned(),
                driver: DB::NAME,
                level: DB::TransactionManager::get_transaction_depth(&inner),
            }),
        )
        .await;
        Ok(Self {
            connection,
            inner,
            active,
            callbacks,
        })
    }

    /// Prepare SQL on this transaction's pinned writer, never on another pooled connection.
    pub fn query(&mut self, sql: impl sqlx::SqlSafeStr) -> Query<'_, DB> {
        let invalidated = Arc::clone(&self.inner.invalidated);
        let failed = Arc::clone(&self.inner.failed);
        Query::new(
            Source::Transaction {
                connection: &mut self.inner,
                entry: self.connection.entry.clone(),
                invalidated,
                failed,
            },
            sql,
        )
    }

    /// Current physical nesting level: one for a root, two or more for savepoints.
    pub fn level(&self) -> usize {
        DB::TransactionManager::get_transaction_depth(&self.inner)
    }

    /// Create a nested savepoint on this writer. Its commit releases the savepoint, not the outer transaction.
    /// Canceling its creation invalidates the parent transaction; discard it instead of continuing.
    ///
    /// # Errors
    /// Fails when the database cannot establish the savepoint.
    pub async fn begin(&mut self) -> Result<Transaction<'_, DB>> {
        self.inner.ensure_valid()?;
        self.connection.entry.before_transaction(self.level())?;
        let invalidated = Arc::clone(&self.inner.invalidated);
        Transaction::new(
            self.connection.clone(),
            Lease::Borrowed(&mut *self.inner),
            Some(Arc::clone(&self.callbacks.frame)),
            invalidated,
        )
        .await
    }

    /// Run business logic in this transaction's callback context without committing it.
    /// Global `db::after_commit` registrations belong to this transaction during the closure.
    ///
    /// ```no_run
    /// # #[cfg(feature = "database-sqlite")]
    /// # async fn example(connection: laravel::db::Connection<laravel::db::sqlx::Sqlite>) -> laravel::Result<()> {
    /// let mut tx = connection.begin().await?;
    /// tx.scope(async |tx| {
    ///     tx.query("INSERT INTO notes (body) VALUES (?)").bind("A note").insert().await?;
    ///     laravel::db::after_commit(|| async { Ok(()) }).await?;
    ///     Ok(())
    /// }).await?;
    /// tx.commit().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Returns the closure's error. The caller still owns commit or rollback.
    pub async fn scope<T, F>(&mut self, callback: F) -> Result<T>
    where
        F: AsyncFnOnce(&mut Transaction<'_, DB>) -> Result<T>,
    {
        callbacks::scope(
            Some(Arc::clone(&self.callbacks.frame)),
            async move { callback(self).await },
        )
        .await
    }

    /// Register an owned async callback directly on this transaction, including outside its scope.
    /// Callbacks wait for the outermost commit and are discarded on rollback.
    ///
    /// ```no_run
    /// # #[cfg(feature = "database-sqlite")]
    /// # async fn example(connection: laravel::db::Connection<laravel::db::sqlx::Sqlite>) -> laravel::Result<()> {
    /// let tx = connection.begin().await?;
    /// tx.after_commit(|| async { Ok(()) }).await?;
    /// tx.commit().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Rejects registration if the inherited parent context has been aborted.
    pub async fn after_commit<F, Fut>(&self, callback: F) -> Result<()>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        callbacks::register(Some(Arc::clone(&self.callbacks.frame)), callback).await
    }

    /// Register async work for awaited rollback, including rollback of an ancestor after savepoint release.
    /// Successful root commit and drop/cancellation discard the callback.
    ///
    /// # Errors
    /// Rejects registration through an aborted transaction context.
    pub fn after_rollback<F, Fut>(&self, callback: F) -> Result<()>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        callbacks::register_rollback(Some(Arc::clone(&self.callbacks.frame)), callback)
    }

    /// Commit the transaction or release a savepoint. Modification state remains set after completion.
    ///
    /// # Errors
    /// Fails when the database cannot commit or release the savepoint. An `AfterCommitError`
    /// means the commit succeeded but deferred work failed; do not retry the transaction.
    pub async fn commit(mut self) -> Result<()> {
        if let Err(error) = self.inner.ensure_valid() {
            if !self.inner.invalidated.is_set() {
                self.rollback().await?;
            }
            return Err(error);
        }

        let level = self.level();
        callbacks::scope(
            Some(Arc::clone(&self.callbacks.frame)),
            super::events::observe(|| super::events::TransactionCommitting {
                connection: self.connection.name().to_owned(),
                driver: DB::NAME,
                level,
            }),
        )
        .await;

        // Interrupted lifecycle commands leave the entire physical transaction's state uncertain...
        self.inner.invalidated.uncertain();
        if let Err(error) = DB::TransactionManager::commit(&mut self.inner).await {
            let error = Error::from(error);
            if !super::is_lost_connection(&error)
                && error
                    .downcast_ref::<sqlx::Error>()
                    .is_some_and(|error| error.as_database_error().is_some())
            {
                self.inner.invalidated.clear();
                self.rollback_after_error(&error).await?;
            }
            return Err(error);
        }

        self.inner.invalidated.clear();
        self.inner.open = false;
        drop(self.inner);
        drop(self.active);
        let result = self.callbacks.commit().await;
        super::events::observe(|| super::events::TransactionCommitted {
            connection: self.connection.name().to_owned(),
            driver: DB::NAME,
            level,
        })
        .await;
        result
    }

    /// Roll back the transaction or savepoint. This does not clear the scope's modification state.
    /// If a prior interrupted command or lost connection made the outcome uncertain, discard the
    /// transaction without running rollback callbacks. This does not confirm server-side rollback.
    ///
    /// # Errors
    /// Fails when the database cannot roll back.
    pub async fn rollback(mut self) -> Result<()> {
        let level = self.level();
        if self.inner.invalidated.is_set() && !self.inner.invalidated.rollback_confirmed() {
            return Ok(());
        }
        if !self.inner.invalidated.is_set() {
            self.inner.invalidated.uncertain();
            DB::TransactionManager::rollback(&mut self.inner).await?;
            self.inner.invalidated.clear();
        }

        self.inner.open = false;
        drop(self.inner);
        drop(self.active);
        let result = self.callbacks.rollback().await;
        super::events::observe(|| super::events::TransactionRolledBack {
            connection: self.connection.name().to_owned(),
            driver: DB::NAME,
            level,
        })
        .await;
        result
    }

    pub(super) async fn rollback_after_error(self, error: &Error) -> Result<()> {
        self.inner.invalidated.record::<DB>(error);
        self.rollback().await
    }
}

impl<DB: Backend> ManagedTransaction for Transaction<'_, DB> {
    fn frame(&self) -> Arc<Frame> {
        Arc::clone(&self.callbacks.frame)
    }

    async fn commit(self) -> Result<()> {
        self.commit().await
    }

    async fn rollback_after_error(self, error: &Error) -> Result<()> {
        self.rollback_after_error(error).await
    }
}

pub(super) enum Lease<'c, DB: Backend> {
    Owned(PoolConnection<DB>),
    Borrowed(&'c mut DB::Connection),
}

struct Physical<'c, DB: Backend> {
    lease: Lease<'c, DB>,
    open: bool,
    invalidated: Arc<Invalidation>,
    failed: Arc<AtomicBool>,
}

impl<DB: Backend> Physical<'_, DB> {
    fn ensure_valid(&self) -> Result<()> {
        ensure_usable(&self.invalidated, &self.failed)
    }
}

pub(super) fn ensure_usable(invalidated: &Invalidation, failed: &AtomicBool) -> Result<()> {
    if invalidated.is_set() {
        return Err(Error::msg(
            500,
            "This physical transaction is no longer usable; discard it before continuing",
        ));
    }
    if failed.load(Ordering::Acquire) {
        return Err(Error::msg(
            500,
            "This transaction scope failed; roll it back before continuing",
        ));
    }
    Ok(())
}

impl<DB: Backend> Deref for Physical<'_, DB> {
    type Target = DB::Connection;

    fn deref(&self) -> &Self::Target {
        match &self.lease {
            Lease::Owned(connection) => connection,
            Lease::Borrowed(connection) => connection,
        }
    }
}

impl<DB: Backend> DerefMut for Physical<'_, DB> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match &mut self.lease {
            Lease::Owned(connection) => connection,
            Lease::Borrowed(connection) => connection,
        }
    }
}

impl<DB: Backend> Drop for Physical<'_, DB> {
    fn drop(&mut self) {
        if self.invalidated.is_set() {
            // Uncertain server state cannot be repaired with the driver's current transaction depth...
            if let Lease::Owned(connection) = &mut self.lease {
                connection.close_on_drop();
            }
        } else if self.open {
            DB::TransactionManager::start_rollback(self);
        }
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
