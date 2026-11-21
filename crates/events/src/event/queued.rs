//! Queued listeners: listeners that a queue worker runs later, from the event stored as a job.

use std::fmt;
use std::future::Future;
use std::ops::Deref;
use std::sync::Arc;

use serde_json::Value;

use super::{Event, Listener};
use crate::queue::__queueable::ModelRows;
use crate::queue::{Attempt, Job, JobOptions, MiddlewareGroup, Queueable};
use crate::time::Moment;
use crate::{Error, Result};

/// A listener that the queue runs, rather than the dispatch that raised its event.
///
/// [`#[listener(queued)]`](macro@super::listener) implements it, from an async function or
/// from an impl with a `handle` function. Dispatching the event pushes a [`Queued`] job holding
/// the event, and a worker runs [`handle`](Self::handle) with a copy restored from the queue. The
/// event derives [`Queueable`](derive@crate::queue::Queueable), so the queue stores its model
/// fields as their keys. [`Created<M>`](crate::model::Created) and
/// [`Updated<M>`](crate::model::Updated) are queueable too.
///
/// If the connection can't take the job, the dispatch returns the connection's error. On the
/// `sync` connection, the listener runs in the dispatch, and its error fails the dispatch.
/// Inside a database transaction, the job waits for the commit, so these errors return from the
/// transaction as [`AfterCommitError`](crate::db::AfterCommitError) instead.
pub trait QueuedListener: Send + Sync + 'static {
    /// The event this listener handles.
    type Event: Queueable;

    /// The name the queue stores the listener's job under. `#[listener(queued)]` sets it to the
    /// listener's path, unless its `name = ".."` option gives another.
    const NAME: &'static str;

    /// The job's queue, retries and timeout. Defaults to [`JobOptions::new`].
    #[must_use]
    fn options() -> JobOptions {
        JobOptions::new()
    }

    /// The connection to push to, or `None` for the default connection.
    #[must_use]
    fn connection() -> Option<&'static str> {
        None
    }

    /// How long to keep the job from running after it's pushed, or `None` to run it when a
    /// worker is free.
    #[must_use]
    fn delay() -> Option<Moment> {
        None
    }

    /// Whether to queue the listener for this event. When it returns `false`, the listener
    /// doesn't run. It runs before the job is pushed, so inside a database transaction it runs
    /// once the transaction commits.
    #[must_use]
    fn should_queue(event: &Self::Event) -> bool {
        let _ = event;
        true
    }

    /// The middleware each attempt runs `handle` inside, the first outermost. Defaults to none.
    #[must_use]
    fn middleware(event: &Self::Event) -> MiddlewareGroup {
        let _ = event;
        MiddlewareGroup::new()
    }

    /// What tells this listener's debounced jobs apart, when its options set `debounce_for`, as
    /// [`Job::debounce_id`] describes. Defaults to an empty ID, so every job shares one.
    #[must_use]
    fn debounce_id(event: &Self::Event) -> String {
        let _ = event;
        String::new()
    }

    /// Handle the event on the worker.
    ///
    /// An error fails the attempt, and the worker retries the job or fails it for good, as for
    /// any job.
    fn handle(event: Event<Self::Event>, attempt: &Attempt) -> impl Future<Output = Result<()>> + Send;

    /// Clean up once the job has failed for good, with a copy of the event restored from the
    /// queue.
    fn failed(event: Event<Self::Event>, error: &Error, attempt: &Attempt) -> impl Future<Output = Result<()>> + Send {
        let _ = (event, error, attempt);
        async { Ok(()) }
    }
}

/// The job a [queued listener](QueuedListener) pushes: the listener's event, waiting for a
/// worker.
///
/// It dereferences to the event, so queue fake assertions and [`app.job(..)`] read the event's
/// fields directly:
///
/// ```no_run
/// use laravel::event::{Event, Queued, listener};
/// # #[derive(laravel::event::Event, laravel::queue::Queueable)]
/// # pub struct OrderPlaced { pub order_id: i64 }
///
/// #[listener(queued)]
/// async fn send_receipt(event: Event<OrderPlaced>) {}
///
/// # fn example() {
/// let queue = laravel::queue::fake();
/// // ...
/// queue.assert_pushed_where::<Queued<send_receipt>>(|job| job.order_id == 42);
/// # }
/// ```
///
/// [`app.job(..)`]: crate::testing::RunsJobs::job
pub struct Queued<L: QueuedListener> {
    event: Event<L::Event>,
}

impl<L: QueuedListener> Queued<L> {
    /// The listener's job for this event, such as to run it with
    /// [`app.job(..)`](crate::testing::RunsJobs::job) in a test.
    pub fn new(event: L::Event) -> Self {
        Self {
            event: Event(Arc::new(event)),
        }
    }
}

impl<L: QueuedListener> Deref for Queued<L> {
    type Target = L::Event;

    fn deref(&self) -> &L::Event {
        &self.event
    }
}

impl<L: QueuedListener> Clone for Queued<L> {
    fn clone(&self) -> Self {
        Self {
            event: self.event.clone(),
        }
    }
}

impl<L: QueuedListener> fmt::Debug for Queued<L>
where
    L::Event: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Queued").field(&*self.event).finish()
    }
}

impl<L: QueuedListener> Queueable for Queued<L> {
    fn __store(&self, rows: &mut ModelRows) -> Result<Value> {
        self.event.__store(rows)
    }

    fn __assemble(stored: Value, rows: &ModelRows) -> Result<Self> {
        L::Event::__assemble(stored, rows).map(Self::new)
    }

    async fn __restore(stored: Value) -> Result<Self> {
        L::Event::__restore(stored).await.map(Self::new)
    }
}

impl<L: QueuedListener> Job for Queued<L> {
    const NAME: &'static str = L::NAME;

    fn options() -> JobOptions {
        L::options()
    }

    fn middleware(&self) -> MiddlewareGroup {
        L::middleware(&self.event)
    }

    fn debounce_id(&self) -> String {
        L::debounce_id(&self.event)
    }

    fn handle(self, attempt: &Attempt) -> impl Future<Output = Result<()>> + Send {
        L::handle(self.event, attempt)
    }

    fn failed(self, error: &Error, attempt: &Attempt) -> impl Future<Output = Result<()>> + Send {
        L::failed(self.event, error, attempt)
    }
}

/// Infers [`Listener`] for queued listeners, apart from listener functions.
#[doc(hidden)]
#[derive(Debug)]
pub enum __Queued {}

impl<L: QueuedListener> Listener<L::Event, __Queued> for L {
    fn call(&self, event: Event<L::Event>) -> impl Future<Output = Result<()>> + Send {
        push::<L>(event)
    }
}

pub(super) async fn push<L: QueuedListener>(event: Event<L::Event>) -> Result<()> {
    if !L::should_queue(&event) {
        return Ok(());
    }

    let mut dispatch = crate::queue::dispatch(Queued::<L> { event });
    if let Some(connection) = L::connection() {
        dispatch = dispatch.on_connection(connection);
    }
    if let Some(delay) = L::delay() {
        dispatch = dispatch.delay(delay);
    }

    dispatch.await.map(drop)
}
