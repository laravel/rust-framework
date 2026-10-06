//! Sharing one computation of a missing value between concurrent callers.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

/// The keys whose missing values are being computed, so callers that miss
/// the same key at the same time compute it once rather than each.
#[derive(Debug, Default)]
pub(super) struct Flights(Mutex<HashMap<String, Arc<AsyncMutex<()>>>>);

impl Flights {
    /// Join the computation of a key's value: lead it, when no one else is,
    /// or wait for whoever is to finish, and return `None`.
    ///
    /// A follower then reads the value its leader stored, and computes it
    /// itself only when there's none: the leader failed, was cancelled, or
    /// the store kept nothing. So followers never wait on each other.
    pub(super) async fn join(self: &Arc<Self>, key: &str) -> Option<Leader> {
        let leading = {
            let mut flights = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            match flights.get(key) {
                Some(flight) => Err(Arc::clone(flight)),
                None => {
                    let flight = Arc::new(AsyncMutex::new(()));
                    flights.insert(key.to_owned(), Arc::clone(&flight));
                    Ok(flight)
                }
            }
        };

        match leading {
            Ok(flight) => Some(Leader {
                flights: Arc::clone(self),
                key: key.to_owned(),
                // Nothing else has seen this mutex yet, so it's free.
                _guard: Arc::clone(&flight)
                    .try_lock_owned()
                    .unwrap_or_else(|_| unreachable!("a new flight's mutex is free")),
                flight,
            }),
            Err(flight) => {
                drop(flight.lock().await);
                None
            }
        }
    }
}

/// Leading a key's computation: followers wait until it's dropped, when
/// the value is stored, or the leader failed or was cancelled.
pub(super) struct Leader {
    flights: Arc<Flights>,
    key: String,
    flight: Arc<AsyncMutex<()>>,
    _guard: OwnedMutexGuard<()>,
}

impl Drop for Leader {
    fn drop(&mut self) {
        // Before the guard is released, so a caller arriving after its
        // followers wake leads a computation of its own.
        let mut flights = self.flights.0.lock().unwrap_or_else(PoisonError::into_inner);
        if flights
            .get(&self.key)
            .is_some_and(|flight| Arc::ptr_eq(flight, &self.flight))
        {
            flights.remove(&self.key);
        }
    }
}
