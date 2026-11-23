use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use jiff::Timestamp;

use super::{Claim, Entry, EntryStatus, Filter, NewRun, Outcome, RunRecord, Store};
use crate::Result;
use crate::workflow::{RunId, Status};

/// Keeps runs in the application's memory, for tests and local experiments.
#[derive(Default)]
pub(crate) struct MemoryStore {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Run IDs are ordered by time, so the map lists runs oldest first.
    runs: BTreeMap<RunId, Kept>,
    /// Each token's values, in the order they arrived, with when.
    values: HashMap<String, Vec<(String, Timestamp)>>,
    /// The runs that remember each token, with the number of the value each waits for now.
    waits: HashMap<String, HashMap<RunId, Option<u32>>>,
    /// The unique keys unfinished runs hold.
    unique: HashMap<String, RunId>,
}

struct Kept {
    run: RunRecord,
    entries: Vec<Entry>,
    leased_until: Option<Instant>,
    unique: Option<String>,
}

impl Kept {
    fn is_leased(&self) -> bool {
        self.leased_until.is_some_and(|until| until > Instant::now())
    }
}

impl State {
    fn running(&mut self, id: RunId) -> Option<&mut Kept> {
        self.runs.get_mut(&id).filter(|kept| kept.run.status == Status::Running)
    }

    /// Forget the tokens the run waited for, with the values of those no other run remembers.
    fn forget(&mut self, id: RunId) {
        let values = &mut self.values;
        self.waits.retain(|token, runs| {
            runs.remove(&id);
            if runs.is_empty() {
                values.remove(token);
            }
            !runs.is_empty()
        });
    }

    /// Give up the run's unique key, and forget its data and tokens as the way it finished requires.
    fn finish(&mut self, id: RunId) {
        let Some(kept) = self.runs.get_mut(&id) else {
            return;
        };
        if let Some(key) = kept.unique.take() {
            self.unique.remove(&key);
        }
        let (status, purge) = (kept.run.status, kept.run.purge);
        if purge {
            for entry in &mut kept.entries {
                entry.output = None;
                entry.error = None;
            }
        }
        if status == Status::Failed && !purge {
            for waiting in self.waits.values_mut().filter_map(|runs| runs.get_mut(&id)) {
                *waiting = None;
            }
        } else {
            self.forget(id);
        }
    }

    /// Whether the `number`th value of the token has arrived.
    fn has_arrived(&self, token: &str, number: u32) -> bool {
        self.values
            .get(token)
            .is_some_and(|values| values.len() >= number as usize)
    }
}

impl MemoryStore {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Store for MemoryStore {
    async fn create(&self, run: NewRun) -> Result<Option<RunId>> {
        let mut state = self.state();
        if let Some(key) = &run.unique {
            if let Some(existing) = state.unique.get(key) {
                return Ok(Some(*existing));
            }
            state.unique.insert(key.clone(), run.id);
        }
        let kept = Kept {
            unique: run.unique.clone(),
            run: RunRecord::new(run),
            entries: Vec::new(),
            leased_until: None,
        };
        state.runs.insert(kept.run.id, kept);

        Ok(None)
    }

    async fn claim(&self, id: RunId, lease: Duration) -> Result<Claim> {
        let mut state = self.state();
        let Some(kept) = state.runs.get_mut(&id).filter(|kept| !kept.run.status.has_ended()) else {
            return Ok(Claim::Ended);
        };
        if kept.is_leased() {
            return Ok(Claim::Held);
        }

        kept.run.status = Status::Running;
        kept.leased_until = Some(Instant::now() + lease);

        Ok(Claim::Claimed(Box::new(kept.run.clone()), kept.entries.clone()))
    }

    async fn record(&self, id: RunId, entry: Entry) -> Result<bool> {
        let mut state = self.state();
        let Some(kept) = state.running(id) else {
            return Ok(false);
        };

        let recorded = kept
            .entries
            .iter_mut()
            .find(|recorded| recorded.kind == entry.kind && recorded.name == entry.name);
        match recorded {
            Some(recorded) => *recorded = entry,
            None => kept.entries.push(entry),
        }

        Ok(true)
    }

    async fn wait(&self, id: RunId, token: &str, number: u32) -> Result<Option<String>> {
        let mut state = self.state();
        let value = state
            .values
            .get(token)
            .and_then(|values| values.get((number as usize).checked_sub(1)?))
            .map(|(value, _)| value.clone());
        state
            .waits
            .entry(token.to_owned())
            .or_default()
            .insert(id, value.is_none().then_some(number));

        Ok(value)
    }

    async fn stop_waiting(&self, id: RunId, token: &str) -> Result<()> {
        if let Some(waiting) = self.state().waits.get_mut(token).and_then(|runs| runs.get_mut(&id)) {
            *waiting = None;
        }

        Ok(())
    }

    async fn resume(&self, token: &str, value: String) -> Result<Vec<RunId>> {
        let mut state = self.state();
        let values = state.values.entry(token.to_owned()).or_default();
        values.push((value, Timestamp::now()));
        let arrived = values.len();

        Ok(state
            .waits
            .get(token)
            .into_iter()
            .flatten()
            .filter(|(_, number)| number.is_some_and(|number| number as usize <= arrived))
            .map(|(run, _)| *run)
            .collect())
    }

    async fn waiting(&self, token: &str) -> Result<Vec<RunId>> {
        let mut waiting: Vec<RunId> = self
            .state()
            .waits
            .get(token)
            .into_iter()
            .flatten()
            .filter(|(_, number)| number.is_some())
            .map(|(run, _)| *run)
            .collect();
        waiting.sort();

        Ok(waiting)
    }

    async fn set_attributes(&self, id: RunId, attributes: BTreeMap<String, String>) -> Result<()> {
        if let Some(kept) = self.state().runs.get_mut(&id) {
            kept.run.attributes = attributes;
        }

        Ok(())
    }

    async fn renew(&self, id: RunId, lease: Duration) -> Result<bool> {
        let mut state = self.state();
        let Some(kept) = state.running(id) else {
            return Ok(false);
        };
        kept.leased_until = Some(Instant::now() + lease);

        Ok(true)
    }

    async fn release(&self, id: RunId, outcome: Outcome, now: Timestamp) -> Result<bool> {
        let mut state = self.state();
        let Some(kept) = state.running(id) else {
            return Ok(false);
        };
        kept.run.end(outcome, now);
        kept.leased_until = None;
        if kept.run.status.has_ended() {
            state.finish(id);
        }

        Ok(true)
    }

    async fn find(&self, id: RunId) -> Result<Option<RunRecord>> {
        Ok(self.state().runs.get(&id).map(|kept| kept.run.clone()))
    }

    async fn entries(&self, id: RunId) -> Result<Vec<Entry>> {
        Ok(self
            .state()
            .runs
            .get(&id)
            .map(|kept| kept.entries.clone())
            .unwrap_or_default())
    }

    async fn list(&self, filter: Filter) -> Result<Vec<RunRecord>> {
        Ok(self
            .state()
            .runs
            .values()
            .rev()
            .map(|kept| &kept.run)
            .filter(|run| filter.matches(run))
            .take(filter.limit)
            .cloned()
            .collect())
    }

    async fn cancel(&self, id: RunId, reason: Option<String>, now: Timestamp) -> Result<bool> {
        let mut state = self.state();
        let Some(kept) = state.runs.get_mut(&id).filter(|kept| !kept.run.status.has_ended()) else {
            return Ok(false);
        };
        kept.run.cancel(reason, now);
        kept.leased_until = None;
        state.finish(id);

        Ok(true)
    }

    async fn retry(&self, id: RunId, now: Timestamp) -> Result<bool> {
        let mut state = self.state();
        let Some(kept) = state
            .runs
            .get_mut(&id)
            .filter(|kept| kept.run.status == Status::Failed && !kept.run.purge)
        else {
            return Ok(false);
        };
        kept.run.status = Status::Pending;
        kept.run.error = None;
        kept.run.wake_at = Some(now);
        kept.run.finished_at = None;
        kept.entries.retain(|entry| entry.status != EntryStatus::Failed);

        Ok(true)
    }

    async fn overdue(&self, now: Timestamp) -> Result<Vec<RunRecord>> {
        let state = self.state();
        let resumed: Vec<RunId> = state
            .waits
            .iter()
            .flat_map(|(token, runs)| runs.iter().map(move |(run, number)| (token, run, number)))
            .filter(|(token, _, number)| number.is_some_and(|number| state.has_arrived(token, number)))
            .map(|(_, run, _)| *run)
            .collect();

        Ok(state
            .runs
            .values()
            .filter(|kept| match kept.run.status {
                Status::Pending => kept.run.wake_at.is_some_and(|wake_at| wake_at <= now),
                Status::Waiting => {
                    kept.run.wake_at.is_some_and(|wake_at| wake_at <= now) || resumed.contains(&kept.run.id)
                }
                Status::Running => !kept.is_leased(),
                Status::Completed | Status::Failed | Status::Cancelled => false,
            })
            .map(|kept| kept.run.clone())
            .collect())
    }

    async fn prune(&self, before: Timestamp) -> Result<u64> {
        let mut state = self.state();
        let finished: Vec<RunId> = state
            .runs
            .values()
            .filter(|kept| kept.run.status.has_ended())
            .filter(|kept| kept.run.finished_at.is_some_and(|finished_at| finished_at < before))
            .map(|kept| kept.run.id)
            .collect();
        for id in &finished {
            state.runs.remove(id);
            state.forget(*id);
        }

        Ok(finished.len() as u64)
    }

    async fn prune_resumes(&self, before: Timestamp) -> Result<u64> {
        let mut state = self.state();
        let State { values, waits, .. } = &mut *state;
        let mut deleted = 0;
        values.retain(|token, values| {
            if !waits.contains_key(token) {
                let kept = values.len();
                values.retain(|(_, arrived_at)| *arrived_at >= before);
                deleted += kept - values.len();
            }
            !values.is_empty()
        });

        Ok(deleted as u64)
    }
}
