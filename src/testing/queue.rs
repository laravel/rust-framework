use std::error::Error as StdError;
use std::future::{Future, IntoFuture};
use std::pin::Pin;

use jiff::ZonedArithmetic;
use tracing::Instrument;

use crate::context::Context;
use crate::queue::{
    Batch, BatchId, Callback, Catch, EncodedJob, Finally, Job, JobList, Link, Outcome, Payload, Place, Ran, Then,
};
use crate::{Application, Error};

/// Run one attempt of a job in-process and assert how it ended, without a queue or worker.
///
/// The job goes through its payload as a worker's would, so it must survive serialization, and
/// runs in a fresh context of the application. A failure doesn't run its `failed` hook, and a
/// success doesn't dispatch the jobs it added to its chain: [`TestJobResult::chain`] lists them.
/// A job run [`in_batch`](TestJob::in_batch) doesn't touch a batch either:
/// [`TestJobResult::added_to_batch`] lists the jobs it added to its batch.
///
/// ```
/// use laravel::queue::{Attempt, job};
/// use laravel::testing::RunsJobs;
/// use laravel::time::ToSpan;
///
/// #[derive(serde::Serialize, serde::Deserialize)]
/// struct ProcessPodcast { podcast_id: i64 }
///
/// #[job(tries = 3)]
/// impl ProcessPodcast {
///     async fn handle(self, attempt: &Attempt) {
///         if attempt.number() < 3 {
///             attempt.release(30.seconds());
///         }
///     }
/// }
///
/// let app = laravel::Application::configure()
///     .replace_env(laravel::config::Env::default())
///     .create();
/// laravel::testing::__run(async {
///     app.job(ProcessPodcast { podcast_id: 42 }).await.assert_released_after(30.seconds());
///     app.job(ProcessPodcast { podcast_id: 42 }).attempt(3).await.assert_succeeded();
/// });
/// ```
pub trait RunsJobs {
    /// Run one attempt of `job`, its first unless [`TestJob::attempt`] says otherwise.
    fn job<J: Job>(&self, job: J) -> TestJob<J>;

    /// Call one of `callback`'s methods, as a worker would when a batch or chain reaches its
    /// point, against a batch that only exists for the test. See [`TestCallback`].
    fn callback<C: Callback>(&self, callback: C) -> TestCallback<C>;
}

impl RunsJobs for Application {
    fn job<J: Job>(&self, job: J) -> TestJob<J> {
        TestJob {
            application: self.clone(),
            job,
            attempt: 1,
            batch: None,
        }
    }

    fn callback<C: Callback>(&self, callback: C) -> TestCallback<C> {
        TestCallback {
            application: self.clone(),
            callback,
            batch: FakeBatch::default(),
        }
    }
}

/// A pending attempt of a job. Await it to run the job.
#[derive(Debug)]
#[must_use = "a test job does nothing unless awaited"]
pub struct TestJob<J> {
    application: Application,
    job: J,
    attempt: u32,
    batch: Option<BatchId>,
}

impl<J: Job> TestJob<J> {
    /// Run as this attempt, starting at 1, as [`Attempt::number`](crate::queue::Attempt::number) reports.
    pub fn attempt(mut self, number: u32) -> Self {
        self.attempt = number.max(1);
        self
    }

    /// Run as one of a batch's jobs, so [`Attempt::batch_id`](crate::queue::Attempt::batch_id)
    /// returns an ID, and the job can add jobs to its batch and cancel it. No batch is stored.
    ///
    /// # Panics
    ///
    /// Panics when the system's random number generator fails.
    pub fn in_batch(mut self) -> Self {
        self.batch = Some(BatchId::generate().expect("the system generates random IDs"));
        self
    }

    async fn run(self) -> TestJobResult {
        let Self {
            application,
            job,
            attempt,
            batch,
        } = self;

        application
            .scope(async move {
                let context = Context::expect("laravel::testing::RunsJobs::job()");
                let connection = crate::queue::manager().default_connection().to_owned();
                let queue = J::options().queue.unwrap_or("default");
                let ran = match EncodedJob::new(job).map(|job| Payload::new(job, &context.values())) {
                    Ok(mut payload) => {
                        payload.debounce_id = None;
                        payload.batch = batch;
                        let place = Place {
                            connection: &connection,
                            queue,
                            number: attempt,
                        };
                        payload.run(place).instrument(payload.span(place)).await
                    }
                    Err(error) => Ran {
                        outcome: Outcome::Failed { error, retry: false },
                        chain: Default::default(),
                        batch: Default::default(),
                        context: None,
                    },
                };

                TestJobResult {
                    job: J::NAME,
                    outcome: ran.outcome,
                    chain: JobList::new(ran.chain.jobs),
                    added_to_batch: JobList::new(
                        ran.batch
                            .added
                            .into_iter()
                            .filter_map(|chain| chain.jobs.into_iter().next())
                            .collect::<Vec<Link>>(),
                    ),
                    cancelled_batch: ran.batch.cancel,
                }
            })
            .await
    }
}

impl<J: Job> IntoFuture for TestJob<J> {
    type Output = TestJobResult;
    type IntoFuture = Pin<Box<dyn Future<Output = TestJobResult> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}

/// How one attempt of a job ended.
#[derive(Debug)]
pub struct TestJobResult {
    job: &'static str,
    outcome: Outcome,
    chain: JobList,
    added_to_batch: JobList,
    cancelled_batch: bool,
}

impl TestJobResult {
    /// The jobs the attempt added to its chain with
    /// [`Attempt::prepend_to_chain`](crate::queue::Attempt::prepend_to_chain) and
    /// [`append_to_chain`](crate::queue::Attempt::append_to_chain), in the order they'd run.
    #[must_use]
    pub const fn chain(&self) -> &JobList {
        &self.chain
    }

    /// The jobs the attempt added to its batch with
    /// [`Attempt::add_to_batch`](crate::queue::Attempt::add_to_batch), in order. For a chain,
    /// this lists its first job.
    #[must_use]
    pub const fn added_to_batch(&self) -> &JobList {
        &self.added_to_batch
    }

    /// Assert that the attempt cancelled its batch with
    /// [`Attempt::cancel_batch`](crate::queue::Attempt::cancel_batch).
    ///
    /// # Panics
    ///
    /// Panics when it didn't.
    #[track_caller]
    pub fn assert_batch_cancelled(&self) -> &Self {
        assert!(
            self.cancelled_batch,
            "expected job `{}` to cancel its batch, but it {} without cancelling it",
            self.job,
            self.ended(),
        );
        self
    }

    /// The error the job returned, or failed with, if it failed.
    #[must_use]
    pub const fn error(&self) -> Option<&Error> {
        match &self.outcome {
            Outcome::Failed { error, .. } => Some(error),
            Outcome::Succeeded | Outcome::Released(_) | Outcome::Deleted | Outcome::Debounced | Outcome::Skipped => {
                None
            }
        }
    }

    /// Assert that the job finished without failing, releasing or deleting itself.
    ///
    /// # Panics
    ///
    /// Panics when it ended any other way.
    #[track_caller]
    pub fn assert_succeeded(&self) -> &Self {
        assert!(
            matches!(self.outcome, Outcome::Succeeded),
            "expected job `{}` to succeed, but it {}",
            self.job,
            self.ended(),
        );
        self
    }

    /// Assert that the job released itself back to its queue, after any delay.
    ///
    /// # Panics
    ///
    /// Panics when it ended any other way.
    #[track_caller]
    pub fn assert_released(&self) -> &Self {
        assert!(
            matches!(self.outcome, Outcome::Released(_)),
            "expected job `{}` to be released, but it {}",
            self.job,
            self.ended(),
        );
        self
    }

    /// Assert that the job released itself back to its queue with this delay.
    ///
    /// # Panics
    ///
    /// Panics when it ended any other way, or with another delay.
    #[track_caller]
    pub fn assert_released_after(&self, delay: impl Into<ZonedArithmetic>) -> &Self {
        let expected = crate::clock::exact_duration(delay);
        assert!(
            matches!(self.outcome, Outcome::Released(delay) if delay == expected),
            "expected job `{}` to be released for {expected:?}, but it {}",
            self.job,
            self.ended(),
        );
        self
    }

    /// Assert that the job deleted itself.
    ///
    /// # Panics
    ///
    /// Panics when it ended any other way.
    #[track_caller]
    pub fn assert_deleted(&self) -> &Self {
        assert!(
            matches!(self.outcome, Outcome::Deleted),
            "expected job `{}` to be deleted, but it {}",
            self.job,
            self.ended(),
        );
        self
    }

    /// Assert that the job failed: it returned an error, panicked, or failed itself.
    ///
    /// # Panics
    ///
    /// Panics when it ended any other way.
    #[track_caller]
    pub fn assert_failed(&self) -> &Self {
        assert!(
            self.error().is_some(),
            "expected job `{}` to fail, but it {}",
            self.job,
            self.ended(),
        );
        self
    }

    /// Assert that the job failed with an error of this type.
    ///
    /// # Panics
    ///
    /// Panics when it didn't fail, or failed with another error.
    #[track_caller]
    pub fn assert_failed_with<E: StdError + Send + Sync + 'static>(&self) -> &Self {
        assert!(
            self.error().is_some_and(Error::is::<E>),
            "expected job `{}` to fail with `{}`, but it {}",
            self.job,
            std::any::type_name::<E>(),
            self.ended(),
        );
        self
    }

    fn ended(&self) -> String {
        match &self.outcome {
            Outcome::Succeeded => "succeeded".to_owned(),
            Outcome::Released(delay) => format!("was released for {delay:?}"),
            Outcome::Deleted => "was deleted".to_owned(),
            Outcome::Debounced => "was debounced".to_owned(),
            Outcome::Skipped => "was skipped".to_owned(),
            Outcome::Failed { error, .. } => format!("failed: {error}"),
        }
    }
}

/// A [callback](macro@crate::queue::callback) waiting to be called in a test. Await
/// [`then`](Self::then), [`catch`](Self::catch) or [`finally`](Self::finally) to call that method
/// in a fresh context of the application, as a worker would.
///
/// The method receives a `&Batch` that isn't stored. By default it looks like a batch of one job
/// at that point: succeeded and finished for `then` and `finally`, and failed for `catch`. The
/// setters change its counts.
///
/// ```
/// use laravel::queue::{Batch, callback};
/// use laravel::testing::RunsJobs;
///
/// #[derive(serde::Serialize, serde::Deserialize)]
/// struct ImportFinished { import_id: i64 }
///
/// #[callback]
/// impl ImportFinished {
///     async fn finally(self, batch: &Batch) -> laravel::Result<()> {
///         if batch.has_failures() {
///             return Err(laravel::Error::msg(500, "the import has failures"));
///         }
///         Ok(())
///     }
/// }
///
/// let app = laravel::Application::configure()
///     .replace_env(laravel::config::Env::default())
///     .create();
/// laravel::testing::__run(async {
///     app.callback(ImportFinished { import_id: 7 }).finally().await.assert_succeeded();
///     app.callback(ImportFinished { import_id: 7 })
///         .total_jobs(3)
///         .failed_jobs(1)
///         .finally()
///         .await
///         .assert_failed();
/// });
/// ```
#[derive(Debug)]
#[must_use = "a test callback does nothing until one of its methods is awaited"]
pub struct TestCallback<C> {
    application: Application,
    callback: C,
    batch: FakeBatch,
}

#[derive(Debug, Default)]
struct FakeBatch {
    name: Option<String>,
    total: Option<u64>,
    pending: Option<u64>,
    failed: Option<u64>,
    cancelled: bool,
}

impl<C: Callback> TestCallback<C> {
    /// Name the batch, as [`Batch::name`] reports it.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.batch.name = Some(name.into());
        self
    }

    /// Give the batch this many jobs. Defaults to 1.
    pub const fn total_jobs(mut self, jobs: u64) -> Self {
        self.batch.total = Some(jobs);
        self
    }

    /// Leave this many of the batch's jobs pending. Defaults to the failed jobs for `catch`, and
    /// to none otherwise, which finishes the batch.
    pub const fn pending_jobs(mut self, jobs: u64) -> Self {
        self.batch.pending = Some(jobs);
        self
    }

    /// Count this many of the batch's jobs as failed. Defaults to 1 for `catch`, and to none
    /// otherwise.
    pub const fn failed_jobs(mut self, jobs: u64) -> Self {
        self.batch.failed = Some(jobs);
        self
    }

    /// Mark the batch as cancelled.
    pub const fn cancelled(mut self) -> Self {
        self.batch.cancelled = true;
        self
    }

    async fn call<F, Fut>(self, failing: bool, call: F) -> TestCallbackResult
    where
        F: FnOnce(C, Batch) -> Fut + Send + 'static,
        Fut: Future<Output = crate::Result<()>> + Send,
    {
        let Self {
            application,
            callback,
            batch,
        } = self;
        let failed = batch.failed.unwrap_or(u64::from(failing));
        let pending = batch.pending.unwrap_or(failed);
        let total = batch.total.unwrap_or(1).max(pending).max(failed);

        let result = application
            .scope(async move {
                let now = jiff::Timestamp::try_from(crate::clock::system_now()).unwrap_or(jiff::Timestamp::UNIX_EPOCH);
                let batch = Batch::new(
                    BatchId::generate()?,
                    batch.name,
                    (total, pending, failed),
                    now,
                    batch.cancelled.then_some(now),
                    (pending == 0).then_some(now),
                );
                crate::queue::catch(call(callback, batch)).await
            })
            .await;

        TestCallbackResult {
            callback: C::NAME,
            result,
        }
    }
}

impl<C: Then> TestCallback<C> {
    /// Call the callback's `then`, as a batch whose jobs all succeeded does.
    pub fn then(self) -> impl Future<Output = TestCallbackResult> + Send {
        self.call(false, |callback, batch| async move { callback.then(&batch).await })
    }
}

impl<C: Catch> TestCallback<C> {
    /// Call the callback's `catch` with `error`, as the worker does when a job fails for good.
    pub fn catch(self, error: impl Into<Error>) -> impl Future<Output = TestCallbackResult> + Send {
        let error = error.into();

        self.call(true, |callback, batch| async move {
            callback.catch(Some(&batch), &error).await
        })
    }
}

impl<C: Finally> TestCallback<C> {
    /// Call the callback's `finally`, as a batch whose jobs have all run does.
    pub fn finally(self) -> impl Future<Output = TestCallbackResult> + Send {
        self.call(false, |callback, batch| async move { callback.finally(&batch).await })
    }
}

/// How a callback the test called ended.
#[derive(Debug)]
pub struct TestCallbackResult {
    callback: &'static str,
    result: crate::Result<()>,
}

impl TestCallbackResult {
    /// The error the callback returned, or panicked with, if it failed.
    #[must_use]
    pub fn error(&self) -> Option<&Error> {
        self.result.as_ref().err()
    }

    /// Assert that the callback returned without an error.
    ///
    /// # Panics
    ///
    /// Panics when it failed.
    #[track_caller]
    pub fn assert_succeeded(&self) -> &Self {
        if let Err(error) = &self.result {
            panic!(
                "expected callback `{}` to succeed, but it failed: {error}",
                self.callback
            );
        }
        self
    }

    /// Assert that the callback returned an error or panicked.
    ///
    /// # Panics
    ///
    /// Panics when it succeeded.
    #[track_caller]
    pub fn assert_failed(&self) -> &Self {
        assert!(
            self.result.is_err(),
            "expected callback `{}` to fail, but it succeeded",
            self.callback
        );
        self
    }
}
