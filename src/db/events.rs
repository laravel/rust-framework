//! Observations of managed database operations. Listener failures are reported, not returned as database errors.

use std::panic::AssertUnwindSafe;

use futures_util::FutureExt;

use super::QueryInfo;

/// A successful managed query, with the same binding redaction policy as diagnostics.
#[derive(Clone, Debug)]
pub struct QueryExecuted {
    /// Owned execution metadata; values appear only for explicitly visible bindings.
    pub query: QueryInfo,
}

/// A logical managed wrapper has been configured, not a physical socket opened.
#[derive(Clone, Debug)]
pub struct ConnectionEstablished {
    /// Logical connection name, without credentials or endpoint configuration.
    pub connection: String,
    /// Native driver name.
    pub driver: &'static str,
}

/// A transaction or savepoint successfully began.
#[derive(Clone, Debug)]
pub struct TransactionBeginning {
    /// Logical connection name.
    pub connection: String,
    /// Native driver name.
    pub driver: &'static str,
    /// Nesting level of the newly opened scope (one for a root).
    pub level: usize,
}

/// A valid transaction is about to attempt commit or savepoint release.
#[derive(Clone, Debug)]
pub struct TransactionCommitting {
    /// Logical connection name.
    pub connection: String,
    /// Native driver name.
    pub driver: &'static str,
    /// Nesting level being committed.
    pub level: usize,
}

/// Commit or savepoint release succeeded; this does not imply an outer transaction committed.
#[derive(Clone, Debug)]
pub struct TransactionCommitted {
    /// Logical connection name.
    pub connection: String,
    /// Native driver name.
    pub driver: &'static str,
    /// Nesting level that completed.
    pub level: usize,
}

/// An awaited rollback was confirmed, not a rollback queued by drop or cancellation.
#[derive(Clone, Debug)]
pub struct TransactionRolledBack {
    /// Logical connection name.
    pub connection: String,
    /// Native driver name.
    pub driver: &'static str,
    /// Nesting level that rolled back.
    pub level: usize,
}

pub(super) async fn observe<E: Send + Sync + 'static>(event: impl FnOnce() -> E) {
    if crate::context::Context::current().is_none() {
        return;
    }
    let result = AssertUnwindSafe(crate::event::dispatch_observed(event))
        .catch_unwind()
        .await
        .unwrap_or_else(|panic| Err(crate::exceptions::panic::into_error(&*panic)));
    if let Err(error) = result {
        crate::report(error);
    }
}
