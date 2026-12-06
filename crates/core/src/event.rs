//! How the crates below the event dispatcher dispatch events to it.
//!
//! Models and the queue worker dispatch events, and the dispatcher builds after both of them,
//! since a queued listener is a job. The application gives its context the dispatcher's entry
//! point as a [`Dispatch`], and [`dispatch`] calls it. It also gives the context a [`Listened`],
//! which [`listened`] calls, so a crate can skip building an event that nothing would receive.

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

/// The dispatcher's answer to whether an event of a type would reach anything: it takes the
/// current context and the event's type ID.
#[derive(Debug, Clone, Copy)]
pub struct Listened(pub fn(&Context, TypeId) -> bool);

/// Whether dispatching an event of type `E` now would reach a listener, an event fake that records
/// the type, or a broadcast.
///
/// Framework code that dispatches events on hot paths, such as the cache, checks this first, so
/// it builds no event when nothing receives it.
///
/// # Panics
///
/// Panics outside an application's context.
#[track_caller]
pub fn listened<E: 'static>() -> bool {
    let context = Context::expect_for("laravel::event::dispatch()", Location::caller());

    (context.part::<Listened>().0)(&context, TypeId::of::<E>())
}

/// Dispatch an event to the application's listeners, as `laravel::event::dispatch` does.
///
/// # Panics
///
/// The returned future panics when it's polled outside an application's context.
#[track_caller]
pub fn dispatch<E: Send + Sync + 'static>(event: E) -> impl Future<Output = Result<()>> + Send + 'static {
    let caller = Location::caller();

    async move {
        let dispatch = Context::expect_for("laravel::event::dispatch()", caller)
            .part::<Dispatch>()
            .0;

        dispatch(TypeId::of::<E>(), type_name::<E>(), Arc::new(event), caller).await
    }
}
