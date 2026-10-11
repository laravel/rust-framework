use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

#[derive(Default)]
pub(crate) struct States(Mutex<HashMap<u64, Arc<RoutingState>>>);

impl States {
    pub(crate) fn get(&self, id: u64) -> Arc<RoutingState> {
        Arc::clone(
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(id)
                .or_default(),
        )
    }
}

#[derive(Default)]
pub(crate) struct RoutingState {
    pub(super) modified: AtomicBool,
    pub(super) force_write: AtomicBool,
    pub(super) transactions: AtomicUsize,
    pub(super) reader: Mutex<Option<(u64, usize)>>,
    pub(super) observation: Arc<super::diagnostics::Observation>,
}

impl RoutingState {
    pub(super) fn uses_writer(&self, sticky: bool) -> bool {
        self.transactions.load(Ordering::Acquire) > 0
            || self.force_write.load(Ordering::Acquire)
            || (sticky && self.modified.load(Ordering::Acquire))
    }

    pub(super) fn mark_modified(&self, modified: bool) {
        if modified {
            self.modified.store(true, Ordering::Release);
        }
    }
}

pub(super) struct ActiveTransaction(pub(super) Option<Arc<RoutingState>>);

impl ActiveTransaction {
    pub(super) fn new(state: Option<Arc<RoutingState>>) -> Self {
        if let Some(state) = &state {
            state.transactions.fetch_add(1, Ordering::AcqRel);
        }
        Self(state)
    }
}

impl Drop for ActiveTransaction {
    fn drop(&mut self) {
        if let Some(state) = &self.0 {
            state.transactions.fetch_sub(1, Ordering::AcqRel);
        }
    }
}
