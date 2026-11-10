use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::{Notify, watch};

#[derive(Debug)]
pub struct Shutdown {
    stage: watch::Sender<Stage>,
    background: Arc<BackgroundWork>,
}

#[derive(Debug, Default)]
struct BackgroundWork {
    active: AtomicUsize,
    finished: Notify,
}

pub struct Background(Arc<BackgroundWork>);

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
    Draining,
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

    /// Admit work before shutdown begins.
    pub(crate) fn background(&self) -> Option<Background> {
        self.admit_before(Stage::Stopping)
    }

    /// Admit work that must finish because what it follows already happened, such as callbacks
    /// for a committed transaction. Unlike [`Shutdown::background`], this admits work while
    /// shutdown waits for requests in progress, since one of them may commit; only the cut-off
    /// refuses it.
    #[cfg(feature = "database")]
    pub(crate) fn committed(&self) -> Option<Background> {
        self.admit_before(Stage::CutOff)
    }

    /// Increment first so shutdown cannot observe an empty registry while a new task is being admitted.
    fn admit_before(&self, stage: Stage) -> Option<Background> {
        self.background.active.fetch_add(1, Ordering::AcqRel);
        let work = Background(Arc::clone(&self.background));
        let admitted = *self.stage.borrow() < stage;

        admitted.then_some(work)
    }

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

    /// Tell readiness checks the server is about to stop, while it still serves every request.
    pub(crate) fn drain(&self) {
        self.stage.send_if_modified(|stage| advance(stage, Stage::Draining));
    }

    pub(crate) fn is_draining(&self) -> bool {
        *self.stage.borrow() >= Stage::Draining
    }

    pub(crate) fn begin(&self) {
        self.stage.send_if_modified(|stage| advance(stage, Stage::Stopping));
    }

    pub(crate) fn is_stopping(&self) -> bool {
        *self.stage.borrow() >= Stage::Stopping
    }

    pub(crate) fn cut_off(&self) {
        self.stage.send_if_modified(|stage| advance(stage, Stage::CutOff));
    }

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

    #[test]
    fn draining_admits_background_work_until_shutdown_begins() {
        let shutdown = Shutdown::new();
        shutdown.drain();
        assert!(shutdown.is_draining());
        assert!(!shutdown.is_stopping());
        assert!(shutdown.background().is_some());

        shutdown.begin();
        assert!(shutdown.background().is_none());
    }

    #[cfg(feature = "database")]
    #[tokio::test]
    async fn committed_work_is_admitted_until_the_cut_off() {
        let shutdown = Shutdown::new();
        shutdown.begin();
        let committed = shutdown
            .committed()
            .expect("work for a commit made while stopping is admitted");
        let waiting = shutdown.background_finished();
        tokio::pin!(waiting);
        assert!(waiting.as_mut().now_or_never().is_none());
        drop(committed);
        assert!(waiting.as_mut().now_or_never().is_some());

        shutdown.cut_off();
        assert!(shutdown.committed().is_none());
    }
}
