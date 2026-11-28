//! How the crates below the event dispatcher dispatch events to it.
//!
//! Models and the queue worker dispatch events, and the dispatcher builds after both of them,
//! since a queued listener is a job. The application gives its context the dispatcher's entry
//! point as a [`Dispatch`], and [`dispatch`] calls it.

use std::any::{Any, TypeId, type_name};
use std::future::Future;
use std::panic::Location;
use std::sync::Arc;

use futures_util::future::BoxFuture;

use crate::Result;
use crate::context::{Context, Internals};

/// An event with its type erased.
pub type Payload = Arc<dyn Any + Send + Sync>;

/// The dispatcher's entry point: it takes the event's type ID and type name, the event, and where
/// it was dispatched from.
#[derive(Debug, Clone, Copy)]
pub struct Dispatch(
    pub fn(TypeId, &'static str, Payload, &'static Location<'static>) -> BoxFuture<'static, Result<()>>,
);

/// Dispatch an event to the application's listeners, as `laravel::event::dispatch` does.
///
/// # Panics
///
/// The returned future panics when it's polled outside an application's context.
#[track_caller]
pub fn dispatch<E: Send + Sync + 'static>(event: E) -> impl Future<Output = Result<()>> + Send + 'static {
    dispatch_from(event, Location::caller())
}

/// Dispatch an event as [`dispatch`] does, from `caller`, such as the application's line that
/// wrote a model.
///
/// # Panics
///
/// The returned future panics when it's polled outside an application's context.
pub async fn dispatch_from<E: Send + Sync + 'static>(event: E, caller: &'static Location<'static>) -> Result<()> {
    let dispatch = Context::expect_for("laravel::event::dispatch()", caller)
        .part::<Dispatch>()
        .0;

    DISPATCHED_FROM
        .scope(
            caller,
            dispatch(TypeId::of::<E>(), type_name::<E>(), Arc::new(event), caller),
        )
        .await
}

tokio::task_local! {
    static DISPATCHED_FROM: &'static Location<'static>;
}

/// Where the event that the running listener handles was dispatched from, when this module
/// dispatched it, such as the application's `create!` for a model event. A listener that runs at
/// dispatch reads it to point an error it reports after the commit at that line. `None` outside
/// such a dispatch.
pub fn dispatched_from() -> Option<&'static Location<'static>> {
    DISPATCHED_FROM.try_with(|caller| *caller).ok()
}
