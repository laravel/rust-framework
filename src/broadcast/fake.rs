use std::any::{TypeId, type_name};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::Value;

use super::Broadcast;
use crate::context::Context;

/// A recorded broadcast's public payload and delivery metadata.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Broadcasted {
    /// The exact event name sent to subscribers.
    pub name: String,
    /// Wire channel names, including private and presence prefixes.
    pub channels: Vec<String>,
    /// The browser-visible JSON object, without socket metadata.
    pub payload: Value,
    /// The excluded socket, if any.
    pub socket: Option<String>,
    /// The selected broadcast connection.
    pub connection: String,
    /// Whether delivery uses the queue rather than immediate broadcasting.
    pub queued: bool,
}

/// Record broadcasts without enqueueing delivery jobs or contacting Reverb.
///
/// Local event listeners still run. Queued broadcasts are recorded at transaction commit;
/// immediate broadcasts are recorded in place. Dropping the handle restores the enclosing fake.
/// All requests and scopes in this application share the fake; other applications do not.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn fake() -> BroadcastFake {
    let fakes = Arc::clone(Context::expect("laravel::broadcast::fake()").broadcast_fakes());
    let recording = Arc::new(Recording::default());
    fakes
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(Arc::clone(&recording));
    BroadcastFake { fakes, recording }
}

/// An active broadcast recording with assertions by event type or exact wire name.
#[must_use = "keep the fake alive while exercising the application"]
pub struct BroadcastFake {
    fakes: Arc<Fakes>,
    recording: Arc<Recording>,
}

impl BroadcastFake {
    /// Broadcasts of this event type, in recording order.
    pub fn broadcasted<E: Broadcast>(&self) -> Vec<Broadcasted> {
        self.recording
            .records()
            .iter()
            .filter(|(id, _)| *id == Some(TypeId::of::<E>()))
            .map(|(_, record)| record.clone())
            .collect()
    }

    /// Broadcasts with this exact wire name, including typed events and one-off messages.
    pub fn broadcasted_named(&self, name: &str) -> Vec<Broadcasted> {
        self.recording
            .records()
            .iter()
            .filter(|(_, record)| record.name == name)
            .map(|(_, record)| record.clone())
            .collect()
    }

    /// Assert this event was broadcast at least once.
    ///
    /// # Panics
    ///
    /// Panics if no broadcast of this type was recorded, listing the recorded broadcasts.
    #[track_caller]
    pub fn assert_broadcasted<E: Broadcast>(&self) -> &Self {
        assert!(
            !self.broadcasted::<E>().is_empty(),
            "event `{}` wasn't broadcast; recorded broadcasts: {:?}",
            type_name::<E>(),
            self.recorded(),
        );
        self
    }

    /// Assert a broadcast of this type matches the predicate.
    ///
    /// # Panics
    ///
    /// Panics if no recorded broadcast matches, listing the payloads of this type's broadcasts.
    #[track_caller]
    pub fn assert_broadcasted_where<E: Broadcast>(&self, predicate: impl Fn(&Broadcasted) -> bool) -> &Self {
        let broadcasts = self.broadcasted::<E>();
        let payloads: Vec<String> = broadcasts.iter().map(|record| record.payload.to_string()).collect();
        assert!(
            broadcasts.iter().any(predicate),
            "no matching broadcast of `{}`; recorded payloads of this type: {payloads:?}",
            type_name::<E>(),
        );
        self
    }

    /// Assert this event was broadcast exactly this many times.
    ///
    /// # Panics
    ///
    /// Panics when the count differs, listing the recorded broadcasts.
    #[track_caller]
    pub fn assert_broadcasted_times<E: Broadcast>(&self, expected: usize) -> &Self {
        assert_eq!(
            self.broadcasted::<E>().len(),
            expected,
            "unexpected broadcast count for `{}`; recorded broadcasts: {:?}",
            type_name::<E>(),
            self.recorded(),
        );
        self
    }

    /// Assert no broadcast of this type was recorded.
    ///
    /// # Panics
    ///
    /// Panics if this event was broadcast.
    #[track_caller]
    pub fn assert_not_broadcasted<E: Broadcast>(&self) -> &Self {
        self.assert_broadcasted_times::<E>(0)
    }

    /// Assert no events were broadcast.
    ///
    /// # Panics
    ///
    /// Panics if any broadcast was recorded, listing them.
    #[track_caller]
    pub fn assert_nothing_broadcasted(&self) -> &Self {
        let recorded = self.recorded();
        assert!(recorded.is_empty(), "unexpected broadcasts were recorded: {recorded:?}");
        self
    }

    fn recorded(&self) -> Vec<String> {
        self.recording
            .records()
            .iter()
            .map(|(_, record)| format!("{} on {}", record.name, record.channels.join(", ")))
            .collect()
    }
}

impl fmt::Debug for BroadcastFake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BroadcastFake")
            .field("recorded_broadcasts", &self.recorded())
            .finish_non_exhaustive()
    }
}

impl Drop for BroadcastFake {
    fn drop(&mut self) {
        self.fakes
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|recording| !Arc::ptr_eq(recording, &self.recording));
    }
}

#[derive(Debug, Default)]
pub(crate) struct Fakes(Mutex<Vec<Arc<Recording>>>);

impl Fakes {
    pub(super) fn active(&self) -> Option<Arc<Recording>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).last().cloned()
    }
}

#[derive(Debug, Default)]
pub(super) struct Recording(Mutex<Vec<(Option<TypeId>, Broadcasted)>>);

impl Recording {
    pub(super) fn record(&self, event_type: Option<TypeId>, record: Broadcasted) {
        self.records().push((event_type, record));
    }

    fn records(&self) -> MutexGuard<'_, Vec<(Option<TypeId>, Broadcasted)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
