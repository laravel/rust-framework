use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::Result;

use super::{Backend, Connection, DatabaseManager, Entry};

/// A binding's Rust type and optionally disclosed diagnostic value. Values are redacted by default.
#[derive(Clone, Debug)]
pub struct Binding {
    /// Rust type supplied to the native SQLx encoder.
    pub type_name: &'static str,
    /// Debug representation, present only for an explicit `bind_visible` call.
    pub value: Option<String>,
}

/// Execution metadata for query listeners, logs and query-error context.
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
    /// Time executing SQL, excluding pool acquisition. Zero for pretend queries.
    pub elapsed: Duration,
    /// Whether execution was skipped by a pretend scope.
    pub pretending: bool,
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

struct Threshold {
    duration: Duration,
    callback: Listener,
}

#[derive(Default)]
struct Hooks {
    listeners: Vec<Listener>,
    before: Vec<Before>,
    before_transaction: Vec<BeforeTransaction>,
    thresholds: Vec<Arc<Threshold>>,
}

#[derive(Default)]
pub(super) struct Diagnostics(Mutex<Hooks>);

impl Diagnostics {
    fn listen(&self, callback: impl Fn(&QueryInfo) + Send + Sync + 'static) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .listeners
            .push(Arc::new(callback));
    }

    fn before(&self, callback: impl Fn(&QueryInfo) -> Result<()> + Send + Sync + 'static) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .before
            .push(Arc::new(callback));
    }

    fn threshold(&self, duration: Duration, callback: impl Fn(&QueryInfo) + Send + Sync + 'static) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .thresholds
            .push(Arc::new(Threshold {
                duration,
                callback: Arc::new(callback),
            }));
    }
}

#[derive(Default)]
struct Recorded {
    logging: bool,
    log: Vec<QueryInfo>,
    elapsed: Duration,
    fired: HashSet<usize>,
}

#[derive(Default)]
pub(super) struct Observation(Mutex<Recorded>);

impl Entry {
    pub(super) fn before_transaction(&self, level: usize) -> Result<()> {
        let callbacks = [&self.global_diagnostics, &self.diagnostics]
            .into_iter()
            .flat_map(|diagnostics| {
                diagnostics
                    .0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .before_transaction
                    .clone()
            })
            .collect::<Vec<_>>();
        for callback in callbacks {
            callback(&self.name, level)?;
        }
        Ok(())
    }

    pub(super) fn observation(&self) -> Arc<Observation> {
        self.routing().map_or_else(
            || Arc::clone(&self.fallback_observation),
            |state| Arc::clone(&state.observation),
        )
    }

    pub(super) fn before_query(&self, info: &QueryInfo) -> Result<()> {
        let callbacks = [&self.global_diagnostics, &self.diagnostics]
            .into_iter()
            .flat_map(|diagnostics| {
                diagnostics
                    .0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .before
                    .clone()
            })
            .collect::<Vec<_>>();
        for callback in callbacks {
            callback(info)?;
        }
        Ok(())
    }

    pub(super) fn record_query(&self, info: &QueryInfo) {
        let mut listeners = Vec::new();
        let mut thresholds = Vec::new();
        for diagnostics in [&self.global_diagnostics, &self.diagnostics] {
            let hooks = diagnostics.0.lock().unwrap_or_else(PoisonError::into_inner);
            listeners.extend(hooks.listeners.iter().cloned());
            thresholds.extend(hooks.thresholds.iter().cloned());
        }
        let observation = self.observation();
        let fired = {
            let mut recorded = observation.0.lock().unwrap_or_else(PoisonError::into_inner);
            recorded.elapsed += info.elapsed;
            if recorded.logging {
                recorded.log.push(info.clone());
            }
            thresholds
                .into_iter()
                .filter(|threshold| {
                    recorded.elapsed > threshold.duration && recorded.fired.insert(Arc::as_ptr(threshold) as usize)
                })
                .collect::<Vec<_>>()
        };
        for listener in listeners {
            listener(info);
        }
        for threshold in fired {
            (threshold.callback)(info);
        }
    }
}

impl DatabaseManager {
    /// Guard begins/savepoints on all connections, receiving the name and current physical nesting level.
    pub fn before_starting_transaction(&self, callback: impl Fn(&str, usize) -> Result<()> + Send + Sync + 'static) {
        self.diagnostics
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .before_transaction
            .push(Arc::new(callback));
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

    /// Observe cumulative query time once per logical connection in each application scope.
    pub fn when_querying_for_longer_than(
        &self,
        duration: Duration,
        callback: impl Fn(&QueryInfo) + Send + Sync + 'static,
    ) {
        self.diagnostics.threshold(duration, callback);
    }
}

impl<DB: Backend> Connection<DB> {
    /// Guard each begin/savepoint before SQL is sent, receiving the name and current physical nesting level.
    pub fn before_starting_transaction(&self, callback: impl Fn(&str, usize) -> Result<()> + Send + Sync + 'static) {
        self.entry
            .diagnostics
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .before_transaction
            .push(Arc::new(callback));
    }

    /// Observe successful managed queries on this logical connection.
    pub fn listen(&self, callback: impl Fn(&QueryInfo) + Send + Sync + 'static) {
        self.entry.diagnostics.listen(callback);
    }

    /// Guard managed queries on this logical connection before acquisition/execution.
    pub fn before_executing(&self, callback: impl Fn(&QueryInfo) -> Result<()> + Send + Sync + 'static) {
        self.entry.diagnostics.before(callback);
    }

    /// Invoke a callback once when this scope's accumulated query time exceeds the threshold.
    pub fn when_querying_for_longer_than(
        &self,
        duration: Duration,
        callback: impl Fn(&QueryInfo) + Send + Sync + 'static,
    ) {
        self.entry.diagnostics.threshold(duration, callback);
    }

    /// Enable or disable this scope's in-memory query log. Outside context, state belongs to the handle's entry.
    pub fn enable_query_log(&self, enabled: bool) {
        self.entry
            .observation()
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .logging = enabled;
    }

    /// Whether the query log is enabled in the current scope.
    pub fn logging(&self) -> bool {
        self.entry
            .observation()
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .logging
    }

    /// Return an independent copy of this scope's query log.
    pub fn query_log(&self) -> Vec<QueryInfo> {
        self.entry
            .observation()
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .log
            .clone()
    }

    /// Clear this scope's recorded queries, retaining its logging setting and cumulative time.
    pub fn flush_query_log(&self) {
        self.entry
            .observation()
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .log
            .clear();
    }

    /// Total execution time of successful managed queries in this scope.
    pub fn total_query_duration(&self) -> Duration {
        self.entry
            .observation()
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .elapsed
    }

    /// Reset accumulated time without changing which cumulative-time handlers have fired.
    pub fn reset_query_duration(&self) {
        self.entry
            .observation()
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .elapsed = Duration::ZERO;
    }

    /// Allow cumulative-time handlers to fire again without resetting accumulated time.
    pub fn rearm_query_duration_handlers(&self) {
        self.entry
            .observation()
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .fired
            .clear();
    }
}

/// Whether a managed or native SQLx error represents a unique-constraint violation.
pub fn is_unique_violation(error: &crate::Error) -> bool {
    matches!(error.downcast_ref::<sqlx::Error>(), Some(sqlx::Error::Database(error)) if error.is_unique_violation())
}

/// Whether native error codes indicate a broken connection. Authentication and SQL errors do not qualify.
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
        Some(sqlx::Error::Database(error)) => error.code().is_some_and(|code| {
            code.starts_with("08") || matches!(code.as_ref(), "57P01" | "57P02" | "57P03" | "2006" | "2013" | "2055")
        }),
        _ => false,
    }
}
