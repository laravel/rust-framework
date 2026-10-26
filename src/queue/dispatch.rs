use std::future::IntoFuture;
use std::panic::Location;
use std::time::Duration;

use futures_util::future::BoxFuture;
use jiff::{SignedDuration, Span, Timestamp, Zoned};

use super::chain::{Chain, EncodedJob, IntoJobs, Link};
use super::debounce;
use super::payload::Payload;
use super::{Job, JobId, QueueManager};
use crate::config::queue::ConnectionConfig;
use crate::container::Inject;
use crate::context::Context;
use crate::{Error, Result};

/// A job on its way to the queue. Await it to push the job, after choosing where it goes.
///
/// Inside a database transaction, the job is held until the transaction commits, and discarded if
/// it rolls back, so a worker never runs it against data that isn't committed. Awaiting then
/// returns as soon as the job is held.
///
/// ```no_run
/// # #[derive(serde::Serialize, serde::Deserialize)]
/// # pub struct ProcessPodcast { pub podcast_id: i64 }
/// # #[laravel::queue::job]
/// # impl ProcessPodcast { async fn handle(self) {} }
/// use laravel::time::ToSpan;
///
/// # async fn example() -> laravel::Result<()> {
/// ProcessPodcast { podcast_id: 42 }.dispatch().await?;
/// ProcessPodcast { podcast_id: 42 }
///     .dispatch()
///     .on_connection("database")
///     .on_queue("podcasts")
///     .delay(10.minutes())
///     .await?;
/// # Ok(()) }
/// ```
#[derive(Debug)]
#[must_use = "a job is dispatched only when the dispatch is awaited"]
pub struct PendingDispatch<J> {
    job: J,
    connection: Option<String>,
    queue: Option<String>,
    delay: Option<Delay>,
    group: Option<String>,
    deduplication_id: Option<String>,
    caller: &'static Location<'static>,
}

impl<J: Job> PendingDispatch<J> {
    #[track_caller]
    pub(super) fn new(job: J) -> Self {
        Self {
            job,
            connection: None,
            queue: None,
            delay: None,
            group: None,
            deduplication_id: None,
            caller: Location::caller(),
        }
    }

    /// Push the job to this connection rather than the default one.
    pub fn on_connection(mut self, connection: impl Into<String>) -> Self {
        self.connection = Some(connection.into());
        self
    }

    /// Push the job to this queue rather than the one its options or connection choose.
    pub fn on_queue(mut self, queue: impl Into<String>) -> Self {
        self.queue = Some(queue.into());
        self
    }

    /// Keep the job from running for a while, as `10.minutes()`, or until a time, as a
    /// [`Timestamp`]. The `sync` connection runs the job straight away regardless, and an SQS FIFO
    /// queue refuses a delayed job.
    pub fn delay(mut self, delay: impl Into<Delay>) -> Self {
        self.delay = Some(delay.into());
        self
    }

    /// Keep the job in this message group on an SQS queue. A FIFO queue runs a group's jobs one
    /// at a time, in the order they were dispatched. Other drivers ignore the group.
    pub fn on_group(mut self, group: impl Into<String>) -> Self {
        self.group = Some(group.into());
        self
    }

    /// Give the job this deduplication ID on an SQS FIFO queue, which drops any job dispatched
    /// with the same ID in the next five minutes. Other queues ignore it.
    pub fn deduplication_id(mut self, id: impl Into<String>) -> Self {
        self.deduplication_id = Some(id.into());
        self
    }

    async fn send(self) -> Result<JobId> {
        let context = Context::expect_for("laravel::queue::dispatch()", self.caller);
        let manager = QueueManager::of(context.services());
        let connection = self
            .connection
            .unwrap_or_else(|| manager.default_connection().to_owned());
        let queue = match self.queue {
            Some(queue) => queue,
            None => manager.default_queue(J::options().queue, &connection)?,
        };
        let delay = self.delay.map(|delay| delay.remaining());
        let mut payload = Payload::new(EncodedJob::new(self.job)?, &context.values());
        payload.group = self.group;
        payload.deduplication_id = self.deduplication_id;
        let id = payload.id;

        send(manager, payload, connection, queue, delay).await?;
        Ok(id)
    }
}

pub(super) fn send(
    manager: Inject<QueueManager>,
    payload: Payload,
    connection: String,
    queue: String,
    delay: Option<Duration>,
) -> BoxFuture<'static, Result<()>> {
    let push = move || async move {
        let mut payload = payload;
        let (delay, claim) = debounce::claim(&mut payload, delay).await?;
        if manager.fakes.record(&payload, &connection, &queue, delay) {
            return Ok(());
        }

        let pushed = manager.push(&connection, &queue, &payload, delay).await;
        if pushed.is_err()
            && let Some(claim) = claim
        {
            claim.release().await;
        }
        pushed
    };
    #[cfg(feature = "database")]
    return Box::pin(crate::db::after_commit(push));
    #[cfg(not(feature = "database"))]
    Box::pin(push())
}

impl<J: Job> IntoFuture for PendingDispatch<J> {
    type Output = Result<JobId>;
    type IntoFuture = BoxFuture<'static, Result<JobId>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.send())
    }
}

/// Jobs on their way to the queue together. Await it to push them, in as few round trips as the
/// connection's driver allows.
///
/// Each job keeps its own options and middleware, and goes to its own queue unless
/// [`on_queue`](Self::on_queue) chooses one for all of them. Inside a database transaction, the
/// jobs are held until the transaction commits, as a [`dispatch`](super::dispatch) is.
///
/// ```no_run
/// # #[derive(serde::Serialize, serde::Deserialize)]
/// # pub struct NotifySubscriber { pub subscriber_id: i64 }
/// # #[laravel::queue::job]
/// # impl NotifySubscriber { async fn handle(self) {} }
/// use laravel::queue;
///
/// # async fn example(subscribers: Vec<i64>) -> laravel::Result<()> {
/// let jobs = subscribers.into_iter().map(|subscriber_id| NotifySubscriber { subscriber_id });
/// queue::bulk(jobs).on_queue("notifications").await?;
/// # Ok(()) }
/// ```
#[derive(Debug)]
#[must_use = "jobs are dispatched only when the bulk dispatch is awaited"]
pub struct PendingBulk {
    jobs: Result<Vec<Link>>,
    connection: Option<String>,
    queue: Option<String>,
    caller: &'static Location<'static>,
}

impl PendingBulk {
    #[track_caller]
    pub(super) fn new<Kind>(jobs: impl IntoJobs<Kind>) -> Self {
        Self {
            jobs: jobs.into_links(),
            connection: None,
            queue: None,
            caller: Location::caller(),
        }
    }

    /// Push the jobs to this connection rather than the default one.
    pub fn on_connection(mut self, connection: impl Into<String>) -> Self {
        self.connection = Some(connection.into());
        self
    }

    /// Push the jobs to this queue rather than the ones their options or connection choose.
    pub fn on_queue(mut self, queue: impl Into<String>) -> Self {
        self.queue = Some(queue.into());
        self
    }

    async fn send(self) -> Result<Vec<JobId>> {
        let jobs = self
            .jobs?
            .into_iter()
            .map(|link| match link {
                Link::Job(job) => Ok(job),
                Link::Batch { .. } => Err(Error::msg(500, "bulk dispatches take jobs, not batches")),
            })
            .collect::<Result<Vec<_>>>()?;
        let context = Context::expect_for("laravel::queue::bulk()", self.caller);
        let manager = QueueManager::of(context.services());
        let route = Chain {
            connection: self.connection,
            queue: self.queue,
            ..Chain::default()
        };
        let values = context.values();
        let mut ids = Vec::with_capacity(jobs.len());
        let mut payloads = Vec::with_capacity(jobs.len());
        for job in jobs {
            let (connection, queue) = route.route(&manager, &job.job)?;
            let payload = Payload::new(job, &values);
            ids.push(payload.id);
            payloads.push((payload, connection, queue));
        }

        let push = move || send_bulk(manager, payloads);
        #[cfg(feature = "database")]
        crate::db::after_commit(push).await?;
        #[cfg(not(feature = "database"))]
        push().await?;

        Ok(ids)
    }
}

impl IntoFuture for PendingBulk {
    type Output = Result<Vec<JobId>>;
    type IntoFuture = BoxFuture<'static, Result<Vec<JobId>>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.send())
    }
}

async fn send_bulk(manager: Inject<QueueManager>, payloads: Vec<(Payload, String, String)>) -> Result<()> {
    let mut target: Option<(String, String)> = None;
    let mut group = Vec::new();
    for (payload, connection, queue) in payloads {
        let alone = payload.debounce_id.is_some() || matches!(manager.connection(&connection)?, ConnectionConfig::Sync);
        if alone {
            flush(&manager, target.take(), &mut group).await?;
            send(manager.clone(), payload, connection, queue, None).await?;
            continue;
        }
        if manager.fakes.record(&payload, &connection, &queue, Duration::ZERO) {
            continue;
        }

        let next = (connection, queue);
        if target.as_ref() != Some(&next) {
            flush(&manager, target.replace(next), &mut group).await?;
        }
        group.push(payload);
    }

    flush(&manager, target, &mut group).await
}

async fn flush(manager: &QueueManager, target: Option<(String, String)>, group: &mut Vec<Payload>) -> Result<()> {
    let payloads = std::mem::take(group);
    match target {
        Some((connection, queue)) if !payloads.is_empty() => manager.bulk(&connection, &queue, &payloads).await,
        _ => Ok(()),
    }
}

pub(super) async fn run_now<J: Job>(job: J, caller: &'static Location<'static>) -> Result<()> {
    let context = Context::expect_for("laravel::queue::dispatch_sync()", caller);
    let manager = QueueManager::of(context.services());
    let queue = J::options().queue.unwrap_or("default");
    let mut payload = Payload::new(EncodedJob::new(job)?, &context.values());
    payload.debounce_id = None;
    if manager.fakes.record(&payload, "sync", queue, Duration::ZERO) {
        return Ok(());
    }

    payload.run_once("sync", queue).await
}

/// How long a dispatched job waits before it may run: for a while, or until a time.
///
/// Spans such as `10.minutes()`, durations and timestamps convert into one.
#[derive(Debug, Clone, PartialEq)]
pub struct Delay(Kind);

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    For(Duration),
    Until(Timestamp),
}

impl Delay {
    pub(super) fn remaining(&self) -> Duration {
        match &self.0 {
            Kind::For(duration) => *duration,
            Kind::Until(time) => {
                let now = Timestamp::try_from(crate::clock::system_now()).unwrap_or(Timestamp::UNIX_EPOCH);

                Duration::try_from(time.duration_since(now)).unwrap_or(Duration::ZERO)
            }
        }
    }
}

impl From<Span> for Delay {
    fn from(span: Span) -> Self {
        Self(Kind::For(crate::clock::exact_duration(span)))
    }
}

impl From<SignedDuration> for Delay {
    fn from(duration: SignedDuration) -> Self {
        Self(Kind::For(Duration::try_from(duration).unwrap_or(Duration::ZERO)))
    }
}

impl From<Duration> for Delay {
    fn from(duration: Duration) -> Self {
        Self(Kind::For(duration))
    }
}

impl From<Timestamp> for Delay {
    fn from(time: Timestamp) -> Self {
        Self(Kind::Until(time))
    }
}

impl From<Zoned> for Delay {
    fn from(time: Zoned) -> Self {
        Self(Kind::Until(time.timestamp()))
    }
}

impl From<&Zoned> for Delay {
    fn from(time: &Zoned) -> Self {
        Self(Kind::Until(time.timestamp()))
    }
}
