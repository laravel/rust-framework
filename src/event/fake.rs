use std::any::{TypeId, type_name};
use std::collections::HashSet;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::{Dispatcher, Event, Payload};
use crate::context::Context;

/// Record this application's events without running their listeners.
///
/// Keep the returned handle alive while exercising the application. Dropping it
/// removes this fake; an enclosing fake becomes active again. The newest fake
/// controls dispatch, including when it only selects certain types.
/// HTTP requests, console commands and application scopes share the same fake.
/// Separate applications never share fake state.
///
/// # Panics
///
/// Panics outside an application context, or while the application boots.
///
/// ```
/// use laravel::{Application, event};
/// struct OrderPlaced { id: u64 }
/// let app = Application::configure()
///     .with_env(laravel::config::Env::default())
///     .create();
/// laravel::testing::__run(app.scope(async {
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
    let recording = Arc::new(Recording::default());
    dispatcher
        .fakes
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(Arc::clone(&recording));
    EventFake {
        fakes: Arc::clone(&dispatcher.fakes),
        recording,
    }
}

/// An active event fake and its typed dispatch assertions.
///
/// The handle is not cloneable: its lifetime determines when the fake is active.
/// Dispatches are kept until this handle and any event snapshots are dropped.
/// Event payloads need no `Clone`, `Debug` or serialization implementation.
#[must_use = "Keep the event fake alive while exercising the application; dropping it restores dispatch."]
pub struct EventFake {
    fakes: Arc<Fakes>,
    recording: Arc<Recording>,
}

impl EventFake {
    /// Fake only selected types, letting other events run normally without recording them.
    ///
    /// The first call switches from all events to a selection; further calls add
    /// types. Configure the selection before dispatching events.
    ///
    /// ```
    /// # use laravel::{Application, event};
    /// # struct OrderPlaced;
    /// # struct OrderCancelled;
    /// # let app = Application::configure().with_env(laravel::config::Env::default()).create();
    /// # laravel::testing::__run(app.scope(async {
    /// let events = event::fake()
    ///     .only::<OrderPlaced>()
    ///     .only::<OrderCancelled>();
    /// # event::dispatch(OrderPlaced).await.unwrap();
    /// # events.assert_dispatched::<OrderPlaced>();
    /// # }));
    /// ```
    #[must_use = "Keep the selected event fake alive while exercising the application."]
    pub fn only<E: Send + Sync + 'static>(self) -> Self {
        self.recording
            .state()
            .only
            .get_or_insert_with(HashSet::new)
            .insert(TypeId::of::<E>());
        self
    }

    /// Fake every event except these types, which run their listeners normally
    /// without being recorded. Further calls add types. Configure the selection
    /// before dispatching events.
    ///
    /// ```
    /// # use laravel::{Application, event};
    /// # struct OrderPlaced;
    /// # struct OrderShipped;
    /// # let app = Application::configure().with_env(laravel::config::Env::default()).create();
    /// # laravel::testing::__run(app.scope(async {
    /// let events = event::fake().except::<OrderShipped>();
    /// # event::dispatch(OrderPlaced).await.unwrap();
    /// # events.assert_dispatched::<OrderPlaced>();
    /// # }));
    /// ```
    #[must_use = "Keep the selected event fake alive while exercising the application."]
    pub fn except<E: Send + Sync + 'static>(self) -> Self {
        self.recording.state().except.insert(TypeId::of::<E>());
        self
    }

    /// A snapshot of recorded events of this exact type, in dispatch order.
    ///
    /// Clones the shared handles, never their payloads. The snapshot remains valid
    /// after the fake is dropped. Use it for assertions beyond the built-in ones.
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
    #[must_use]
    pub fn assert_dispatched<E: Send + Sync + 'static>(&self) -> &Self {
        assert!(
            self.count::<E>() > 0,
            "Expected event `{}` to be dispatched at least once. Recorded events: {:?}.",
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
            "Expected event `{}` matching the predicate. Recorded {} event(s) of this type.",
            type_name::<E>(),
            events.len(),
        );
        self
    }

    /// Assert the exact number of dispatches of this type, including zero.
    ///
    /// # Panics
    ///
    /// Panics when the count differs, naming the event and expected and actual counts.
    #[track_caller]
    #[must_use]
    pub fn assert_dispatched_times<E: Send + Sync + 'static>(&self, expected: usize) -> &Self {
        let actual = self.count::<E>();
        assert_eq!(
            actual,
            expected,
            "Expected event `{}` to be dispatched {expected} time(s), but recorded {actual}.",
            type_name::<E>(),
        );
        self
    }

    /// Assert that this exact event type was not dispatched.
    ///
    /// # Panics
    ///
    /// Panics when one or more events of this type were recorded.
    #[track_caller]
    #[must_use]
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
            "Unexpected event `{}` matching the predicate: {matching} of {} recorded event(s) of this type match.",
            type_name::<E>(),
            events.len(),
        );
        self
    }

    /// Assert that this fake recorded no events of any type.
    ///
    /// For a selective fake, this only checks the selected event types.
    ///
    /// # Panics
    ///
    /// Panics when any event was recorded, naming the recorded event types.
    #[track_caller]
    #[must_use]
    pub fn assert_nothing_dispatched(&self) -> &Self {
        let names = self.recorded_names();
        assert!(
            names.is_empty(),
            "Expected no events to be dispatched. Recorded events: {names:?}."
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

impl Drop for EventFake {
    fn drop(&mut self) {
        self.fakes
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|recording| !Arc::ptr_eq(recording, &self.recording));
    }
}

impl fmt::Debug for EventFake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventFake")
            .field("recorded_events", &self.recorded_names())
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
pub(super) struct Fakes(Mutex<Vec<Arc<Recording>>>);

impl Fakes {
    /// Whether the active fake records `E`.
    pub(super) fn records<E: 'static>(&self) -> bool {
        self.active().is_some_and(|recording| recording.state().records::<E>())
    }

    /// Record the event with the active fake, or hand it back when no fake records its type.
    pub(super) fn intercept<E: Send + Sync + 'static>(&self, event: E) -> Result<(), E> {
        let Some(recording) = self.active() else {
            return Err(event);
        };
        let mut state = recording.state();
        if !state.records::<E>() {
            return Err(event);
        }

        state.events.push((type_name::<E>(), Arc::new(event)));
        Ok(())
    }

    /// The newest fake, which controls dispatch.
    fn active(&self) -> Option<Arc<Recording>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).last().cloned()
    }
}

#[derive(Default)]
struct Recording(Mutex<State>);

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
    /// Whether this fake records events of type `E`: every type, or only the
    /// selected ones, but never the excepted ones.
    fn records<E: 'static>(&self) -> bool {
        let event = TypeId::of::<E>();

        !self.except.contains(&event) && self.only.as_ref().is_none_or(|types| types.contains(&event))
    }
}
