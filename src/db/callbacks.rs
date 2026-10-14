use std::sync::{Arc, Mutex, PoisonError, Weak};

use futures_util::FutureExt;
use futures_util::future::BoxFuture;

use crate::context::Context;
use crate::{Error, Result};

type Callback = Box<dyn FnOnce() -> BoxFuture<'static, Result<()>> + Send>;

tokio::task_local! {
    static CURRENT: Option<Arc<Frame>>;
}

pub fn current() -> Option<Arc<Frame>> {
    CURRENT.try_with(Clone::clone).ok().flatten()
}

pub fn scope<F: Future>(frame: Option<Arc<Frame>>, future: F) -> impl Future<Output = F::Output> {
    CURRENT.scope(frame, future)
}

pub fn sync_scope<T>(frame: Option<Arc<Frame>>, function: impl FnOnce() -> T) -> T {
    CURRENT.sync_scope(frame, function)
}

#[derive(Clone, Copy)]
enum Status {
    Pending,
    Released,
    Committed,
    Aborted,
}

/// How a transaction finished, deciding which of its frames' callbacks run.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Committed,
    RolledBack,
    Discarded,
}

struct State {
    status: Status,
    callbacks: Vec<Callback>,
    rollback_callbacks: Vec<Callback>,
    children: Vec<Arc<Frame>>,
}

pub struct Frame {
    connection: u64,
    parent: Option<Weak<Self>>,
    enclosing: Option<Weak<Self>>,
    state: Mutex<State>,
}

impl Frame {
    fn new(connection: u64, parent: Option<Arc<Self>>) -> Result<Arc<Self>> {
        // A root transaction remembers the transaction it began in, for detecting a wait on its own pool...
        let enclosing = match parent {
            Some(_) => None,
            None => current().as_ref().map(Arc::downgrade),
        };
        let frame = Arc::new(Self {
            connection,
            parent: parent.as_ref().map(Arc::downgrade),
            enclosing,
            state: Mutex::new(State {
                status: Status::Pending,
                callbacks: Vec::new(),
                rollback_callbacks: Vec::new(),
                children: Vec::new(),
            }),
        });
        if let Some(parent) = parent {
            let mut state = parent.state.lock().unwrap_or_else(PoisonError::into_inner);
            if !matches!(state.status, Status::Pending) {
                return Err(Error::msg(500, "Cannot begin work in a completed transaction context"));
            }
            state.children.push(Arc::clone(&frame));
        }
        Ok(frame)
    }

    fn is_pending(&self) -> bool {
        matches!(
            self.state.lock().unwrap_or_else(PoisonError::into_inner).status,
            Status::Pending
        )
    }

    fn register(&self, callback: Callback, rollback: bool) -> Result<Option<Callback>> {
        let status = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if matches!(state.status, Status::Pending) {
                if rollback {
                    state.rollback_callbacks.push(callback);
                } else {
                    state.callbacks.push(callback);
                }
                return Ok(None);
            }
            state.status
        };
        match status {
            Status::Released => self
                .parent
                .as_ref()
                .and_then(Weak::upgrade)
                .ok_or_else(|| Error::msg(500, "Transaction parent is no longer available"))?
                .register(callback, rollback),
            Status::Committed if rollback => Ok(None),
            Status::Committed => Ok(Some(callback)),
            Status::Aborted => Err(Error::msg(
                500,
                "Cannot register after-commit work in a rolled-back transaction context",
            )),
            Status::Pending => unreachable!(),
        }
    }

    fn finish(&self, outcome: Outcome, level: usize) -> Vec<(usize, Callback)> {
        let (commit, callbacks, rollback_callbacks, children) = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if matches!(state.status, Status::Aborted | Status::Committed) {
                return Vec::new();
            }
            let commit =
                outcome == Outcome::Committed && (self.parent.is_none() || matches!(state.status, Status::Released));
            state.status = if commit { Status::Committed } else { Status::Aborted };
            (
                commit,
                std::mem::take(&mut state.callbacks),
                std::mem::take(&mut state.rollback_callbacks),
                std::mem::take(&mut state.children),
            )
        };
        let mut ready = Vec::new();
        // A still-pending child has not confirmed its commit, even when its parent has...
        for child in children {
            ready.extend(child.finish(outcome, level + 1));
        }
        if commit {
            ready.extend(callbacks.into_iter().map(|callback| (level, callback)));
        } else if outcome == Outcome::RolledBack {
            ready.extend(rollback_callbacks.into_iter().map(|callback| (level, callback)));
        }
        ready
    }
}

pub(super) struct Callbacks {
    pub(super) frame: Arc<Frame>,
    finished: bool,
}

impl Callbacks {
    pub(super) fn new(connection: u64, parent: Option<Arc<Frame>>) -> Result<Self> {
        Ok(Self {
            frame: Frame::new(connection, parent)?,
            finished: false,
        })
    }

    pub(super) async fn commit(mut self) -> Result<()> {
        self.finished = true;
        if self.frame.parent.is_some() {
            let mut state = self.frame.state.lock().unwrap_or_else(PoisonError::into_inner);
            if !matches!(state.status, Status::Pending) {
                return Err(AfterCommitError {
                    source: Error::msg(500, "Parent transaction completed before its child committed").into(),
                }
                .into());
            }
            state.status = Status::Released;
            return Ok(());
        }
        let callbacks = self.frame.finish(Outcome::Committed, 0);
        scope(None, async move {
            for (_, callback) in callbacks {
                callback()
                    .await
                    .map_err(|source| AfterCommitError { source: source.into() })?;
            }
            Ok(())
        })
        .await
    }

    pub(super) async fn rollback(mut self) -> Result<()> {
        self.finished = true;
        let mut callbacks = self.frame.finish(Outcome::RolledBack, 0);
        callbacks.sort_by_key(|(level, _)| std::cmp::Reverse(*level));
        scope(None, async move {
            for (_, callback) in callbacks {
                callback()
                    .await
                    .map_err(|source| AfterRollbackError { source: source.into() })?;
            }
            Ok(())
        })
        .await
    }
}

impl Drop for Callbacks {
    fn drop(&mut self) {
        if !self.finished {
            self.frame.finish(Outcome::Discarded, 0);
        }
    }
}

/// Whether this task runs inside a pending transaction of `connection`, directly or through other transactions.
pub(super) fn is_inside(connection: u64) -> bool {
    let mut frame = current();
    while let Some(transaction) = frame {
        if transaction.connection == connection && transaction.is_pending() {
            return true;
        }
        frame = transaction
            .parent
            .as_ref()
            .or(transaction.enclosing.as_ref())
            .and_then(Weak::upgrade);
    }
    false
}

/// A confirmed commit whose deferred callback failed. Database work must not be retried.
///
/// ```no_run
/// # fn example(error: laravel::Error) {
/// if error.is::<laravel::db::AfterCommitError>() {
///     tracing::error!("Data committed; deferred work needs separate recovery");
/// }
/// # }
/// ```
#[derive(Debug, thiserror::Error)]
#[error("Database transaction committed, but an after-commit callback failed: {source}")]
pub struct AfterCommitError {
    #[source]
    source: Box<dyn std::error::Error + Send + Sync>,
}

/// A completed rollback whose deferred callback failed. Database work must not be retried.
#[derive(Debug, thiserror::Error)]
#[error("Database transaction rolled back, but an after-rollback callback failed: {source}")]
pub struct AfterRollbackError {
    #[source]
    source: Box<dyn std::error::Error + Send + Sync>,
}

/// Register work for an awaited rollback of the active callback context or one of its savepoint ancestors.
///
/// The active context is chosen as for [`after_commit`]. With no pending transaction this is a no-op.
/// Successful savepoints retain their registrations until root completion. Callbacks run deepest-first,
/// FIFO within each frame, outside transaction context.
/// Drop/cancellation and uncertain commit outcomes discard callbacks rather than claiming rollback succeeded.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// laravel::db::after_rollback(|| async {
///     tracing::info!("The transaction rolled back");
///     Ok(())
/// }).await?;
/// # Ok(()) }
/// ```
///
/// # Errors
/// Rejects registration through an aborted inherited transaction context.
pub async fn after_rollback<F, Fut>(callback: F) -> Result<()>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    register_rollback(current(), callback)
}

pub(super) fn register_rollback<F, Fut>(frame: Option<Arc<Frame>>, callback: F) -> Result<()>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    defer(frame, callback, true)?;
    Ok(())
}

/// Register async work with the active transaction context, or execute immediately when none exists.
///
/// The active context is the innermost transaction whose closure or `scope` this task is running, whatever
/// its connection. A savepoint's callbacks wait for the outermost commit of its physical transaction; a
/// transaction begun on another connection inside its closure runs them at its own commit.
/// Rollback and failed attempts discard their callbacks.
/// Callback errors stop the drain after a confirmed commit; cancellation may skip remaining callbacks.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// laravel::db::after_commit(|| async {
///     tracing::info!("The transaction committed");
///     Ok(())
/// }).await?;
/// # Ok(()) }
/// ```
///
/// # Errors
/// Returns immediate callback failures or rejects registration through an aborted inherited context.
pub async fn after_commit<F, Fut>(callback: F) -> Result<()>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    register(current(), callback).await
}

pub(super) async fn register<F, Fut>(frame: Option<Arc<Frame>>, callback: F) -> Result<()>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    if let Some(callback) = defer(frame, callback, false)? {
        callback().await?;
    }
    Ok(())
}

/// Run synchronous work when `frame` commits, or now if it already has.
pub fn defer_sync(frame: Arc<Frame>, work: impl FnOnce() -> Result<()> + Send + 'static) -> Result<()> {
    match defer(Some(frame), move || std::future::ready(work()), false)? {
        Some(callback) => callback()
            .now_or_never()
            .unwrap_or_else(|| unreachable!("synchronous work completes on its first poll")),
        None => Ok(()),
    }
}

fn defer<F, Fut>(frame: Option<Arc<Frame>>, callback: F, rollback: bool) -> Result<Option<Callback>>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    let context = Context::current().map(Context::without_database_transaction);
    let callback: Callback = Box::new(move || {
        Box::pin(async move {
            match context {
                Some(context) => context.scope(async move { callback().await }).await,
                None => callback().await,
            }
        })
    });
    match frame {
        Some(frame) => frame.register(callback, rollback),
        None if rollback => Ok(None),
        None => Ok(Some(callback)),
    }
}
