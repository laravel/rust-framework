//! Scoped reranking test fake: default rankings, scripted replies, and assertions.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use super::provider::Registry;
use super::reranking::Ranking;
use crate::testing::fake_stack::FakeGuard;
use crate::{Error, Result};

/// Snapshot of one recorded reranking call passed to [`RerankingFake::assert_reranked`].
#[derive(Debug, Clone)]
pub struct RecordedReranking {
    /// Documents sent for ranking, in their original order.
    pub documents: Vec<String>,
    /// Query the documents were ranked against.
    pub query: String,
    /// Maximum number of results requested, if limited.
    pub limit: Option<usize>,
    /// Provider name resolved for the call.
    pub provider: String,
    /// Model ID resolved for the call.
    pub model: String,
    /// Extra HTTP headers attached to the call.
    pub headers: BTreeMap<String, String>,
}

type DynamicRerankingScript = Arc<dyn Fn(&RecordedReranking) -> Result<Vec<Ranking>> + Send + Sync>;

enum RerankingScript {
    Fixed(Vec<Ranking>),
    Dynamic(DynamicRerankingScript),
}

#[derive(Default)]
struct RerankingRecordingState {
    recorded: Vec<RecordedReranking>,
    scripts: VecDeque<RerankingScript>,
    prevent_stray: bool,
}

#[derive(Default)]
pub(crate) struct RerankingRecording {
    state: Mutex<RerankingRecordingState>,
}

impl RerankingRecording {
    pub(crate) fn respond(&self, recorded: &RecordedReranking) -> Result<Vec<Ranking>> {
        let script = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.recorded.push(recorded.clone());
            match guard.scripts.pop_front() {
                Some(RerankingScript::Dynamic(f)) => {
                    if guard.scripts.is_empty() {
                        guard.scripts.push_back(RerankingScript::Dynamic(Arc::clone(&f)));
                    }
                    Some(RerankingScript::Dynamic(f))
                }
                Some(fixed) => Some(fixed),
                None if guard.prevent_stray => {
                    return Err(Error::msg(format!(
                        "stray AI reranking to provider `{}` (`{}`) with no scripted fake reply",
                        recorded.provider, recorded.model
                    )));
                }
                None => None,
            }
        };

        match script {
            Some(RerankingScript::Fixed(rankings)) => Ok(rankings),
            Some(RerankingScript::Dynamic(f)) => f(recorded),
            None => Ok(rank_in_original_order(recorded)),
        }
    }

    fn push_script(&self, script: RerankingScript) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .scripts
            .push_back(script);
    }

    fn set_prevent_stray(&self) {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).prevent_stray = true;
    }

    fn snapshot(&self) -> Vec<RecordedReranking> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .recorded
            .clone()
    }
}

fn rank_in_original_order(recorded: &RecordedReranking) -> Vec<Ranking> {
    let count = recorded.documents.len();

    (0..count)
        .take(recorded.limit.unwrap_or(count))
        .map(|index| (index, 1.0 - index as f64 / count as f64))
        .collect()
}

/// Intercept all `laravel::ai::rerank` calls in the current application scope until the returned
/// guard is dropped.
///
/// Without explicit replies, documents keep their original order, with descending scores.
#[must_use = "the reranking fake stays active only while this guard is held"]
pub fn fake_reranking() -> RerankingFake {
    let registry = Registry::expect("laravel::ai::fake_reranking");
    let guard = registry.reranking_fakes().push();
    RerankingFake { guard }
}

/// Guard keeping a scoped reranking fake active.
#[must_use = "the reranking fake stays active only while this guard is held"]
pub struct RerankingFake {
    guard: FakeGuard<RerankingRecording>,
}

impl fmt::Debug for RerankingFake {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RerankingFake")
            .field("recorded", &self.guard.snapshot().len())
            .finish()
    }
}

impl RerankingFake {
    /// Queue the results of the next `ai::rerank` call as `(index, score)` pairs, most relevant
    /// first, where `index` is the document's position in the call's documents.
    pub fn reply(self, rankings: impl IntoIterator<Item = (usize, f64)>) -> Self {
        self.guard
            .push_script(RerankingScript::Fixed(rankings.into_iter().collect()));
        self
    }

    /// Queue a dynamic closure returning `(index, score)` pairs for incoming requests.
    pub fn reply_with<F>(self, f: F) -> Self
    where
        F: Fn(&RecordedReranking) -> Result<Vec<(usize, f64)>> + Send + Sync + 'static,
    {
        self.guard.push_script(RerankingScript::Dynamic(Arc::new(f)));
        self
    }

    /// Fail any reranking call that doesn't have an explicit queued or dynamic reply.
    pub fn prevent_stray_reranking(self) -> Self {
        self.guard.set_prevent_stray();
        self
    }

    /// Assert that at least one recorded reranking matched `predicate`.
    ///
    /// # Panics
    ///
    /// Panics if no recorded call satisfied `predicate`.
    #[track_caller]
    pub fn assert_reranked(&self, predicate: impl Fn(&RecordedReranking) -> bool) {
        let recorded = self.guard.snapshot();
        assert!(
            recorded.iter().any(predicate),
            "expected a reranking matching predicate, but none of {} recorded calls matched",
            recorded.len()
        );
    }

    /// Assert that documents were reranked exactly `times` times.
    ///
    /// # Panics
    ///
    /// Panics if the recorded call count differs from `times`.
    #[track_caller]
    pub fn assert_reranked_times(&self, times: usize) {
        let recorded = self.guard.snapshot();
        assert_eq!(
            recorded.len(),
            times,
            "expected {times} reranking call(s), got {}",
            recorded.len()
        );
    }

    /// Assert that no recorded reranking matched `predicate`.
    ///
    /// # Panics
    ///
    /// Panics if any recorded call satisfied `predicate`.
    #[track_caller]
    pub fn assert_not_reranked(&self, predicate: impl Fn(&RecordedReranking) -> bool) {
        let recorded = self.guard.snapshot();
        assert!(
            !recorded.iter().any(predicate),
            "expected no reranking matching predicate, but one matched"
        );
    }

    /// Assert that no reranking calls were made while this fake was active.
    ///
    /// # Panics
    ///
    /// Panics if any reranking calls were recorded.
    #[track_caller]
    pub fn assert_nothing_reranked(&self) {
        let recorded = self.guard.snapshot();
        assert!(
            recorded.is_empty(),
            "expected no reranking calls, but {} were recorded",
            recorded.len()
        );
    }

    /// Return a snapshot of every recorded reranking call.
    #[must_use]
    pub fn recorded(&self) -> Vec<RecordedReranking> {
        self.guard.snapshot()
    }
}
