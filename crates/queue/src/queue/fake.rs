use super::QueueManagerInternals as _;
use std::any::type_name;
use std::collections::HashSet;
use std::fmt;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::Value;

use super::batch::{BatchId, BatchSpec};
use super::callback::{Callback, EncodedCallback};
use super::chain::Link;
use super::payload::Payload;
use super::queueable::ModelRows;
use super::{Job, JobId, QueueManager, Queueable};
use crate::context::{Context, Internals};
use crate::testing::fake_stack::{FakeGuard, FakeStack};
use crate::time::ExactDuration;

/// Record this application's dispatched jobs without pushing or running them.
///
/// Keep the returned handle alive while exercising the application. Dropping it removes this
/// fake, and an enclosing fake becomes active again. The newest fake controls dispatch, including when it
/// only selects certain jobs. HTTP requests, console commands and application scopes share the
/// same fake, and separate applications never share one.
///
/// The fake still encodes each recorded job. Assertions that read a job, such as
/// [`assert_pushed_where`](QueueFake::assert_pushed_where), decode it as a worker would, so a job
/// that the queue can't read back fails them. They read its models as you dispatched them but
/// without their relationships, and with no database query.
///
/// # Panics
///
/// Panics outside an application context.
///
/// ```
/// use laravel::{Application, queue};
///
/// #[derive(laravel::queue::Queueable)]
/// struct ProcessPodcast { podcast_id: i64 }
///
/// #[queue::job]
/// impl ProcessPodcast {
///     async fn handle(self) {}
/// }
///
/// let app = Application::configure()
///     .replace_env(laravel::config::Env::default())
///     .create();
/// laravel::testing::__run(app.scope(async || {
///     let queue = queue::fake();
///     ProcessPodcast { podcast_id: 42 }.dispatch().on_queue("podcasts").await.unwrap();
///     queue.assert_pushed::<ProcessPodcast>();
///     queue.assert_pushed_where::<ProcessPodcast>(|job| job.podcast_id == 42 && job.queue() == "podcasts");
/// }));
/// ```
#[track_caller]
pub fn fake() -> QueueFake {
    let manager = QueueManager::of(Context::expect("laravel::queue::fake()").services());

    QueueFake {
        recording: manager.fakes.push(),
    }
}

/// An active queue fake and its typed assertions.
///
/// The handle isn't cloneable, because its lifetime decides when the fake is active.
#[must_use = "bind the queue fake to a name, as in `let queue = queue::fake();`, because dropping it restores dispatch, and `let _ = ..` drops it straight away"]
pub struct QueueFake {
    recording: FakeGuard<Recording>,
}

impl QueueFake {
    /// Fake only selected jobs, letting others be pushed normally without recording them.
    ///
    /// The first call switches from all jobs to a selection, and further calls add jobs.
    /// Configure the selection before dispatching jobs.
    #[must_use = "keep the selected queue fake alive while exercising the application"]
    pub fn only<J: Job>(self) -> Self {
        self.recording
            .state()
            .only
            .get_or_insert_with(HashSet::new)
            .insert(J::NAME);
        self
    }

    /// Fake every job except these, which are pushed normally without being recorded. Further
    /// calls add jobs. Configure the selection before dispatching jobs.
    #[must_use = "keep the selected queue fake alive while exercising the application"]
    pub fn except<J: Job>(self) -> Self {
        self.recording.state().except.insert(J::NAME);
        self
    }

    /// The recorded jobs of this type, in dispatch order, each as a worker would read it.
    ///
    /// # Panics
    ///
    /// Panics when a recorded job's payload doesn't decode.
    pub fn pushed<J: Job>(&self) -> Vec<Pushed<J>> {
        let records: Vec<Record> = self
            .recording
            .state()
            .records
            .iter()
            .filter(|record| record.payload.job == J::NAME)
            .cloned()
            .collect();

        // Check outside the lock, since deserialization may reenter the application...
        records
            .into_iter()
            .map(|record| Pushed {
                job: dispatched::<J>(&record.payload.dispatched, record.payload.data, "job"),
                id: record.payload.id,
                connection: record.connection,
                queue: record.queue,
                delay: record.delay,
                chain: JobList(record.payload.chain.jobs),
                catch: CallbackList(record.payload.chain.catch),
            })
            .collect()
    }

    /// Assert that at least one job of this type was dispatched.
    ///
    /// # Panics
    ///
    /// Panics when none was recorded, naming the expected and recorded jobs.
    #[track_caller]
    pub fn assert_pushed<J: Job>(&self) -> &Self {
        assert!(
            self.count::<J>() > 0,
            "expected job `{}` to be pushed at least once; recorded jobs: {:?}",
            type_name::<J>(),
            self.recorded_names(),
        );
        self
    }

    /// Assert that at least one job of this type satisfies the predicate. It receives a [`Pushed`],
    /// which dereferences to the job and also tells its queue, connection and delay.
    ///
    /// # Panics
    ///
    /// Panics when no matching job was recorded, or if the predicate panics.
    #[track_caller]
    pub fn assert_pushed_where<J: Job>(&self, predicate: impl Fn(&Pushed<J>) -> bool) -> &Self {
        let jobs = self.pushed::<J>();
        assert!(
            jobs.iter().any(&predicate),
            "expected job `{}` matching the predicate; recorded {} job(s) of this type",
            type_name::<J>(),
            jobs.len(),
        );
        self
    }

    /// Assert the exact number of dispatches of this job, including zero.
    ///
    /// # Panics
    ///
    /// Panics when the count differs.
    #[track_caller]
    pub fn assert_pushed_times<J: Job>(&self, expected: usize) -> &Self {
        let actual = self.count::<J>();
        assert_eq!(
            actual,
            expected,
            "expected job `{}` to be pushed {expected} time(s), but recorded {actual}",
            type_name::<J>(),
        );
        self
    }

    /// Assert that this job was not dispatched.
    ///
    /// # Panics
    ///
    /// Panics when one or more jobs of this type were recorded.
    #[track_caller]
    pub fn assert_not_pushed<J: Job>(&self) -> &Self {
        self.assert_pushed_times::<J>(0)
    }

    /// Assert that no job of this type satisfies the predicate, though others of its type may
    /// have been dispatched.
    ///
    /// # Panics
    ///
    /// Panics when a matching job was recorded, or if the predicate panics.
    #[track_caller]
    pub fn assert_not_pushed_where<J: Job>(&self, predicate: impl Fn(&Pushed<J>) -> bool) -> &Self {
        let jobs = self.pushed::<J>();
        let matching = jobs.iter().filter(|job| predicate(job)).count();
        assert!(
            matching == 0,
            "unexpected job `{}` matching the predicate: {matching} of {} recorded job(s) of this type match",
            type_name::<J>(),
            jobs.len(),
        );
        self
    }

    /// Assert that a chain of these job types was dispatched: a job of the first type, with the
    /// others as the rest of its chain, in order, as
    /// `assert_chained::<(ShipOrder, RecordShipment)>()`.
    ///
    /// To check the jobs' data, read [`Pushed::chain`] in
    /// [`assert_pushed_where`](Self::assert_pushed_where).
    ///
    /// # Panics
    ///
    /// Panics when no job of the first type was recorded with that chain, naming the recorded
    /// chains.
    #[track_caller]
    pub fn assert_chained<C: JobTypes>(&self) -> &Self {
        let expected = C::names();
        let (first, rest) = expected.split_first().expect("a tuple of job types has at least one");
        let chains = self.chains(first);
        assert!(
            chains.iter().any(|chain| chain == rest),
            "expected job `{first}` to be pushed with the chain {rest:?}; recorded chains of `{first}`: {chains:?}",
        );
        self
    }

    /// Assert that a job of this type was dispatched without a chain.
    ///
    /// # Panics
    ///
    /// Panics when every recorded job of this type has a chain, or none was recorded.
    #[track_caller]
    pub fn assert_pushed_without_chain<J: Job>(&self) -> &Self {
        let chains = self.chains(J::NAME);
        assert!(
            chains.iter().any(Vec::is_empty),
            "expected job `{}` to be pushed without a chain; recorded chains of `{}`: {chains:?}",
            type_name::<J>(),
            J::NAME,
        );
        self
    }

    fn chains(&self, name: &str) -> Vec<Vec<String>> {
        self.recording
            .state()
            .records
            .iter()
            .filter(|record| record.payload.job == name)
            .map(|record| {
                record
                    .payload
                    .chain
                    .jobs
                    .iter()
                    .map(|link| link.name().to_owned())
                    .collect()
            })
            .collect()
    }

    /// The batches dispatched while this fake was active, in dispatch order. The fake records
    /// every batch, whatever [`only`](Self::only) and [`except`](Self::except) select, and pushes
    /// none of their jobs.
    pub fn batches(&self) -> Vec<PushedBatch> {
        self.recording
            .state()
            .batches
            .iter()
            .map(|batch| PushedBatch(batch.spec.clone()))
            .collect()
    }

    /// Assert that a batch satisfying the predicate was dispatched. It receives a [`PushedBatch`],
    /// which tells the batch's jobs, name and options.
    ///
    /// # Panics
    ///
    /// Panics when no matching batch was recorded, or if the predicate panics.
    #[track_caller]
    pub fn assert_batched(&self, predicate: impl Fn(&PushedBatch) -> bool) -> &Self {
        let batches = self.batches();
        assert!(
            batches.iter().any(predicate),
            "expected a batch matching the predicate; recorded {} batch(es)",
            batches.len(),
        );
        self
    }

    /// Assert the exact number of batches dispatched, including zero.
    ///
    /// # Panics
    ///
    /// Panics when the count differs.
    #[track_caller]
    pub fn assert_batch_count(&self, expected: usize) -> &Self {
        let actual = self.recording.state().batches.len();
        assert_eq!(
            actual, expected,
            "expected {expected} batch(es) to be dispatched, but recorded {actual}"
        );
        self
    }

    /// Assert that no batch was dispatched.
    ///
    /// # Panics
    ///
    /// Panics when a batch was recorded, naming the jobs of each.
    #[track_caller]
    pub fn assert_nothing_batched(&self) -> &Self {
        let batches: Vec<Vec<String>> = self
            .batches()
            .iter()
            .map(|batch| batch.jobs().names().into_iter().map(str::to_owned).collect())
            .collect();
        assert!(
            batches.is_empty(),
            "expected no batches to be dispatched; recorded batches of: {batches:?}"
        );
        self
    }

    /// Assert that this fake recorded no jobs. For a selective fake, this checks only the
    /// selected jobs.
    ///
    /// # Panics
    ///
    /// Panics when any job was recorded, naming the recorded jobs.
    #[track_caller]
    pub fn assert_nothing_pushed(&self) -> &Self {
        let names = self.recorded_names();
        assert!(
            names.is_empty(),
            "expected no jobs to be pushed; recorded jobs: {names:?}"
        );
        self
    }

    fn count<J: Job>(&self) -> usize {
        self.recording
            .state()
            .records
            .iter()
            .filter(|record| record.payload.job == J::NAME)
            .count()
    }

    fn recorded_names(&self) -> Vec<String> {
        self.recording
            .state()
            .records
            .iter()
            .map(|record| record.payload.job.clone())
            .collect()
    }
}

impl fmt::Debug for QueueFake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QueueFake")
            .field("recorded_jobs", &self.recorded_names())
            .finish_non_exhaustive()
    }
}

/// A job a [`QueueFake`] recorded, as a worker would read it. Dereferences to the job, but its own
/// methods, such as `connection`, `queue`, `delay` and `chain`, take precedence over job methods
/// with the same name, so call those through [`job`](Self::job). Job fields are unaffected.
#[derive(Debug)]
pub struct Pushed<J> {
    job: Arc<J>,
    id: JobId,
    connection: String,
    queue: String,
    delay: Duration,
    chain: JobList,
    catch: CallbackList,
}

impl<J> Clone for Pushed<J> {
    fn clone(&self) -> Self {
        Self {
            job: Arc::clone(&self.job),
            id: self.id,
            connection: self.connection.clone(),
            queue: self.queue.clone(),
            delay: self.delay,
            chain: self.chain.clone(),
            catch: self.catch.clone(),
        }
    }
}

impl<J> Pushed<J> {
    /// The job.
    pub fn job(&self) -> &J {
        &self.job
    }

    /// The job's ID.
    pub const fn id(&self) -> JobId {
        self.id
    }

    /// The connection it was dispatched to, such as `database`.
    pub fn connection(&self) -> &str {
        &self.connection
    }

    /// The queue it was dispatched to, such as `default`.
    pub fn queue(&self) -> &str {
        &self.queue
    }

    /// How long it was delayed, from when it was pushed. It compares with the span or
    /// duration you dispatched it with, as in `job.delay() == 5.minutes()`.
    pub fn delay(&self) -> ExactDuration {
        self.delay.into()
    }

    /// The jobs chained after it, in the order they'll run.
    pub const fn chain(&self) -> &JobList {
        &self.chain
    }

    /// The callbacks its chain calls if a job in the chain fails for good.
    pub const fn chain_catch(&self) -> &CallbackList {
        &self.catch
    }
}

/// Jobs waiting in a chain or a batch, as a test sees them: each job's name, and the job as you
/// dispatched it. A batch that's a step of a chain is named `batch`, and [`batch`](Self::batch)
/// returns it.
#[derive(Debug, Clone, Default)]
pub struct JobList(Vec<Link>);

impl JobList {
    #[doc(hidden)]
    pub const fn new(jobs: Vec<Link>) -> Self {
        Self(jobs)
    }

    /// How many jobs there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Each job's name, in order, as `Job::NAME` gives it, and `batch` for a batch.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.0.iter().map(Link::name).collect()
    }

    /// The job at `index` as a worker would read it, or `None` when there's no job there or it's
    /// another type.
    ///
    /// # Panics
    ///
    /// Panics when the job at `index` is of this type but its payload doesn't decode.
    #[must_use]
    pub fn get<J: Job>(&self, index: usize) -> Option<Arc<J>> {
        let Some(Link::Job(job)) = self.0.get(index) else {
            return None;
        };
        if job.job != J::NAME {
            return None;
        }

        Some(dispatched(&job.dispatched, job.data.clone(), "chained job"))
    }

    /// The batch at `index`, or `None` when there's no batch there.
    #[must_use]
    pub fn batch(&self, index: usize) -> Option<PushedBatch> {
        match self.0.get(index)? {
            Link::Batch { batch } => Some(PushedBatch((**batch).clone())),
            Link::Job(_) => None,
        }
    }
}

/// A batch's or chain's callbacks, as a test sees them: each callback's name, and the callback as
/// you dispatched it.
#[derive(Debug, Clone, Default)]
pub struct CallbackList(Vec<EncodedCallback>);

impl CallbackList {
    /// How many callbacks there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Each callback's name, in order, as `Callback::NAME` gives it.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.0.iter().map(|callback| callback.callback.as_str()).collect()
    }

    /// The callback at `index` as a worker would read it, or `None` when there's no callback there
    /// or it's another type.
    ///
    /// # Panics
    ///
    /// Panics when the callback at `index` is of this type but its payload doesn't decode.
    #[must_use]
    pub fn get<C: Callback>(&self, index: usize) -> Option<Arc<C>> {
        let callback = self.0.get(index).filter(|callback| callback.callback == C::NAME)?;

        Some(dispatched(&callback.dispatched, callback.data.clone(), "callback"))
    }
}

/// A batch a [`QueueFake`] recorded, or a batch that's a step of a chain: its jobs, name and
/// options.
#[derive(Debug, Clone)]
pub struct PushedBatch(BatchSpec);

impl PushedBatch {
    /// The batch's ID, which awaiting its dispatch returned.
    #[must_use]
    pub const fn id(&self) -> BatchId {
        self.0.id
    }

    /// The batch's name, if it has one.
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        self.0.name.as_deref()
    }

    /// The batch's jobs, in the order they were given. For a chain, this is its first job.
    #[must_use]
    pub fn jobs(&self) -> JobList {
        JobList(
            self.0
                .jobs
                .iter()
                .filter_map(|chain| chain.jobs.first().cloned())
                .collect(),
        )
    }

    /// The jobs chained after the batch's job at `index`, in the order they'll run. Empty for a
    /// job that isn't a chain.
    #[must_use]
    pub fn chain(&self, index: usize) -> JobList {
        JobList(
            self.0
                .jobs
                .get(index)
                .map(|chain| chain.jobs.iter().skip(1).cloned().collect())
                .unwrap_or_default(),
        )
    }

    /// The callbacks the batch calls once every job has succeeded.
    #[must_use]
    pub fn then(&self) -> CallbackList {
        CallbackList(self.0.options.then.clone())
    }

    /// The callbacks the batch calls when its first job fails for good.
    #[must_use]
    pub fn catch(&self) -> CallbackList {
        CallbackList(self.0.options.catch.clone())
    }

    /// The callbacks the batch calls once every job has run.
    #[must_use]
    pub fn finally(&self) -> CallbackList {
        CallbackList(self.0.options.finally.clone())
    }

    /// Whether the batch keeps running when a job fails for good.
    #[must_use]
    pub const fn allows_failures(&self) -> bool {
        self.0.options.allow_failures
    }

    /// The connection the batch sends its jobs to, if it chose one.
    #[must_use]
    pub fn connection(&self) -> Option<&str> {
        self.0.options.connection.as_deref()
    }

    /// The queue the batch sends its jobs to, if it chose one.
    #[must_use]
    pub fn queue(&self) -> Option<&str> {
        self.0.options.queue.as_deref()
    }
}

/// A tuple of job types, such as `(ShipOrder, RecordShipment)`, naming a chain for
/// [`QueueFake::assert_chained`].
pub trait JobTypes {
    /// The jobs' names, in order.
    #[doc(hidden)]
    fn names() -> Vec<&'static str>;
}

macro_rules! job_types {
    ($($name:ident),+) => {
        impl<$($name: Job),+> JobTypes for ($($name,)+) {
            fn names() -> Vec<&'static str> {
                vec![$($name::NAME),+]
            }
        }
    };
}

job_types!(A);
job_types!(A, B);
job_types!(A, B, C);
job_types!(A, B, C, D);
job_types!(A, B, C, D, E);
job_types!(A, B, C, D, E, F);
job_types!(A, B, C, D, E, F, G);
job_types!(A, B, C, D, E, F, G, H);

impl<J> Deref for Pushed<J> {
    type Target = J;

    fn deref(&self) -> &J {
        &self.job
    }
}

/// The models of a job or callback as it was dispatched, without their relationships, kept
/// beside its encoded data so a queue fake's assertions can read them without a database.
/// Payloads read from a queue have none.
#[derive(Clone, Default)]
pub(crate) struct Dispatched(Option<Arc<ModelRows>>);

impl Dispatched {
    pub(crate) fn new(rows: ModelRows) -> Self {
        Self(Some(Arc::new(rows)))
    }
}

/// Payloads compare by their encoded data.
impl PartialEq for Dispatched {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl fmt::Debug for Dispatched {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Dispatched")
    }
}

/// The value decoded from its payload, with its models as they were dispatched, without their
/// relationships, as a worker would read them.
fn dispatched<Q: Queueable>(dispatched: &Dispatched, data: Value, kind: &str) -> Arc<Q> {
    let rows = dispatched
        .0
        .as_deref()
        .unwrap_or_else(|| panic!("the {kind} `{}` wasn't recorded by a queue fake", type_name::<Q>()));

    match Q::__assemble(data, rows) {
        Ok(value) => Arc::new(value),
        Err(error) => panic!(
            "the {kind} `{}` couldn't be decoded from its payload: {error}",
            type_name::<Q>()
        ),
    }
}

/// The application's active fakes.
#[derive(Debug, Default)]
pub(crate) struct Fakes(FakeStack<Recording>);

impl std::ops::Deref for Fakes {
    type Target = FakeStack<Recording>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Fakes {
    pub(super) fn record(&self, payload: &Payload, connection: &str, queue: &str, delay: Duration) -> bool {
        let Some(recording) = self.active() else {
            return false;
        };
        let mut state = recording.state();
        if !state.selects(&payload.job) {
            return false;
        }

        state.records.push(Record {
            payload: payload.clone(),
            connection: connection.to_owned(),
            queue: queue.to_owned(),
            delay,
        });
        true
    }

    pub(super) fn record_batch(&self, batch: &BatchSpec) -> bool {
        let Some(recording) = self.active() else {
            return false;
        };

        recording.state().batches.push(RecordedBatch {
            spec: batch.clone(),
            cancelled: false,
        });
        true
    }

    pub(super) fn find_batch(&self, id: BatchId) -> Option<(BatchSpec, bool)> {
        self.recordings().iter().find_map(|recording| {
            let state = recording.state();
            let batch = state.batches.iter().find(|batch| batch.spec.id == id)?;
            Some((batch.spec.clone(), batch.cancelled))
        })
    }

    pub(super) fn cancel_batch(&self, id: BatchId) -> bool {
        self.recordings().iter().any(|recording| {
            let mut state = recording.state();
            let Some(batch) = state.batches.iter_mut().find(|batch| batch.spec.id == id) else {
                return false;
            };
            batch.cancelled = true;
            true
        })
    }
}

#[derive(Default)]
pub(crate) struct Recording(Mutex<State>);

impl Recording {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Default)]
struct State {
    only: Option<HashSet<&'static str>>,
    except: HashSet<&'static str>,
    records: Vec<Record>,
    batches: Vec<RecordedBatch>,
}

struct RecordedBatch {
    spec: BatchSpec,
    cancelled: bool,
}

impl State {
    fn selects(&self, job: &str) -> bool {
        !self.except.contains(job) && self.only.as_ref().is_none_or(|jobs| jobs.contains(job))
    }
}

#[derive(Clone)]
struct Record {
    payload: Payload,
    connection: String,
    queue: String,
    delay: Duration,
}
