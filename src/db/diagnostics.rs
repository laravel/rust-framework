use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::Result;

use super::{Backend, Connection, DatabaseManager, Entry};

/// A binding's Rust type and optionally disclosed diagnostic value. Values are redacted by default.
#[derive(Clone, Debug)]
pub struct Binding {
    /// Rust type supplied to the native `SQLx` encoder.
    pub type_name: &'static str,
    /// Debug representation, present only for an explicit `bind_visible` call.
    pub value: Option<String>,
}

/// Execution metadata for query listeners and query-error context.
#[derive(Clone, Debug)]
pub struct QueryInfo {
    /// Logical connection name.
    pub connection: String,
    /// Native driver name.
    pub driver: &'static str,
    /// SQL with its original placeholders. Never includes interpolated values.
    pub sql: String,
    /// Binding metadata in positional order.
    pub bindings: Vec<Binding>,
    /// Whether this is a read-routed operation. Writer overrides and transactions still take precedence.
    pub read: bool,
    /// Time executing SQL, excluding pool acquisition.
    pub elapsed: Duration,
}

impl QueryInfo {
    /// A native error, with this query as its context.
    #[track_caller]
    pub(super) fn error(&self, error: sqlx::Error) -> crate::Error {
        anyhow::Error::new(error).context(self.clone()).into()
    }
}

impl std::fmt::Display for QueryInfo {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Database query on `{}` ({}): {}",
            self.connection, self.driver, self.sql
        )
    }
}

type Listener = Arc<dyn Fn(&QueryInfo) + Send + Sync>;
type Before = Arc<dyn Fn(&QueryInfo) -> Result<()> + Send + Sync>;
type BeforeTransaction = Arc<dyn Fn(&str, usize) -> Result<()> + Send + Sync>;

#[derive(Default)]
struct Hooks {
    listeners: Vec<Listener>,
    before: Vec<Before>,
    before_transaction: Vec<BeforeTransaction>,
}

#[derive(Default)]
pub(super) struct Diagnostics(Mutex<Hooks>);

impl Diagnostics {
    fn hooks(&self) -> MutexGuard<'_, Hooks> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn listen(&self, callback: impl Fn(&QueryInfo) + Send + Sync + 'static) {
        self.hooks().listeners.push(Arc::new(callback));
    }

    fn before(&self, callback: impl Fn(&QueryInfo) -> Result<()> + Send + Sync + 'static) {
        self.hooks().before.push(Arc::new(callback));
    }

    fn before_transaction(&self, callback: impl Fn(&str, usize) -> Result<()> + Send + Sync + 'static) {
        self.hooks().before_transaction.push(Arc::new(callback));
    }
}

impl Entry {
    pub(super) fn before_transaction(&self, level: usize) -> Result<()> {
        for callback in self.hooks(|hooks| &hooks.before_transaction) {
            callback(&self.name, level)?;
        }
        Ok(())
    }

    pub(super) fn before_query(&self, info: &QueryInfo) -> Result<()> {
        for callback in self.hooks(|hooks| &hooks.before) {
            callback(info)?;
        }
        Ok(())
    }

    pub(super) async fn record_query(&self, info: &QueryInfo) {
        for listener in self.hooks(|hooks| &hooks.listeners) {
            listener(info);
        }
        super::events::observe(|| super::events::QueryExecuted { query: info.clone() }).await;
    }

    fn hooks<T: Clone>(&self, select: impl Fn(&Hooks) -> &Vec<T>) -> Vec<T> {
        // Clone the manager's and then the connection's hooks out, so a hook can register another...
        [&self.global_diagnostics, &self.diagnostics]
            .into_iter()
            .flat_map(|diagnostics| select(&diagnostics.hooks()).clone())
            .collect()
    }
}

impl DatabaseManager {
    /// Guard begins/savepoints on all connections, receiving the name and current physical nesting level.
    pub fn before_starting_transaction(&self, callback: impl Fn(&str, usize) -> Result<()> + Send + Sync + 'static) {
        self.diagnostics.before_transaction(callback);
    }

    /// Observe successful managed queries on every connection, without exposing binding values by default.
    ///
    /// ```no_run
    /// # fn example(manager: &laravel::db::DatabaseManager) {
    /// manager.listen(|query| {
    ///     tracing::debug!(connection = %query.connection, sql = %query.sql, elapsed = ?query.elapsed);
    /// });
    /// # }
    /// ```
    pub fn listen(&self, callback: impl Fn(&QueryInfo) + Send + Sync + 'static) {
        self.diagnostics.listen(callback);
    }

    /// Run a synchronous guard before acquisition/execution on every managed connection.
    /// Returning an error prevents execution. Guards run outside framework locks.
    pub fn before_executing(&self, callback: impl Fn(&QueryInfo) -> Result<()> + Send + Sync + 'static) {
        self.diagnostics.before(callback);
    }
}

impl<DB: Backend> Connection<DB> {
    /// Guard each begin/savepoint before SQL is sent, receiving the name and current physical nesting level.
    pub fn before_starting_transaction(&self, callback: impl Fn(&str, usize) -> Result<()> + Send + Sync + 'static) {
        self.entry.diagnostics.before_transaction(callback);
    }

    /// Observe successful managed queries on this logical connection.
    pub fn listen(&self, callback: impl Fn(&QueryInfo) + Send + Sync + 'static) {
        self.entry.diagnostics.listen(callback);
    }

    /// Guard managed queries on this logical connection before acquisition/execution.
    pub fn before_executing(&self, callback: impl Fn(&QueryInfo) -> Result<()> + Send + Sync + 'static) {
        self.entry.diagnostics.before(callback);
    }
}

/// Whether a managed or native `SQLx` error represents a unique-constraint violation.
#[must_use]
pub fn is_unique_violation(error: &crate::Error) -> bool {
    matches!(error.downcast_ref::<sqlx::Error>(), Some(sqlx::Error::Database(error)) if error.is_unique_violation())
}

/// Whether native error codes indicate a broken connection. Authentication and SQL errors do not qualify.
#[must_use]
pub fn is_lost_connection(error: &crate::Error) -> bool {
    match error.downcast_ref::<sqlx::Error>() {
        Some(sqlx::Error::Io(error)) => matches!(
            error.kind(),
            std::io::ErrorKind::UnexpectedEof
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::NotConnected
        ),
        Some(sqlx::Error::Database(error)) => {
            is_lost_mysql_connection(error.as_ref())
                || error
                    .code()
                    .is_some_and(|code| code.starts_with("08") || matches!(code.as_ref(), "57P01" | "57P02" | "57P03"))
        }
        _ => false,
    }
}

/// Whether MySQL closed an idle connection, which it reports with the generic `HY000` state.
#[cfg(feature = "database-mysql")]
fn is_lost_mysql_connection(error: &dyn sqlx::error::DatabaseError) -> bool {
    // 4031 is ER_CLIENT_INTERACTION_TIMEOUT; other lost connections surface as I/O errors or 08 states...
    error
        .try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>()
        .is_some_and(|error| error.number() == 4031)
}

#[cfg(not(feature = "database-mysql"))]
fn is_lost_mysql_connection(_: &dyn sqlx::error::DatabaseError) -> bool {
    false
}
