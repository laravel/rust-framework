use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures_util::future::BoxFuture;
use sqlx::Pool;
use sqlx::pool::PoolConnection;

use crate::{Error, Result};

use super::query::Source;
use super::routing::RoutingState;
use super::{Backend, Entry, Query, Transaction};

/// A cheap, cloneable handle to a logical connection's lazy reader and writer pools.
pub struct Connection<DB: Backend> {
    pub(super) entry: Arc<Entry>,
    backend: std::marker::PhantomData<DB>,
}

impl<DB: Backend> Connection<DB> {
    pub(super) fn new(entry: Arc<Entry>) -> Result<Self> {
        if !DB::accepts(&entry.config.url) {
            return Err(Error::msg(
                500,
                format!("Database connection `{}` does not use {}", entry.name, DB::NAME),
            ));
        }
        Ok(Self {
            entry,
            backend: std::marker::PhantomData,
        })
    }

    /// The name this handle was registered under, or `on-demand` for an unregistered connection.
    pub fn name(&self) -> &str {
        &self.entry.name
    }

    /// The native driver's name, without opening a physical connection.
    pub fn driver_name(&self) -> &'static str {
        DB::NAME
    }

    /// This handle's immutable definition, including any runtime registration overrides.
    /// The URL/native options may contain credentials; do not serialize or log their contents.
    pub fn configuration(&self) -> &crate::config::database::ConnectionConfig {
        &self.entry.config
    }

    /// Get a cheap clone of the native writer pool. No physical connection opens until acquired.
    /// Native queries bypass modification bookkeeping and host failover.
    ///
    /// # Errors
    /// Fails when the writer URL or pool settings are invalid, or the pool is closed.
    pub async fn pool(&self) -> Result<Pool<DB>> {
        self.entry
            .pools()
            .writer
            .pool::<DB>(&self.entry, self.entry.config.write.as_ref(), None)
            .await
    }

    /// Get the native pool selected for reads, respecting this scope's writer overrides and sticky state.
    /// Outside application context, reads use the writer. No physical connection is opened.
    ///
    /// # Errors
    /// Fails when the selected endpoint's configuration is invalid, or its pool is closed.
    pub async fn read_pool(&self) -> Result<Pool<DB>> {
        let state = self.entry.routing();
        if self.uses_writer(state.as_deref(), false) {
            return self.pool().await;
        }
        self.entry
            .pools()
            .reader
            .pool::<DB>(&self.entry, self.entry.config.read.as_ref(), state.as_deref())
            .await
    }

    pub(super) fn uses_writer(&self, state: Option<&RoutingState>, force_write: bool) -> bool {
        force_write
            || self.entry.config.read.is_none()
            || state.is_none_or(|state| state.uses_writer(self.entry.config.sticky))
    }

    /// Acquire a writer connection, opening it on first use. Native queries bypass modification bookkeeping.
    ///
    /// # Errors
    /// Fails on invalid configuration, connection failure, acquisition timeout, or a closed pool.
    pub async fn acquire(&self) -> Result<PoolConnection<DB>> {
        self.entry
            .pools()
            .writer
            .acquire::<DB>(&self.entry, self.entry.config.write.as_ref(), None)
            .await
    }

    pub(super) async fn acquire_read(
        &self,
        state: Option<&RoutingState>,
        force_write: bool,
    ) -> Result<PoolConnection<DB>> {
        if self.uses_writer(state, force_write) {
            return self.acquire().await;
        }
        self.entry
            .pools()
            .reader
            .acquire::<DB>(&self.entry, self.entry.config.read.as_ref(), state)
            .await
    }

    /// Begin a transaction pinned to one writer connection. Use `transaction.query` for participating queries.
    /// Canceling its creation discards the physical connection instead of returning uncertain state to the pool.
    ///
    /// # Errors
    /// Fails when acquiring the writer or starting the transaction fails.
    pub async fn begin(&self) -> Result<Transaction<'static, DB>> {
        if super::pretend::active(self.entry.id) {
            return Err(Error::msg(500, "Database transactions cannot begin inside pretend"));
        }
        self.entry.before_transaction(0)?;
        for attempt in 0..2 {
            let result = Transaction::new(
                self.clone(),
                super::transaction::Lease::Owned(self.acquire().await?),
                super::callbacks::current(),
                Arc::new(AtomicBool::new(false)),
            )
            .await;
            match result {
                Err(error) if attempt == 0 && super::is_lost_connection(&error) => self.disconnect(),
                result => return result,
            }
        }
        unreachable!("the second begin attempt always returns")
    }

    /// Run an async closure on one writer transaction. Success commits; errors roll back. No automatic retries.
    ///
    /// ```no_run
    /// # #[cfg(feature = "database-sqlite")]
    /// # async fn example(connection: laravel::db::Connection<laravel::db::sqlx::Sqlite>) -> laravel::Result<()> {
    /// connection.transaction(|tx| Box::pin(async move {
    ///     tx.query("UPDATE accounts SET balance = balance - ? WHERE id = ?")
    ///         .bind(25_i64).bind(1_i64).update().await?;
    ///     tx.query("UPDATE accounts SET balance = balance + ? WHERE id = ?")
    ///         .bind(25_i64).bind(2_i64).update().await?;
    ///     Ok(())
    /// })).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Returns begin, callback, commit or rollback failures. Dropping a canceled callback queues rollback.
    pub async fn transaction<T, F>(&self, callback: F) -> Result<T>
    where
        F: for<'tx> FnOnce(&'tx mut Transaction<'static, DB>) -> BoxFuture<'tx, Result<T>>,
    {
        let mut transaction = self.begin().await?;
        match transaction.scope(callback).await {
            Ok(value) => {
                transaction.commit().await?;
                Ok(value)
            }
            Err(error) => {
                transaction.rollback_after_error(&error).await?;
                Err(error)
            }
        }
    }

    /// Retry the complete transaction after a database deadlock, serialization failure or SQLite busy error.
    /// `attempts` counts the initial attempt and must be positive. Only outermost callbacks may retry.
    /// Each failed attempt rolls back and discards callbacks before another attempt begins.
    ///
    /// ```no_run
    /// # #[cfg(feature = "database-sqlite")]
    /// # async fn example(connection: laravel::db::Connection<laravel::db::sqlx::Sqlite>) -> laravel::Result<()> {
    /// connection.transaction_with_attempts(3, |tx| Box::pin(async move {
    ///     tx.query("UPDATE accounts SET balance = balance + 1 WHERE id = ?").bind(1_i64).update().await?;
    ///     Ok(())
    /// })).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Returns non-retryable errors, exhaustion, or rollback failures. Confirmed commits with callback
    /// failures and lost-connection errors are never retried. External side effects must be retry-safe.
    pub async fn transaction_with_attempts<T, F>(&self, attempts: u32, mut callback: F) -> Result<T>
    where
        F: for<'tx> FnMut(&'tx mut Transaction<'static, DB>) -> BoxFuture<'tx, Result<T>>,
    {
        if attempts == 0 || (attempts > 1 && super::callbacks::current().is_some()) {
            return Err(Error::msg(
                500,
                "Transaction attempts must be positive; only outermost transactions may retry",
            ));
        }
        for attempt in 1..=attempts {
            let mut transaction = self.begin().await?;
            let result = match transaction.scope(&mut callback).await {
                Ok(value) => transaction.commit().await.map(|()| value),
                Err(error) => {
                    transaction.rollback_after_error(&error).await?;
                    Err(error)
                }
            };
            match result {
                Err(error) if attempt < attempts && DB::retryable(&error) => continue,
                result => return result,
            }
        }
        unreachable!("positive attempt count returns on its final attempt")
    }

    /// Force reads onto the writer for this logical connection in the current scope.
    /// Passing `false` removes this override, but sticky state and active transactions still take precedence.
    ///
    /// # Panics
    /// Panics outside application context. Use a query's `use_write_connection` outside a scope.
    #[track_caller]
    pub fn use_write_connection_when_reading(&self, value: bool) -> &Self {
        let state = crate::context::Context::expect("db::Connection::use_write_connection_when_reading")
            .database_routing(self.entry.id);
        state.force_write.store(value, Ordering::Release);
        self
    }

    /// Whether a write has marked this logical connection modified in the current scope.
    /// Returns `false` outside application context.
    pub fn has_modified_records(&self) -> bool {
        self.entry
            .routing()
            .is_some_and(|state| state.modified.load(Ordering::Acquire))
    }

    /// Set the current scope's modification state, for native SQLx writes or explicitly clearing sticky state.
    ///
    /// # Panics
    /// Panics outside application context.
    #[track_caller]
    pub fn set_record_modification_state(&self, value: bool) {
        let state = crate::context::Context::expect("db::Connection::set_record_modification_state")
            .database_routing(self.entry.id);
        state.modified.store(value, Ordering::Release);
    }

    /// Retire both pools immediately; future operations through any clone reconnect lazily.
    /// Checked-out connections and transactions may finish. Scope-local routing state is retained.
    pub fn disconnect(&self) {
        self.entry.disconnect();
    }

    /// Close both pools and await checked-out connections without initializing unused pools.
    /// All clones stay closed until `disconnect` or the manager's `reconnect` refreshes their pools.
    pub async fn close(&self) {
        self.entry.pools().close::<DB>().await;
    }

    /// Prepare raw SQL with positional bindings. Routing is chosen when the terminal method executes.
    /// Dynamic SQL requires SQLx's `AssertSqlSafe` after auditing it for injection vulnerabilities.
    pub fn query(&self, sql: impl sqlx::SqlSafeStr) -> Query<'static, DB> {
        Query::new(Source::Connection(self.clone()), sql)
    }

    /// Return the writer server's version string. This performs a managed query on first use.
    ///
    /// # Errors
    /// Fails on acquisition, execution or version decoding errors.
    pub async fn server_version(&self) -> Result<String>
    where
        for<'s> &'s mut DB::Connection: sqlx::Executor<'s, Database = DB>,
        DB::Arguments: sqlx::IntoArguments<DB>,
        String: for<'r> sqlx::Decode<'r, DB> + sqlx::Type<DB>,
        usize: sqlx::ColumnIndex<DB::Row>,
    {
        let sql = match DB::NAME {
            "SQLite" => "SELECT sqlite_version()",
            _ => "SELECT version()",
        };
        self.query(sql)
            .use_write_connection()
            .scalar()
            .await?
            .ok_or_else(|| Error::msg(500, "Database server returned no version"))
    }
}

impl<DB: Backend> Clone for Connection<DB> {
    fn clone(&self) -> Self {
        Self {
            entry: Arc::clone(&self.entry),
            backend: std::marker::PhantomData,
        }
    }
}

impl<DB: Backend> fmt::Debug for Connection<DB> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connection")
            .field("name", &self.entry.name)
            .field("backend", &DB::NAME)
            .finish()
    }
}
