use std::sync::{Arc, Mutex, PoisonError};

use crate::Result;

use super::{Backend, Connection, QueryInfo};

#[derive(Clone)]
struct Scope {
    id: u64,
    execute: bool,
    log: Arc<Mutex<Vec<QueryInfo>>>,
}

tokio::task_local! {
    static CURRENT: Vec<Scope>;
}

fn current(id: u64) -> Option<Scope> {
    CURRENT
        .try_with(|scopes| scopes.iter().rev().find(|scope| scope.id == id).cloned())
        .ok()
        .flatten()
}

pub(super) fn active(id: u64) -> bool {
    current(id).is_some_and(|scope| !scope.execute)
}

pub(super) fn record(id: u64, info: &QueryInfo) {
    if let Some(scope) = current(id) {
        scope
            .log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(info.clone());
    }
}

impl<DB: Backend> Connection<DB> {
    /// Collect queries on this logical connection without acquisition or SQL execution.
    /// Applies to this task, not spawned tasks or native SQLx access. Nested scopes are isolated.
    /// Reads return empty results, writes return zero/default native results, and sticky state is unchanged.
    /// Transaction lifecycle operations are not simulated; do not begin transactions inside pretend.
    ///
    /// ```no_run
    /// # #[cfg(feature = "database-sqlite")]
    /// # async fn example(connection: laravel::db::Connection<laravel::db::sqlx::Sqlite>) -> laravel::Result<()> {
    /// let log = connection.pretend(async {
    ///     connection.query("DELETE FROM users WHERE id = ?").bind(42_i64).delete().await?;
    ///     Ok(())
    /// }).await?;
    /// assert!(log[0].pretending);
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Returns the future's failure, including binding and before-execution guard failures.
    pub async fn pretend<T>(&self, future: impl Future<Output = Result<T>>) -> Result<Vec<QueryInfo>> {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut scopes = CURRENT.try_with(Clone::clone).unwrap_or_default();
        scopes.push(Scope {
            id: self.entry.id,
            execute: false,
            log: Arc::clone(&log),
        });
        CURRENT.scope(scopes, future).await?;
        let result = std::mem::take(&mut *log.lock().unwrap_or_else(PoisonError::into_inner));
        Ok(result)
    }

    /// Temporarily execute real managed queries within pretend, retaining them in its collected log.
    /// Restoration is task-local and automatic on error, panic or cancellation.
    pub async fn without_pretending<F: Future>(&self, future: F) -> F::Output {
        let mut scopes = CURRENT.try_with(Clone::clone).unwrap_or_default();
        if let Some(scope) = scopes.iter_mut().rev().find(|scope| scope.id == self.entry.id) {
            scope.execute = true;
        }
        CURRENT.scope(scopes, future).await
    }
}
