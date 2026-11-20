use std::any::{TypeId, type_name};
use std::collections::HashSet;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::{Dispatcher, Event, Kind, Payload};
use crate::context::Context;
use crate::testing::fake_stack::{FakeGuard, FakeStack};

/// Record this application's events without broadcasting them or running their listeners.
///
/// Keep the returned handle alive while exercising the application. Dropping it removes this
/// fake, and an enclosing fake becomes active again. The newest fake controls dispatch, even when
/// it selects only certain types. HTTP requests, console commands and application scopes share
/// the same fake. Separate applications never share fake state.
///
/// A faked [`dispatch_background`](super::dispatch_background) records the event before it
/// returns. Inside a database transaction, the fake records an event when the outermost
/// transaction commits, and not at all if it rolls back. The exception is
/// [`dispatch`](super::dispatch) of an [`#[event(at_dispatch)]`](derive@super::Event) event,
/// which the fake records straight away.
///
/// # Panics
///
/// Panics outside an application context.
///
/// ```
/// use laravel::{Application, event};
/// struct OrderPlaced { id: u64 }
/// let app = Application::configure()
///     .replace_env(laravel::config::Env::default())
///     .create();
/// laravel::testing::__run(app.scope(async || {
///     let events = event::fake();
///     event::dispatch(OrderPlaced { id: 42 }).await.unwrap();
///     events.assert_dispatched::<OrderPlaced>();
///     events.assert_dispatched_where::<OrderPlaced>(|event| event.id == 42);
/// }));
/// ```
#[track_caller]
pub fn fake() -> EventFake {
    const HELPER: &str = "laravel::event::fake()";
    let context = Context::expect(HELPER);
    let dispatcher = Dispatcher::of(context.services());

    EventFake {
        recording: dispatcher.fakes.push(),
    }
}

/// An active event fake and its typed dispatch assertions.
///
/// The handle isn't cloneable, because its lifetime decides when the fake is active.
/// The fake keeps dispatched events until this handle and any event snapshots are dropped.
/// Event payloads need no `Clone`, `Debug` or serialization implementation.
#[must_use = "bind the event fake to a name, as in `let events = event::fake();`, because dropping it restores dispatch, and `let _ = ..` drops it straight away"]
pub struct EventFake {
    recording: FakeGuard<Recording>,
}

impl EventFake {
    /// Fake only the selected types. Other events run normally, and the fake doesn't record them.
    ///
    /// The first call switches from all events to a selection. Further calls add
    /// types. Configure the selection before dispatching events.
    ///
    /// ```
    /// # use laravel::{Application, event};
    /// # struct OrderPlaced;
    /// # struct OrderCancelled;
    /// # let app = Application::configure().replace_env(laravel::config::Env::default()).create();
    /// # laravel::testing::__run(app.scope(async || {
    /// let events = event::fake()
    ///     .only::<OrderPlaced>()
    ///     .only::<OrderCancelled>();
    /// # event::dispatch(OrderPlaced).await.unwrap();
    /// # events.assert_dispatched::<OrderPlaced>();
    /// # }));
    /// ```
    #[must_use = "keep the selected event fake alive while exercising the application"]
    pub fn only<E: Send + Sync + 'static>(self) -> Self {
        self.recording
            .state()
            .only
            .get_or_insert_with(HashSet::new)
            .insert(TypeId::of::<E>());
        self
    }

    /// Fake every event except these types. Events of these types run their
    /// listeners normally, and the fake doesn't record them. Further calls add
    /// types. Configure the selection before dispatching events.
    ///
    /// ```
    /// # use laravel::{Application, event};
    /// # struct OrderPlaced;
    /// # struct OrderShipped;
    /// # let app = Application::configure().replace_env(laravel::config::Env::default()).create();
    /// # laravel::testing::__run(app.scope(async || {
    /// let events = event::fake().except::<OrderShipped>();
    /// # event::dispatch(OrderPlaced).await.unwrap();
    /// # events.assert_dispatched::<OrderPlaced>();
    /// # }));
    /// ```
    #[must_use = "keep the selected event fake alive while exercising the application"]
    pub fn except<E: Send + Sync + 'static>(self) -> Self {
        self.recording.state().except.insert(TypeId::of::<E>());
        self
    }

    /// A snapshot of recorded events of this exact type, in dispatch order.
    ///
    /// The snapshot clones the shared handles, never the events, and stays valid after the fake
    /// is dropped. Use it for assertions beyond the built-in ones.
    pub fn dispatched<E: Send + Sync + 'static>(&self) -> Vec<Event<E>> {
        self.recording
            .state()
            .events
            .iter()
            .filter_map(|(_, event)| Arc::clone(event).downcast().ok())
            .map(Event)
            .collect()
    }

    /// Assert that at least one event of this exact type was dispatched.
    ///
    /// # Panics
    ///
    /// Panics when none was recorded, naming the expected and recorded event types.
    #[track_caller]
    pub fn assert_dispatched<E: Send + Sync + 'static>(&self) -> &Self {
        assert!(
            self.count::<E>() > 0,
            "expected event `{}` to be dispatched at least once; recorded events: {:?}",
            type_name::<E>(),
            self.recorded_names(),
        );
        self
    }

    /// Assert that at least one event of this type satisfies the predicate.
    ///
    /// The predicate receives `&E` and runs outside the recording lock, so it may
    /// inspect this fake or reenter application helpers.
    ///
    /// # Panics
    ///
    /// Panics when no matching event was recorded, or if the predicate panics.
    #[track_caller]
    pub fn assert_dispatched_where<E: Send + Sync + 'static>(&self, predicate: impl Fn(&E) -> bool) -> &Self {
        let events = self.dispatched::<E>();
        assert!(
            events.iter().any(|event| predicate(event)),
            "expected event `{}` matching the predicate; recorded {} event(s) of this type",
            type_name::<E>(),
            events.len(),
        );
        self
    }

    /// Assert the exact number of dispatches of this type, including zero.
    ///
    /// # Panics
    ///
    /// Panics when the count differs, naming the event, the expected count, and the actual count.
    #[track_caller]
    pub fn assert_dispatched_times<E: Send + Sync + 'static>(&self, expected: usize) -> &Self {
        let actual = self.count::<E>();
        assert_eq!(
            actual,
            expected,
            "expected event `{}` to be dispatched {expected} time(s), but recorded {actual}",
            type_name::<E>(),
        );
        self
    }

    /// Assert that this exact event type wasn't dispatched.
    ///
    /// # Panics
    ///
    /// Panics when one or more events of this type were recorded.
    #[track_caller]
    pub fn assert_not_dispatched<E: Send + Sync + 'static>(&self) -> &Self {
        self.assert_dispatched_times::<E>(0)
    }

    /// Assert that no event of this type satisfies the predicate, though others
    /// of its type may have been dispatched.
    ///
    /// The predicate receives `&E` and runs outside the recording lock, as with
    /// [`assert_dispatched_where`](Self::assert_dispatched_where).
    ///
    /// # Panics
    ///
    /// Panics when a matching event was recorded, or if the predicate panics.
    #[track_caller]
    pub fn assert_not_dispatched_where<E: Send + Sync + 'static>(&self, predicate: impl Fn(&E) -> bool) -> &Self {
        let events = self.dispatched::<E>();
        let matching = events.iter().filter(|event| predicate(event)).count();
        assert!(
            matching == 0,
            "unexpected event `{}` matching the predicate: {matching} of {} recorded event(s) of this type match",
            type_name::<E>(),
            events.len(),
        );
        self
    }

    /// Assert that this fake recorded no events of any type.
    ///
    /// For a selective fake, this checks only the selected event types.
    ///
    /// # Panics
    ///
    /// Panics when any event was recorded, naming the recorded event types.
    #[track_caller]
    pub fn assert_nothing_dispatched(&self) -> &Self {
        let names = self.recorded_names();
        assert!(
            names.is_empty(),
            "expected no events to be dispatched; recorded events: {names:?}"
        );
        self
    }

    fn count<E: 'static>(&self) -> usize {
        self.recording
            .state()
            .events
            .iter()
            .filter(|(_, event)| event.is::<E>())
            .count()
    }

    fn recorded_names(&self) -> Vec<&'static str> {
        self.recording.state().events.iter().map(|(name, _)| *name).collect()
    }
}

impl fmt::Debug for EventFake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventFake")
            .field("recorded_events", &self.recorded_names())
            .finish_non_exhaustive()
    }
}

/// The application's active fakes.
#[derive(Debug, Default)]
#[doc(hidden)]
pub struct Fakes(FakeStack<Recording>);

impl std::ops::Deref for Fakes {
    type Target = FakeStack<Recording>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Fakes {
    pub(super) fn intercept(&self, kind: Kind, event: Payload) -> Result<(), Payload> {
        let Some(recording) = self.active() else {
            return Err(event);
        };
        let mut state = recording.state();
        if !state.records(kind.id) {
            return Err(event);
        }

        state.events.push((kind.name, event));
        Ok(())
    }

    #[cfg(feature = "database")]
    pub(super) fn records(&self, id: TypeId) -> bool {
        self.active().is_some_and(|recording| recording.state().records(id))
    }
}

#[derive(Default)]
#[doc(hidden)]
pub struct Recording(Mutex<State>);

impl Recording {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Default)]
struct State {
    only: Option<HashSet<TypeId>>,
    except: HashSet<TypeId>,
    events: Vec<(&'static str, Payload)>,
}

impl State {
    fn records(&self, event: TypeId) -> bool {
        !self.except.contains(&event) && self.only.as_ref().is_none_or(|types| types.contains(&event))
    }
}
