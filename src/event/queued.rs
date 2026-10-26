//! Queued listeners: listeners that a queue worker runs later, from the event stored as a job.

use std::fmt;
use std::future::Future;
use std::ops::Deref;
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::{Event, Listener};
use crate::queue::{Attempt, Delay, Job, JobOptions, MiddlewareGroup};
use crate::{Error, Result};

/// A listener that the queue runs, rather than the dispatch that raised its event.
///
/// [`#[listener(queued)]`](macro@super::listener) implements it, from an async function or
/// from an impl with a `handle` function. Dispatching the event pushes a [`Queued`] job holding
/// the event, and a worker runs [`handle`](Self::handle) with a copy decoded from the queue. The
/// event is stored as JSON, so it must be `Serialize` and `Deserialize`.
pub trait QueuedListener: Send + Sync + 'static {
    /// The event this listener handles.
    type Event: Serialize + DeserializeOwned + Send + Sync + 'static;

    /// The name the queue stores the listener's job under. It defaults to the listener's path.
    const NAME: &'static str;

    /// The job's queue, retries and timeout.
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
    fn delay() -> Option<Delay> {
        None
    }

    /// Whether to queue the listener for this event. When it returns `false`, the listener
    /// doesn't run.
    #[must_use]
    fn should_queue(event: &Self::Event) -> bool {
        let _ = event;
        true
    }

    /// The middleware each attempt runs `handle` inside, the first outermost.
    #[must_use]
    fn middleware(event: &Self::Event) -> MiddlewareGroup {
        let _ = event;
        MiddlewareGroup::new()
    }

    /// What tells this listener's debounced jobs apart, when its options set `debounce_for`.
    #[must_use]
    fn debounce_id(event: &Self::Event) -> String {
        let _ = event;
        String::new()
    }

    /// Handle the event on the worker.
    fn handle(event: Event<Self::Event>, attempt: &Attempt) -> impl Future<Output = Result<()>> + Send;

    /// Clean up once the job has failed for good, with a copy of the event decoded from the queue.
    fn failed(event: Event<Self::Event>, error: &Error, attempt: &Attempt) -> impl Future<Output = Result<()>> + Send {
        let _ = (event, error, attempt);
        async { Ok(()) }
    }
}

/// The job a [queued listener](QueuedListener) pushes: the listener's event, waiting for a worker.
///
/// It dereferences to the event, so queue fake assertions and [`app.job(..)`] read the event's
/// fields directly:
///
/// ```no_run
/// use laravel::event::{Event, Queued, listener};
/// # #[derive(serde::Serialize, serde::Deserialize, laravel::event::Event)]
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

impl<L: QueuedListener> Serialize for Queued<L> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.event.serialize(serializer)
    }
}

impl<'de, L: QueuedListener> Deserialize<'de> for Queued<L> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        L::Event::deserialize(deserializer).map(Self::new)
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
    async fn call(&self, event: Event<L::Event>) -> Result<()> {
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
}
