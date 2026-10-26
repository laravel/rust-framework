use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::str::FromStr;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures_util::future::BoxFuture;
use jiff::ZonedArithmetic;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Attempt, MiddlewareGroup};
use crate::{Error, Result};

/// A unit of work the queue keeps and runs later: a serializable struct with a handler.
///
/// Implement it with [`#[job]`](macro@super::job) on the struct's `impl`, which names the job,
/// reads its options and resolves the handler's services. The struct's fields are the job's data,
/// stored as JSON until it runs, so they must be `Serialize` and `Deserialize`.
pub trait Job: Serialize + DeserializeOwned + Send + 'static {
    /// The name the queue stores the job under and finds it by. It defaults to the type's path,
    /// so moving or renaming the type orphans jobs already queued, unless `#[job(name = "..")]`
    /// keeps it.
    const NAME: &'static str;

    /// The job's queue, retries and timeout.
    #[must_use]
    fn options() -> JobOptions {
        JobOptions::new()
    }

    /// The middleware each attempt runs `handle` inside, the first outermost. Called before each
    /// attempt, so the middleware can depend on the job's data.
    #[must_use]
    fn middleware(&self) -> MiddlewareGroup {
        MiddlewareGroup::new()
    }

    /// What tells this job's debounced dispatches apart: of the dispatches with the same ID, only
    /// the latest runs. Used only when the job sets `debounce_for`. Defaults to an empty ID, so
    /// every dispatch of the job shares one.
    #[must_use]
    fn debounce_id(&self) -> String {
        String::new()
    }

    /// Run the job.
    fn handle(self, attempt: &Attempt) -> impl Future<Output = Result<()>> + Send;

    /// Clean up once the job has failed for good. It receives a copy decoded from the payload, so
    /// changes `handle` made to its own copy are gone.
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
    /// besides `tries`.
    pub max_errors: Option<u32>,
    /// How long to wait before each retry, in order: the last repeats once the list runs out.
    pub backoff: Vec<Duration>,
    /// How long one attempt may run, or `None` for the worker's default.
    pub timeout: Option<Duration>,
    /// How long after dispatch the job may keep being retried, or `None` for no limit.
    pub retry_for: Option<Duration>,
    /// How long each dispatch waits before it may run, of which only the latest with the same
    /// [debounce ID](Job::debounce_id) runs. `None` doesn't debounce the job.
    pub debounce_for: Option<Duration>,
    /// How long the first of a debounced job's waiting dispatches may wait before a dispatch runs
    /// without waiting, or `None` for no limit. Ignored without `debounce_for`.
    pub max_wait: Option<Duration>,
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
    pub fn backoff(mut self, delays: impl IntoIterator<Item = impl Into<ZonedArithmetic>>) -> Self {
        self.backoff = delays.into_iter().map(crate::clock::exact_duration).collect();
        self
    }

    /// Let one attempt run at most this long.
    #[must_use]
    pub fn timeout(mut self, timeout: impl Into<ZonedArithmetic>) -> Self {
        self.timeout = Some(crate::clock::exact_duration(timeout));
        self
    }

    /// Keep retrying for at most this long after dispatch, however many runs that takes.
    #[must_use]
    pub fn retry_for(mut self, lifetime: impl Into<ZonedArithmetic>) -> Self {
        self.retry_for = Some(crate::clock::exact_duration(lifetime));
        self
    }

    /// Hold each dispatch this long, and run only the latest with the same debounce ID.
    #[must_use]
    pub fn debounce_for(mut self, delay: impl Into<ZonedArithmetic>) -> Self {
        self.debounce_for = Some(crate::clock::exact_duration(delay));
        self
    }

    /// Run a dispatch without waiting once the first waiting dispatch has waited this long.
    #[must_use]
    pub fn max_wait(mut self, wait: impl Into<ZonedArithmetic>) -> Self {
        self.max_wait = Some(crate::clock::exact_duration(wait));
        self
    }
}

/// A dispatched job's unique ID: a time-ordered UUID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobId(uuid::Uuid);

impl JobId {
    pub(crate) fn generate() -> Result<Self> {
        time_ordered_uuid().map(Self)
    }

    pub(crate) const fn into_uuid(self) -> uuid::Uuid {
        self.0
    }
}

pub(crate) fn time_ordered_uuid() -> Result<uuid::Uuid> {
    let mut random = [0_u8; 10];
    getrandom::fill(&mut random).map_err(|error| Error::msg(500, format!("couldn't generate an ID: {error}")))?;
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();

    Ok(uuid::Builder::from_unix_timestamp_millis(u64::try_from(millis).unwrap_or(u64::MAX), &random).into_uuid())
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
pub struct ParseIdError(#[source] pub(super) uuid::Error);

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
    pub const fn after(&self) -> Duration {
        self.after
    }
}

impl fmt::Display for JobTimedOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the job ran longer than its timeout of {:?}", self.after)
    }
}

/// The return types `handle` and `failed` support: `()` and `laravel::Result<()>`.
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

type Run = fn(Value, Arc<Attempt>) -> Result<BoxFuture<'static, Result<()>>>;
type Failed = for<'a> fn(Value, &'a Error, &'a Attempt) -> Result<BoxFuture<'a, Result<()>>>;

/// A job type the queue can run from a payload, registered by [`#[job]`](macro@super::job).
#[doc(hidden)]
#[derive(Debug)]
pub struct __Registration {
    name: &'static str,
    type_name: fn() -> &'static str,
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

inventory::collect!(__Registration);

fn run<J: Job>(data: Value, attempt: Arc<Attempt>) -> Result<BoxFuture<'static, Result<()>>> {
    let job = decode::<J>(data)?;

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
    }))
}

fn failed<'a, J: Job>(data: Value, error: &'a Error, attempt: &'a Attempt) -> Result<BoxFuture<'a, Result<()>>> {
    let job = decode::<J>(data)?;

    Ok(Box::pin(job.failed(error, attempt)))
}

fn decode<J: Job>(data: Value) -> Result<J> {
    serde_json::from_value(data)
        .map_err(|error| Error::msg(500, format!("the job `{}` couldn't be decoded: {error}", J::NAME)))
}

pub(crate) struct Registered(&'static __Registration);

impl Registered {
    pub(crate) fn find(name: &str) -> Result<Self> {
        registry().get(name).copied().map(Self).ok_or_else(|| {
            Error::msg(
                500,
                format!("no job named `{name}` is registered: was it renamed, or removed, after it was dispatched?"),
            )
        })
    }

    pub(crate) const fn name(&self) -> &'static str {
        self.0.name
    }

    pub(crate) fn options(&self) -> JobOptions {
        (self.0.options)()
    }

    pub(crate) fn run(&self, data: Value, attempt: Arc<Attempt>) -> Result<BoxFuture<'static, Result<()>>> {
        (self.0.run)(data, attempt)
    }

    pub(crate) fn failed<'a>(
        &self,
        data: Value,
        error: &'a Error,
        attempt: &'a Attempt,
    ) -> Result<BoxFuture<'a, Result<()>>> {
        (self.0.failed)(data, error, attempt)
    }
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

pub(super) fn duplicate_names<'a>(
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
        let first = JobId::generate().unwrap();
        std::thread::sleep(Duration::from_millis(2));
        let second = JobId::generate().unwrap();

        assert!(first < second);
        assert_eq!(first.to_string().parse::<JobId>().unwrap(), first);
        assert_eq!(first.0.get_version_num(), 7);
    }
}
