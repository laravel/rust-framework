use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::str::FromStr;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures_util::future::BoxFuture;
use jiff::ZonedDateTimeArithmetic;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Attempt, MiddlewareGroup, Queueable};
use crate::time::ExactDuration;
use crate::{Error, Result};

/// A [`Queueable`] struct with a handler, which the queue keeps and runs later.
///
/// Implement it with [`#[job]`](macro@super::job) on the struct's `impl`, which names the job,
/// reads its options and resolves the handler's services. The struct's fields are the job's data,
/// which the queue stores until the job runs.
pub trait Job: Queueable {
    /// The name the queue stores the job under and finds it by. It defaults to the type's path,
    /// so moving or renaming the type orphans jobs already queued, unless `#[job(name = "..")]`
    /// keeps it. Names must be unique: an application with two jobs of the same name, including
    /// jobs from packages, doesn't start.
    const NAME: &'static str;

    /// The job's queue, retries and timeout. Defaults to [`JobOptions::new`].
    #[must_use]
    fn options() -> JobOptions {
        JobOptions::new()
    }

    /// The middleware each attempt runs `handle` inside, the first outermost. The worker calls
    /// it before each attempt, so the middleware can depend on the job's data. Defaults to
    /// none.
    #[must_use]
    fn middleware(&self) -> MiddlewareGroup {
        MiddlewareGroup::new()
    }

    /// What tells this job's debounced dispatches apart: of the dispatches with the same ID, only
    /// the latest runs. Used only when the job sets `debounce_for`. Defaults to an empty ID, so
    /// every dispatch of the job shares one.
    ///
    /// The queue records each ID's latest dispatch in the default cache store. Dispatching fails
    /// when the cache can't be written, and a job runs when the worker can't read it, so a job
    /// may run more often than it should but is never lost. Before each run, including retries
    /// and runs after a release, and before its middleware, the queue removes a job that a later
    /// dispatch replaced, with the outcome [`JobOutcome::Debounced`](super::events::JobOutcome).
    /// A replaced job's chain doesn't run.
    ///
    /// A dispatch's own `delay` replaces `debounce_for`. A dispatch in a transaction replaces
    /// earlier ones when the transaction commits. When the connection refuses a dispatch, every
    /// earlier waiting dispatch runs. A dispatch made `max_wait` after a wait started runs, and
    /// the next starts a new wait, as does a job that starts its `handle`. A debounced job later
    /// in a chain claims its ID when the job before it finishes. `queue:retry` doesn't make a job
    /// the latest dispatch. The `sync` connection, `dispatch_sync` and test attempts don't
    /// debounce.
    #[must_use]
    fn debounce_id(&self) -> String {
        String::new()
    }

    /// Run the job.
    ///
    /// An error fails the attempt: the worker retries the job after its backoff, or fails it for
    /// good once it has no tries left. A [`TooManyAttempts`](crate::rate_limit::TooManyAttempts)
    /// error releases the job until the limit allows it instead, or fails it for good when that's
    /// after its `retry_for`.
    fn handle(self, attempt: &Attempt) -> impl Future<Output = Result<()>> + Send;

    /// Clean up once the job has failed for good. It receives a copy restored from the payload,
    /// with its models read again, so changes `handle` made to its own copy are gone. A job that
    /// the worker can't restore fails without it, and the worker reports an error from it.
    fn failed(self, error: &Error, attempt: &Attempt) -> impl Future<Output = Result<()>> + Send {
        let _ = (error, attempt);
        async { Ok(()) }
    }
}

/// A job's queue, retries and timeout, from [`#[job(..)]`](macro@super::job)'s options.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct JobOptions {
    /// The queue the job joins unless its dispatch names another.
    pub queue: Option<&'static str>,
    /// How many times the job may run, releases included, or `None` for the worker's default.
    /// Ignored when `retry_for` is set.
    pub tries: Option<u32>,
    /// How many of the job's runs may fail before it fails for good, or `None` for no limit
    /// besides `tries`. A run that stops its worker counts. The worker counts errors in the
    /// default cache store for a day, and when it can't reach the cache, doesn't count the error.
    pub max_errors: Option<u32>,
    /// How long to wait before each retry, in order: the last repeats once the list runs out.
    pub backoff: Vec<ExactDuration>,
    /// How long one attempt may run, or `None` for the worker's default.
    pub timeout: Option<ExactDuration>,
    /// How long after dispatch the job may keep being retried, or `None` for no limit.
    pub retry_for: Option<ExactDuration>,
    /// How long each dispatch waits before it may run, of which only the latest with the same
    /// [debounce ID](Job::debounce_id) runs. `None` doesn't debounce the job.
    pub debounce_for: Option<ExactDuration>,
    /// How long the first of a debounced job's waiting dispatches may wait before a dispatch runs
    /// without waiting, or `None` for no limit. Ignored without `debounce_for`.
    pub max_wait: Option<ExactDuration>,
    /// Whether to delete the job, rather than fail it, when the row of one of its models is gone.
    pub delete_when_missing_models: bool,
}

impl JobOptions {
    /// No options: the worker's defaults apply.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Join this queue unless the dispatch names another.
    #[must_use]
    pub const fn queue(mut self, queue: &'static str) -> Self {
        self.queue = Some(queue);
        self
    }

    /// Run at most this many times, releases included; at least one.
    #[must_use]
    pub fn tries(mut self, tries: u32) -> Self {
        self.tries = Some(tries.max(1));
        self
    }

    /// Fail for good once this many runs have failed; at least one.
    #[must_use]
    pub fn max_errors(mut self, errors: u32) -> Self {
        self.max_errors = Some(errors.max(1));
        self
    }

    /// Wait this long before each retry, in order.
    #[must_use]
    pub fn backoff(mut self, delays: impl IntoIterator<Item = impl Into<ZonedDateTimeArithmetic>>) -> Self {
        self.backoff = delays
            .into_iter()
            .map(|delay| crate::clock::exact_duration(delay).into())
            .collect();
        self
    }

    /// Let one attempt run at most this long.
    #[must_use]
    pub fn timeout(mut self, timeout: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.timeout = Some(crate::clock::exact_duration(timeout).into());
        self
    }

    /// Keep retrying for at most this long after dispatch, however many runs that takes.
    #[must_use]
    pub fn retry_for(mut self, lifetime: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.retry_for = Some(crate::clock::exact_duration(lifetime).into());
        self
    }

    /// Hold each dispatch this long, and run only the latest with the same debounce ID.
    #[must_use]
    pub fn debounce_for(mut self, delay: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.debounce_for = Some(crate::clock::exact_duration(delay).into());
        self
    }

    /// Run a dispatch without waiting once the first waiting dispatch has waited this long.
    #[must_use]
    pub fn max_wait(mut self, wait: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.max_wait = Some(crate::clock::exact_duration(wait).into());
        self
    }

    /// Delete the job, rather than fail it, when the row of one of its models is gone. The jobs
    /// after it in a chain don't run, and a batch counts them as skipped.
    #[must_use]
    pub const fn delete_when_missing_models(mut self) -> Self {
        self.delete_when_missing_models = true;
        self
    }
}

/// A dispatched job's unique ID: a time-ordered UUID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobId(uuid::Uuid);

impl JobId {
    pub(crate) fn generate() -> Self {
        Self(crate::str::uuid7())
    }

    pub(crate) const fn into_uuid(self) -> uuid::Uuid {
        self.0
    }
}

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.hyphenated().fmt(f)
    }
}

impl FromStr for JobId {
    type Err = ParseIdError;

    fn from_str(id: &str) -> Result<Self, Self::Err> {
        id.parse().map(Self).map_err(ParseIdError)
    }
}

/// Text that isn't a [`JobId`] or [`BatchId`](super::BatchId), because it isn't a UUID.
///
/// ```
/// use laravel::queue::{BatchId, JobId, ParseIdError};
///
/// let error: ParseIdError = "not-an-id".parse::<JobId>().unwrap_err();
/// assert_eq!(error.to_string(), "the ID isn't a UUID");
/// assert!("not-an-id".parse::<BatchId>().is_err());
/// ```
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the ID isn't a UUID")]
pub struct ParseIdError(
    #[source]
    #[doc(hidden)]
    pub uuid::Error,
);

/// A job ran longer than its `timeout`, and was stopped.
///
/// The attempt counts as a failure, so the job is retried while it has tries left.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub struct JobTimedOut {
    after: Duration,
}

impl JobTimedOut {
    pub(crate) const fn new(after: Duration) -> Self {
        Self { after }
    }

    /// How long the attempt was allowed to run.
    #[must_use]
    pub fn after(&self) -> ExactDuration {
        self.after.into()
    }
}

impl fmt::Display for JobTimedOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the job ran longer than its timeout of {}", self.after())
    }
}

/// The return types a job's `handle` and `failed` and a callback's methods support: `()` and
/// `laravel::Result<()>`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a job or callback method's return type",
    label = "return `()` or `laravel::Result<()>`",
    note = "`?` converts other errors into a `laravel::Error`, and the method ends with `Ok(())`"
)]
pub trait JobResult: sealed::Result {
    /// Normalize the method's result.
    #[doc(hidden)]
    fn into_result(self) -> Result<()>;
}

impl JobResult for () {
    fn into_result(self) -> Result<()> {
        Ok(())
    }
}

impl JobResult for Result<()> {
    fn into_result(self) -> Result<()> {
        self
    }
}

mod sealed {
    pub trait Result {}
    impl Result for () {}
    impl Result for crate::Result<()> {}
}

/// Restore a job from its data, then return the future that runs it.
type Run = fn(Value, Arc<Attempt>) -> BoxFuture<'static, Result<BoxFuture<'static, Result<()>>>>;
type Failed = for<'a> fn(Value, &'a Error, &'a Attempt) -> BoxFuture<'a, Result<BoxFuture<'a, Result<()>>>>;

/// A job type the queue can run from a payload, registered by [`#[job]`](macro@super::job).
#[doc(hidden)]
#[derive(Debug)]
pub struct __Registration {
    name: &'static str,
    pub(crate) type_name: fn() -> &'static str,
    options: fn() -> JobOptions,
    run: Run,
    failed: Failed,
}

impl __Registration {
    #[must_use]
    pub const fn new<J: Job>() -> Self {
        Self {
            name: J::NAME,
            type_name: std::any::type_name::<J>,
            options: J::options,
            run: run::<J>,
            failed: failed::<J>,
        }
    }
}

impl __Registration {
    pub(crate) fn find(name: &str) -> Result<&'static Self> {
        registry().get(name).copied().ok_or_else(|| {
            crate::error::fail(format!(
                "no job named `{name}` is registered: was it renamed, or removed, after it was dispatched?"
            ))
        })
    }

    pub(crate) const fn name(&self) -> &'static str {
        self.name
    }

    pub(crate) fn options(&self) -> JobOptions {
        (self.options)()
    }

    /// Restore the job from `data`, then return the future that runs it.
    pub(crate) fn run(
        &self,
        data: Value,
        attempt: Arc<Attempt>,
    ) -> BoxFuture<'static, Result<BoxFuture<'static, Result<()>>>> {
        (self.run)(data, attempt)
    }

    /// Restore the job from `data`, then return the future that runs its `failed` hook.
    pub(crate) fn failed<'a>(
        &self,
        data: Value,
        error: &'a Error,
        attempt: &'a Attempt,
    ) -> BoxFuture<'a, Result<BoxFuture<'a, Result<()>>>> {
        (self.failed)(data, error, attempt)
    }
}

inventory::collect!(__Registration);

fn run<J: Job>(data: Value, attempt: Arc<Attempt>) -> BoxFuture<'static, Result<BoxFuture<'static, Result<()>>>> {
    Box::pin(async move {
        let job = restore::<J>(data).await?;

        Ok(Box::pin(async move {
            let middleware = job.middleware();
            let handle = {
                let attempt = Arc::clone(&attempt);
                Box::pin(async move {
                    if let Some(id) = attempt.debounce_id() {
                        super::debounce::running(J::NAME, id).await;
                    }
                    job.handle(&attempt).await
                })
            };

            middleware.run(attempt, handle).await
        }) as BoxFuture<'static, Result<()>>)
    })
}

fn failed<'a, J: Job>(
    data: Value,
    error: &'a Error,
    attempt: &'a Attempt,
) -> BoxFuture<'a, Result<BoxFuture<'a, Result<()>>>> {
    Box::pin(async move {
        let job = restore::<J>(data).await?;

        Ok(Box::pin(job.failed(error, attempt)) as BoxFuture<'a, Result<()>>)
    })
}

pub(crate) async fn restore<J: Job>(data: Value) -> Result<J> {
    J::__restore(data)
        .await
        .map_err(|error| super::queueable::restore_error("job", J::NAME, error))
}

fn registry() -> &'static HashMap<&'static str, &'static __Registration> {
    static REGISTRY: LazyLock<HashMap<&'static str, &'static __Registration>> = LazyLock::new(|| {
        inventory::iter::<__Registration>
            .into_iter()
            .map(|registration| (registration.name, registration))
            .collect()
    });

    &REGISTRY
}

pub(crate) fn check_names() -> Result<(), String> {
    duplicate_names(
        "jobs",
        "#[job(name = \"..\")]",
        inventory::iter::<__Registration>
            .into_iter()
            .map(|registration| (registration.name, (registration.type_name)())),
    )
}

/// Check that no two registered items share a name.
///
/// # Errors
///
/// Returns an error listing every duplicate name and the types that share it.
pub fn duplicate_names<'a>(
    kind: &str,
    rename: &str,
    types: impl Iterator<Item = (&'a str, &'a str)>,
) -> Result<(), String> {
    let mut named: HashMap<&str, Vec<&str>> = HashMap::new();
    for (name, ty) in types {
        named.entry(name).or_default().push(ty);
    }

    let mut duplicates: Vec<_> = named.into_iter().filter(|(_, types)| types.len() > 1).collect();
    duplicates.sort_unstable();
    match duplicates.first() {
        None => Ok(()),
        Some((name, types)) => Err(format!(
            "the {kind} {} are all named `{name}`: give each its own `{rename}`",
            types
                .iter()
                .map(|ty| format!("`{ty}`"))
                .collect::<Vec<_>>()
                .join(" and "),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_shared_by_several_jobs_are_rejected() {
        let rename = "#[job(name = \"..\")]";
        assert_eq!(
            duplicate_names("jobs", rename, [("a", "app::A"), ("b", "app::B")].into_iter()),
            Ok(())
        );

        let error = duplicate_names(
            "jobs",
            rename,
            [("send", "app::Send"), ("ship", "app::Ship"), ("send", "billing::Send")].into_iter(),
        )
        .unwrap_err();
        assert_eq!(
            error,
            "the jobs `app::Send` and `billing::Send` are all named `send`: give each its own `#[job(name = \"..\")]`"
        );
    }

    #[test]
    fn job_ids_are_ordered_by_time_and_round_trip_as_text() {
        let first = JobId::generate();
        std::thread::sleep(Duration::from_millis(2));
        let second = JobId::generate();

        assert!(first < second);
        assert_eq!(first.to_string().parse::<JobId>().unwrap(), first);
        assert_eq!(first.0.get_version_num(), 7);
    }
}
