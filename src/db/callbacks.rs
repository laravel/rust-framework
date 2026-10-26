use std::sync::{Arc, Mutex, PoisonError, Weak};

use futures_util::FutureExt;
use futures_util::future::BoxFuture;

use crate::context::Context;
use crate::{Error, Result};

type Callback = Box<dyn FnOnce() -> BoxFuture<'static, Result<()>> + Send>;

tokio::task_local! {
    static CURRENT: Option<Arc<Frame>>;
}

/// The innermost scoped frame, or its open savepoint when one exists. An open savepoint borrows its
/// parent mutably, so each frame has at most one pending child, and it is the last one begun.
pub fn current() -> Option<Arc<Frame>> {
    let mut frame = CURRENT.try_with(Clone::clone).ok().flatten()?;
    while let Some(child) = frame.open_child() {
        frame = child;
    }
    Some(frame)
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

struct State {
    status: Status,
    callbacks: Vec<Callback>,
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
                children: Vec::new(),
            }),
        });
        if let Some(parent) = parent {
            let mut state = parent.state.lock().unwrap_or_else(PoisonError::into_inner);
            if !matches!(state.status, Status::Pending) {
                return Err(Error::msg(500, "can't begin work in a completed transaction context"));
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

    fn open_child(&self) -> Option<Arc<Self>> {
        let child = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .children
            .last()
            .cloned()?;
        child.is_pending().then_some(child)
    }

    fn register(&self, callback: Callback) -> Result<Option<Callback>> {
        let status = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if matches!(state.status, Status::Pending) {
                state.callbacks.push(callback);
                return Ok(None);
            }
            state.status
        };
        match status {
            Status::Released => self
                .parent
                .as_ref()
                .and_then(Weak::upgrade)
                .ok_or_else(|| Error::msg(500, "transaction parent is no longer available"))?
                .register(callback),
            Status::Committed => Ok(Some(callback)),
            Status::Aborted => Err(Error::msg(
                500,
                "can't register after-commit work in a rolled-back transaction context",
            )),
            Status::Pending => unreachable!(),
        }
    }

    fn finish(&self, committed: bool) -> Vec<Callback> {
        let (commit, callbacks, children) = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if matches!(state.status, Status::Aborted | Status::Committed) {
                return Vec::new();
            }
            let commit = committed && (self.parent.is_none() || matches!(state.status, Status::Released));
            state.status = if commit { Status::Committed } else { Status::Aborted };
            (
                commit,
                std::mem::take(&mut state.callbacks),
                std::mem::take(&mut state.children),
            )
        };
        let mut ready = Vec::new();
        for child in children {
            ready.extend(child.finish(committed));
        }
        if commit {
            ready.extend(callbacks);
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
                    source: Error::msg(500, "parent transaction completed before its child committed").into(),
                }
                .into());
            }
            state.status = Status::Released;
            return Ok(());
        }
        let callbacks = self.frame.finish(true);
        scope(None, async move {
            for callback in callbacks {
                callback()
                    .await
                    .map_err(|source| AfterCommitError { source: source.into() })?;
            }
            Ok(())
        })
        .await
    }
}

impl Drop for Callbacks {
    fn drop(&mut self) {
        if !self.finished {
            self.frame.finish(false);
        }
    }
}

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
#[error("database transaction committed, but an after-commit callback failed")]
pub struct AfterCommitError {
    #[source]
    source: Box<dyn std::error::Error + Send + Sync>,
}

/// Register async work with the active transaction context, or execute immediately when none exists.
///
/// The active context is the innermost transaction whose closure or `scope` this task is running, or its
/// open savepoint, whatever its connection. A savepoint's callbacks wait for the outermost commit of its physical transaction. A
/// transaction begun on another connection inside that closure runs its callbacks at its own commit.
/// Rollback and failed attempts discard their callbacks.
/// After a confirmed commit, a callback error stops the remaining callbacks. Cancellation may also skip them.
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
    if let Some(callback) = defer(frame, callback)? {
        callback().await?;
    }
    Ok(())
}

/// Run synchronous work when `frame` commits, or now if it already has.
pub fn defer_sync(frame: Arc<Frame>, work: impl FnOnce() -> Result<()> + Send + 'static) -> Result<()> {
    match defer(Some(frame), move || std::future::ready(work()))? {
        Some(callback) => callback()
            .now_or_never()
            .unwrap_or_else(|| unreachable!("synchronous work completes on its first poll")),
        None => Ok(()),
    }
}

fn defer<F, Fut>(frame: Option<Arc<Frame>>, callback: F) -> Result<Option<Callback>>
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
        Some(frame) => frame.register(callback),
        None => Ok(Some(callback)),
    }
}
