use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use jiff::ZonedArithmetic;

use super::JobId;
use super::batch::{BatchChanges, BatchId, IntoBatchJobs};
use super::chain::{IntoJobs, Link};
use super::payload::{Payload, Place};
use crate::Error;

/// One run of a job: which job, where it came from, and how many times it has run.
///
/// A job's `handle` may take `&Attempt` to ask the queue to release it for later, delete it, or
/// fail it without retrying. Each request takes effect once `handle` returns, and a later
/// request replaces an earlier one:
///
/// ```no_run
/// use laravel::container::Inject;
/// use laravel::queue::{Attempt, job};
/// use laravel::time::ToSpan;
/// # pub struct AudioProcessor;
/// # impl AudioProcessor { async fn is_busy(&self) -> bool { false } }
///
/// #[derive(serde::Serialize, serde::Deserialize)]
/// pub struct ProcessPodcast {
///     pub podcast_id: i64,
/// }
///
/// #[job]
/// impl ProcessPodcast {
///     async fn handle(self, audio: Inject<AudioProcessor>, attempt: &Attempt) {
///         if audio.is_busy().await {
///             attempt.release(30.seconds());
///         }
///     }
/// }
/// ```
#[derive(Debug)]
pub struct Attempt {
    id: JobId,
    name: &'static str,
    connection: String,
    queue: String,
    number: u32,
    requested: Mutex<Option<Requested>>,
    chain: Mutex<Vec<Link>>,
    debounce_id: Option<String>,
    batch: Option<BatchId>,
    batch_changes: Mutex<BatchChanges>,
}

#[derive(Debug)]
pub(crate) enum Requested {
    Release(Duration),
    Delete,
    Fail(Error),
}

impl Attempt {
    pub(crate) fn new(payload: &Payload, name: &'static str, place: Place<'_>) -> Self {
        Self {
            id: payload.id,
            name,
            connection: place.connection.to_owned(),
            queue: place.queue.to_owned(),
            number: place.number,
            requested: Mutex::new(None),
            chain: Mutex::new(payload.chain.jobs.clone()),
            debounce_id: payload.debounce_id.clone(),
            batch: payload.batch,
            batch_changes: Mutex::default(),
        }
    }

    /// The job's ID, assigned when it was dispatched.
    #[must_use]
    pub const fn id(&self) -> JobId {
        self.id
    }

    /// The job's name, as `#[job]` registered it.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// The connection the job came from, such as `database`.
    #[must_use]
    pub fn connection(&self) -> &str {
        &self.connection
    }

    /// The queue the job came from, such as `default`.
    #[must_use]
    pub fn queue(&self) -> &str {
        &self.queue
    }

    /// Which run this is, starting at 1.
    #[must_use]
    pub const fn number(&self) -> u32 {
        self.number
    }

    pub(crate) fn debounce_id(&self) -> Option<&str> {
        self.debounce_id.as_deref()
    }

    /// Put the job back on its queue, to run again after `delay`. The next run is another attempt,
    /// so it counts toward the job's tries. The `sync` connection doesn't run jobs again.
    pub fn release(&self, delay: impl Into<ZonedArithmetic>) {
        self.request(Requested::Release(crate::clock::exact_duration(delay)));
    }

    /// Remove the job from its queue without running it again or failing it.
    pub fn delete(&self) {
        self.request(Requested::Delete);
    }

    /// Fail the job for good, without retrying it: its `failed` hook runs with `error`.
    pub fn fail(&self, error: impl Into<Error>) {
        self.request(Requested::Fail(error.into()));
    }

    /// Run `jobs` next, in order, before the rest of the chain: a job, a tuple of jobs, or an
    /// iterable of jobs of one type. A job that isn't in a chain starts one. The jobs join the
    /// chain only if this attempt succeeds or deletes the job.
    ///
    /// If a job can't be encoded, this calls [`fail`](Self::fail) with the encoding error.
    pub fn prepend_to_chain<Kind>(&self, jobs: impl IntoJobs<Kind>) {
        match jobs.into_links() {
            Ok(links) => {
                self.chain().splice(0..0, links);
            }
            Err(error) => self.fail(error),
        }
    }

    /// Run `jobs` at the end of the chain, in order, after every job already in it: a job, a tuple
    /// of jobs, or an iterable of jobs of one type. A job that isn't in a chain starts one.
    /// The jobs join the chain only if this attempt succeeds or deletes the job.
    ///
    /// If a job can't be encoded, this calls [`fail`](Self::fail) with the encoding error.
    pub fn append_to_chain<Kind>(&self, jobs: impl IntoJobs<Kind>) {
        match jobs.into_links() {
            Ok(links) => self.chain().extend(links),
            Err(error) => self.fail(error),
        }
    }

    /// The ID of the batch the job belongs to.
    #[must_use]
    pub const fn batch_id(&self) -> Option<BatchId> {
        self.batch
    }

    /// Add `jobs` to the job's batch: a job or chain, a tuple of jobs and chains, or an iterable
    /// of them. They join the batch, and are dispatched where its jobs go, only if this
    /// attempt succeeds or deletes the job. The batch doesn't finish before they've run.
    ///
    /// If the job isn't one of a batch's jobs, or a job can't be encoded, this calls
    /// [`fail`](Self::fail) with the error.
    pub fn add_to_batch<Kind>(&self, jobs: impl IntoBatchJobs<Kind>) {
        if self.batch.is_none() {
            self.fail(Error::msg(
                500,
                format!(
                    "the job `{}` added jobs to its batch, but it isn't one of a batch's jobs",
                    self.name
                ),
            ));
            return;
        }

        match jobs.into_chains() {
            Ok(chains) => self.batch_changes().added.extend(chains),
            Err(error) => self.fail(error),
        }
    }

    /// Cancel the job's batch once this attempt ends, however it ends. The batch's jobs that
    /// haven't run yet are skipped, and its `then` callbacks never run. A job that isn't one of a
    /// batch's jobs ignores this.
    pub fn cancel_batch(&self) {
        self.batch_changes().cancel = true;
    }

    fn batch_changes(&self) -> std::sync::MutexGuard<'_, BatchChanges> {
        self.batch_changes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn take_batch_changes(&self) -> BatchChanges {
        std::mem::take(&mut *self.batch_changes())
    }

    fn chain(&self) -> std::sync::MutexGuard<'_, Vec<Link>> {
        self.chain.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn take_chain(&self) -> Vec<Link> {
        std::mem::take(&mut *self.chain())
    }

    fn request(&self, requested: Requested) {
        let replaced = self
            .requested
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(requested);
        drop(replaced);
    }

    pub(crate) fn take_request(&self) -> Option<Requested> {
        self.requested.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}
