//! Concurrent misses of a key share one computation of its value.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures_util::FutureExt;
use futures_util::future::Shared;
use tokio::sync::oneshot;

use crate::error::Result;

tokio::task_local! {
    /// The keys whose computations the current task leads, as store IDs and prefixed keys.
    static LEADING: Vec<(u64, String)>;
}

/// The values that callers in this process are computing after a miss, by store ID and prefixed key.
///
/// The first caller to miss a key computes its value, and callers that miss the key before the
/// value is stored wait for that computation instead of repeating it. The cache manager keeps one
/// for its stores.
#[derive(Default)]
pub(super) struct Computations(Mutex<HashMap<u64, HashMap<String, Computation>>>);

/// A computation of a key's value. It resolves to the value its leader stored, encoded, or to the
/// error its leader returned, and to a `RecvError` when its leader stopped before finishing.
pub(super) type Computation = Shared<oneshot::Receiver<Result<Arc<str>>>>;

/// What a caller that missed a key does.
pub(super) enum Turn {
    /// Compute the value: as the leader of a computation that other callers wait for, or alone.
    Compute(Option<Leader>),
    /// Wait for another caller's computation.
    Wait(Computation),
}

impl Computations {
    /// The turn of a caller that missed `key` in `store`. When no caller is computing the value,
    /// this caller leads its computation.
    pub(super) fn start(self: &Arc<Self>, store: u64, key: &str) -> Turn {
        if computes_alone(store, key) {
            return Turn::Compute(None);
        }

        let mut computations = self.lock();
        let computing = computations.entry(store).or_default();
        if let Some(computation) = computing.get(key) {
            return Turn::Wait(computation.clone());
        }

        let (outcome, receiver) = oneshot::channel();
        let computation = receiver.shared();
        computing.insert(key.to_owned(), computation.clone());
        drop(computations);

        Turn::Compute(Some(Leader {
            computations: Arc::clone(self),
            store,
            key: key.to_owned(),
            computation,
            outcome: Some(outcome),
        }))
    }

    /// Forget the computations of keys that changed, so a later miss computes the value again
    /// rather than waiting for a computation that began before the change. Callers already
    /// waiting keep waiting for it.
    pub(super) fn forget<'a>(&self, store: u64, keys: impl IntoIterator<Item = &'a str>) {
        let forgotten: Vec<Computation> = {
            let mut computations = self.lock();
            let Some(computing) = computations.get_mut(&store) else {
                return;
            };

            keys.into_iter().filter_map(|key| computing.remove(key)).collect()
        };

        // Drop computations after the lock, since a finished one holds the leader's error...
        drop(forgotten);
    }

    /// Forget the computations of every key in `store`, which was flushed.
    pub(super) fn clear(&self, store: u64) {
        let cleared = self.lock().remove(&store);

        drop(cleared);
    }

    /// Remove `computation` if it's still the one for its key, and return it to drop after the lock.
    fn remove(&self, store: u64, key: &str, computation: &Computation) -> Option<Computation> {
        let mut computations = self.lock();
        let computing = computations.get_mut(&store)?;
        if !computing.get(key).is_some_and(|current| current.ptr_eq(computation)) {
            return None;
        }

        computing.remove(key)
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<u64, HashMap<String, Computation>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Whether a caller that missed `key` computes its value alone, neither leading nor waiting for a
/// computation. A task that leads the key's computation already, such as a callback that remembers
/// its own key, would wait for itself. A value computed inside a database transaction may read rows
/// the transaction hasn't committed, so it's neither given to other callers nor taken from them.
fn computes_alone(store: u64, key: &str) -> bool {
    #[cfg(feature = "database")]
    if crate::db::callbacks::current().is_some() {
        return true;
    }

    LEADING
        .try_with(|leading| {
            leading
                .iter()
                .any(|(leading_store, leading_key)| *leading_store == store && leading_key == key)
        })
        .unwrap_or(false)
}

/// The caller computing a key's value, which the callers waiting for the computation receive.
///
/// Dropping the leader before it finishes, as when its request times out or its callback panics,
/// forgets the computation, so the callers waiting for it start again and one of them computes the
/// value.
pub(super) struct Leader {
    computations: Arc<Computations>,
    store: u64,
    key: String,
    computation: Computation,
    /// Sends the computation's outcome, until it has been sent.
    outcome: Option<oneshot::Sender<Result<Arc<str>>>>,
}

impl Leader {
    /// Forget the computation, then give its outcome to the callers waiting for it.
    fn finish(mut self, outcome: Result<Arc<str>>) {
        let removed = self.computations.remove(self.store, &self.key, &self.computation);
        if let Some(sender) = self.outcome.take() {
            let _ = sender.send(outcome);
        }

        drop(removed);
    }
}

impl Drop for Leader {
    fn drop(&mut self) {
        if self.outcome.is_none() {
            return;
        }

        // The leader stopped before finishing. Forget the computation before dropping the sender
        // wakes its waiters, so they don't find it again...
        let removed = self.computations.remove(self.store, &self.key, &self.computation);
        drop(removed);
    }
}

/// Run `work`, which computes and stores a key's value and returns the value with its encoding. A
/// leader gives the outcome to the callers waiting for its computation.
pub(super) async fn compute<T>(leader: Option<Leader>, work: impl Future<Output = Result<(T, String)>>) -> Result<T> {
    let Some(leader) = leader else {
        return work.await.map(|(value, _)| value);
    };

    let mut leading = LEADING.try_with(Clone::clone).unwrap_or_default();
    leading.push((leader.store, leader.key.clone()));
    let (value, outcome) = match LEADING.scope(leading, work).await {
        Ok((value, encoded)) => (Ok(value), Ok(Arc::from(encoded))),
        Err(error) => (Err(error.clone()), Err(error)),
    };
    leader.finish(outcome);

    value
}

#[cfg(test)]
mod tests {
    use std::panic::AssertUnwindSafe;

    use super::*;

    fn leader(turn: Turn) -> Leader {
        match turn {
            Turn::Compute(Some(leader)) => leader,
            Turn::Compute(None) => panic!("the caller computes alone"),
            Turn::Wait(_) => panic!("the caller waits"),
        }
    }

    fn waiting(turn: Turn) -> Computation {
        match turn {
            Turn::Wait(computation) => computation,
            Turn::Compute(_) => panic!("the caller computes"),
        }
    }

    fn is_empty(computations: &Computations) -> bool {
        computations.lock().values().all(HashMap::is_empty)
    }

    #[tokio::test]
    async fn misses_wait_for_the_first_and_receive_what_it_stored() {
        let computations = Arc::new(Computations::default());
        let first = leader(computations.start(1, "users"));
        let second = waiting(computations.start(1, "users"));
        let third = waiting(computations.start(1, "users"));

        let value = compute(Some(first), async { Ok((7, "7".to_owned())) }).await;

        assert_eq!(value.unwrap(), 7);
        for waiting in [second, third] {
            assert_eq!(&*waiting.await.unwrap().unwrap(), "7");
        }
        assert!(is_empty(&computations), "a finished computation is forgotten");
        leader(computations.start(1, "users"));
    }

    #[tokio::test]
    async fn stores_and_keys_are_computed_apart() {
        let computations = Arc::new(Computations::default());

        let _users = leader(computations.start(1, "users"));
        let _posts = leader(computations.start(1, "posts"));
        let _other = leader(computations.start(2, "users"));
    }

    #[tokio::test]
    async fn waiters_receive_the_leaders_error() {
        let computations = Arc::new(Computations::default());
        let first = leader(computations.start(1, "users"));
        let second = waiting(computations.start(1, "users"));

        let failed = compute::<()>(Some(first), async { Err(crate::abort_with(503, "unavailable")) }).await;

        assert_eq!(failed.unwrap_err().status(), 503);
        assert_eq!(second.await.unwrap().unwrap_err().status(), 503);
        assert!(is_empty(&computations));
    }

    #[tokio::test]
    async fn a_leader_that_stops_or_panics_lets_a_waiter_compute() {
        let computations = Arc::new(Computations::default());

        let first = leader(computations.start(1, "users"));
        let second = waiting(computations.start(1, "users"));
        drop(first);
        assert!(second.await.is_err(), "the waiter learns its leader stopped");
        assert!(is_empty(&computations));

        let third = leader(computations.start(1, "users"));
        let fourth = waiting(computations.start(1, "users"));
        let panicked = AssertUnwindSafe(compute::<()>(Some(third), async { panic!("the query panicked") }))
            .catch_unwind()
            .await;
        assert!(panicked.is_err());
        assert!(fourth.await.is_err());
        assert!(is_empty(&computations));
        leader(computations.start(1, "users"));
    }

    #[tokio::test]
    async fn a_changed_key_is_computed_again_by_later_misses() {
        let computations = Arc::new(Computations::default());
        let first = leader(computations.start(1, "users"));
        let waited = waiting(computations.start(1, "users"));

        computations.forget(1, ["users"]);
        let second = leader(computations.start(1, "users"));
        let _ = compute(Some(first), async { Ok((1, "1".to_owned())) }).await;

        assert_eq!(&*waited.await.unwrap().unwrap(), "1");
        let waiting_for_second = waiting(computations.start(1, "users"));
        let _ = compute(Some(second), async { Ok((2, "2".to_owned())) }).await;
        assert_eq!(&*waiting_for_second.await.unwrap().unwrap(), "2");

        let flushed = leader(computations.start(1, "users"));
        computations.clear(1);
        leader(computations.start(1, "users"));
        drop(flushed);
    }

    #[tokio::test]
    async fn a_leader_computes_its_own_key_again_alone() {
        let computations = Arc::new(Computations::default());
        let first = leader(computations.start(1, "users"));

        let value = compute(Some(first), async {
            let Turn::Compute(None) = computations.start(1, "users") else {
                panic!("a task waits for its own computation");
            };
            let _posts = leader(computations.start(1, "posts"));

            Ok((1, "1".to_owned()))
        })
        .await;

        assert_eq!(value.unwrap(), 1);
        assert!(is_empty(&computations));
    }
}
