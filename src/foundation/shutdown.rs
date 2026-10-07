//! The server's shutdown, as responses that never finish on their own see
//! it.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::{Notify, watch};

/// How far the server is in stopping. Responses that never finish on their
/// own, such as event streams, end when it begins, rather than holding up a
/// deploy for the whole grace period; requests still running when the grace
/// period is over are cut off.
#[derive(Debug)]
pub(crate) struct Shutdown {
    stage: watch::Sender<Stage>,
    background: Arc<BackgroundWork>,
}

#[derive(Debug, Default)]
struct BackgroundWork {
    active: AtomicUsize,
    finished: Notify,
}

/// Keeps admitted background work in the server's graceful shutdown.
pub(crate) struct Background(Arc<BackgroundWork>);

impl Drop for Background {
    fn drop(&mut self) {
        if self.0.active.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.finished.notify_waiters();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    Running,
    Stopping,
    CutOff,
}

impl Shutdown {
    pub(crate) fn new() -> Self {
        Self {
            stage: watch::Sender::new(Stage::Running),
            background: Arc::default(),
        }
    }

    /// Admit work before shutdown begins. Increment first so shutdown cannot
    /// observe an empty registry while a new task is being admitted.
    pub(crate) fn background(&self) -> Option<Background> {
        self.background.active.fetch_add(1, Ordering::AcqRel);
        let work = Background(Arc::clone(&self.background));
        if *self.stage.borrow() == Stage::Running {
            Some(work)
        } else {
            None
        }
    }

    /// Wait for admitted background work, including tasks dropped before polling.
    pub(crate) async fn background_finished(&self) {
        loop {
            let notified = self.background.finished.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.background.active.load(Ordering::Acquire) == 0 {
                return;
            }
            notified.await;
        }
    }

    /// Whether stopping has begun.
    pub(crate) fn is_stopping(&self) -> bool {
        *self.stage.borrow() >= Stage::Stopping
    }

    /// Begin to stop.
    pub(crate) fn begin(&self) {
        self.stage.send_if_modified(|stage| advance(stage, Stage::Stopping));
    }

    /// Cut off the requests still running.
    pub(crate) fn cut_off(&self) {
        self.stage.send_if_modified(|stage| advance(stage, Stage::CutOff));
    }

    /// Resolves once the server begins to stop, or the application is gone.
    pub(crate) fn begun(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut stage = self.stage.subscribe();
        async move {
            let _ = stage.wait_for(|stage| *stage >= Stage::Stopping).await;
        }
    }

    /// Resolves once requests still running are cut off. Unlike
    /// [`Shutdown::begun`], it never resolves once the application is gone,
    /// since a request may outlive the application it was sent to.
    pub(crate) fn cutting_off(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut stage = self.stage.subscribe();
        async move {
            if stage.wait_for(|stage| *stage == Stage::CutOff).await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }
}

fn advance(stage: &mut Stage, to: Stage) -> bool {
    let advanced = *stage < to;
    if advanced {
        *stage = to;
    }
    advanced
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;

    #[tokio::test]
    async fn shutdown_waits_for_the_last_background_task() {
        let shutdown = Shutdown::new();
        let first = shutdown.background().unwrap();
        let second = shutdown.background().unwrap();
        shutdown.begin();
        assert!(shutdown.background().is_none());
        let waiting = shutdown.background_finished();
        tokio::pin!(waiting);
        assert!(waiting.as_mut().now_or_never().is_none());
        drop(first);
        assert!(waiting.as_mut().now_or_never().is_none());
        drop(second);
        assert!(waiting.as_mut().now_or_never().is_some());
    }
}
