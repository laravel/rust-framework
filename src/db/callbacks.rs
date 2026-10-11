use std::sync::{Arc, Mutex, PoisonError, Weak};

use futures_util::future::BoxFuture;

use crate::context::Context;
use crate::{Error, Result};

pub(crate) type Callback = Box<dyn FnOnce() -> BoxFuture<'static, Result<()>> + Send>;

tokio::task_local! {
    static CURRENT: Option<Arc<Frame>>;
}

pub(crate) fn current() -> Option<Arc<Frame>> {
    CURRENT.try_with(Clone::clone).ok().flatten()
}

pub(crate) async fn scope<F: Future>(frame: Option<Arc<Frame>>, future: F) -> F::Output {
    CURRENT.scope(frame, future).await
}

pub(crate) fn sync_scope<T>(frame: Option<Arc<Frame>>, function: impl FnOnce() -> T) -> T {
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

pub(crate) struct Frame {
    parent: Option<Weak<Frame>>,
    state: Mutex<State>,
}

impl Frame {
    fn new(parent: Option<Arc<Self>>) -> Result<Arc<Self>> {
        let frame = Arc::new(Self {
            parent: parent.as_ref().map(Arc::downgrade),
            state: Mutex::new(State {
                status: Status::Pending,
                callbacks: Vec::new(),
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
                .ok_or_else(|| Error::msg(500, "Transaction parent is no longer available"))?
                .register(callback),
            Status::Committed => Ok(Some(callback)),
            Status::Aborted => Err(Error::msg(
                500,
                "Cannot register after-commit work in a rolled-back transaction context",
            )),
            Status::Pending => unreachable!(),
        }
    }

    fn finish(&self, commit: bool, root: bool) -> Vec<Callback> {
        let (commit, callbacks, children) = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if matches!(state.status, Status::Aborted | Status::Committed) {
                return Vec::new();
            }
            let commit = commit && (root || matches!(state.status, Status::Released));
            state.status = if commit { Status::Committed } else { Status::Aborted };
            (
                commit,
                std::mem::take(&mut state.callbacks),
                std::mem::take(&mut state.children),
            )
        };
        let mut ready = Vec::new();
        // A still-pending child has not confirmed its commit, even when its parent has...
        for child in children {
            ready.extend(child.finish(commit, false));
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
    pub(super) fn new(parent: Option<Arc<Frame>>) -> Result<Self> {
        Ok(Self {
            frame: Frame::new(parent)?,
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
        let callbacks = self.frame.finish(true, true);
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
            self.frame.finish(false, true);
        }
    }
}

/// A confirmed commit whose deferred callback failed. Database work must not be retried.
///
/// ```no_run
/// # fn example(error: laravel::Error) {
/// if error.is::<laravel::db::AfterCommitError>() {
///     tracing::error!("Data committed; deferred work needs separate recovery");
/// }
/// # }
#[derive(Debug, thiserror::Error)]
#[error("Database transaction committed, but an after-commit callback failed: {source}")]
pub struct AfterCommitError {
    #[source]
    source: Box<dyn std::error::Error + Send + Sync>,
}

/// Register async work with the active transaction context, or execute immediately when none exists.
/// Nested callbacks wait for the outermost commit. Rollback and failed attempts discard their callbacks.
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
    if let Some(callback) = defer(frame, callback)? {
        callback().await?;
    }
    Ok(())
}

pub(crate) fn defer<F, Fut>(frame: Option<Arc<Frame>>, callback: F) -> Result<Option<Callback>>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    let context = Context::current().map(|context| context.without_database_transaction());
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
