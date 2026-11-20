//! Queues: jobs that run later, outside the request that dispatched them.
//!
//! Some work, such as transcoding an uploaded podcast or sending a thousand emails, takes too long
//! to do while a request waits. This module lets you push that work to a queue and run it in a
//! worker process. The [queues guide](https://github.com/laravel/rust-framework/blob/1.x/docs/queues.md)
//! walks through it.
//!
//! A job is a [`Queueable`](derive@Queueable) struct with [`#[job]`](macro@job) on its `impl`.
//! Dispatching it pushes it to a connection, which keeps it until a worker runs it:
//!
//! ```no_run
//! use laravel::container::Inject;
//! use laravel::queue::job;
//! # pub struct AudioProcessor;
//! # impl AudioProcessor { async fn process(&self, id: i64) -> laravel::Result<()> { Ok(()) } }
//!
//! #[derive(laravel::queue::Queueable)]
//! pub struct ProcessPodcast {
//!     pub podcast_id: i64,
//! }
//!
//! #[job(queue = "podcasts", tries = 3, backoff = [10.seconds(), 1.minutes()], timeout = 2.minutes())]
//! impl ProcessPodcast {
//!     async fn handle(self, audio: Inject<AudioProcessor>) -> laravel::Result<()> {
//!         audio.process(self.podcast_id).await
//!     }
//! }
//!
//! # async fn example() -> laravel::Result<()> {
//! ProcessPodcast { podcast_id: 42 }.dispatch().await?;
//! # Ok(()) }
//! ```
//!
//! The connections are named in `config.queue`, each using the `database`, `redis`, `sqs`,
//! `cloud`, `sync` or `discard` driver, or a driver an application or package registered with
//! [`Drivers::extend`]. A connection's driver is created when a job is first pushed to it, or a
//! worker first works it.
//!
//! # Running jobs
//!
//! Each job runs in a fresh application context that starts with the dispatching context's
//! values. Values a job adds carry on to its error reports, its `failed` hook, the worker's
//! [events] about it, the callbacks it causes, and the next job in its chain. Its log lines carry
//! a `job` span with its ID, name, connection, queue and attempt number.
//!
//! Before each run, the worker fails a job for good, without running it, when its `retry_for`
//! has passed, or when it has no `retry_for` and has already run `tries` times. A run that fails
//! fails the job for good when the job called [`Attempt::fail`] or can't be decoded, when the run
//! was its last, or when it used up the job's `max_errors`. Otherwise the worker retries the job
//! after the backoff for that run's number. A release uses up a run too, so a retry after a
//! release waits as if the release had failed. A job that fails for good is removed from its
//! queue and kept with the failed jobs, then its `failed` hook runs, [`events::JobFailed`] is
//! dispatched, and its error is reported. A job that can't be decoded doesn't run its `failed`
//! hook or dispatch events.
//!
//! `queue:retry` pushes a failed job back with its ID, all its tries, and a fresh `retry_for`.
//! When it succeeds, its chain continues, and a batch stops counting it as failed. A retried job
//! on an SQS FIFO queue gets a new deduplication ID.
//!
//! # Workers
//!
//! `queue:work` fails for the `sync` and `discard` connections. When its backend is unavailable,
//! a worker reports the error and tries again, doubling its wait up to a minute, or with
//! `--stop-when-empty`, exits with status 1. A worker that's killed leaves its jobs reserved until
//! their reservations lapse, about a minute later, and the interrupted run counts as an attempt
//! and as an error toward `max_errors`.
//!
//! `queue:restart` and `queue:pause` reach workers through the default cache store. With the
//! `memory` store, `queue:restart` warns that other processes won't see it, and with the
//! `discard` store, it fails. An idle worker sees a restart after its current sleep or long
//! poll, and a worker that started after the restart ignores it. While a worker can't read the
//! cache, it logs a warning, keeps working, and uses the pauses it last read.
//!
//! `queue:pause --all` is separate from pauses of single queues: `queue:continue --all` doesn't
//! resume a queue paused by name, and `queue:continue emails` doesn't resume `emails` while every
//! queue is paused. A `--stop-when-empty` worker whose queues are all paused stops.

mod attempt;
mod batch;
mod callback;
mod chain;
#[cfg(feature = "sqs")]
pub(crate) mod cloud;
pub(crate) mod commands;
#[cfg(feature = "database")]
mod database;
mod debounce;
pub(crate) mod delivery;
mod dispatch;
mod driver;
pub mod events;
mod fake;
mod job;
mod middleware;
mod payload;
mod queueable;
#[cfg(feature = "redis")]
mod redis;
#[cfg(feature = "sqs")]
mod sqs;
mod worker;

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::Result;
use crate::config::queue::{ConnectionConfig, FailedJobs, Queue as QueueConfig};
use crate::container::{self, Container, Inject, LazyDriver, Services};

pub use self::attempt::Attempt;
pub use self::batch::{Batch, BatchId, IntoBatchJob, IntoBatchJobs, PendingBatch, cancel_batch, find_batch};
#[doc(hidden)]
pub use self::callback::__CallbackRegistration;
pub use self::callback::{Callback, Catch, ChainCatch, Finally, Then};
pub(crate) use self::callback::{EncodedCallback, Point};
pub use self::chain::{ChainDispatched, IntoJobs, PendingChain};
pub(crate) use self::chain::{EncodedJob, Link};
pub(crate) use self::delivery::Placement;
pub use self::dispatch::{PendingBulk, PendingDispatch};
pub use self::driver::{
    ConnectionDefinition, Driver, Drivers, Failed, HEARTBEAT, LEASE, QueueSizes, Reservation, ReservedJob,
};
pub(crate) use self::driver::{ErasedDriver, ErasedJob, Factories};
pub use self::fake::{CallbackList, JobList, JobTypes, Pushed, PushedBatch, QueueFake, fake};
#[doc(hidden)]
pub use self::job::__Registration;
pub(crate) use self::job::duplicate_names;
pub use self::job::{Job, JobId, JobOptions, JobResult, JobTimedOut, ParseIdError};
pub use self::middleware::{IntoMiddleware, Middleware, MiddlewareGroup, Next};
pub(crate) use self::payload::{Outcome, Payload, Place, Ran};
pub use self::queueable::{MissingModels, Queueable};
pub(crate) use self::queueable::{restore_error, store as store_queueable};

/// What `#[derive(Queueable)]` expands to.
#[doc(hidden)]
pub mod __queueable {
    #[cfg(feature = "database")]
    pub(crate) use super::queueable::Group;
    pub(crate) use super::queueable::serde_queueable;
    pub use super::queueable::{
        __assemble, __default, __default_with, __restore, __undecodable, Collect, DefaultKind, DefaultWith, Field,
        Fields, Map, ModelField, ModelKind, ModelRows, Pending, SerdeField, SerdeKind, Value,
    };
}

/// Make a [`Queueable`](derive@Queueable) struct a queued job, from the `impl` holding its async
/// `handle` method.
///
/// `handle` consumes `self` and may take [`Inject<T>`](crate::container::Inject) services,
/// [`Section<T>`](struct@crate::config::Section) config sections and an [`&Attempt`](Attempt), in any
/// order. It returns `()` or `laravel::Result<()>`. An optional async `failed` method runs once
/// the job has failed for good, with the error as an `&laravel::Error` argument and the same
/// kinds of arguments as `handle`.
///
/// An optional `middleware` method taking `&self` returns the [`Middleware`] each attempt runs
/// `handle` inside: one middleware, a tuple of them, an `Option` or a [`MiddlewareGroup`].
///
/// An optional `debounce_id` method taking `&self` returns the job's [debounce
/// ID](Job::debounce_id), as any type that implements `Display`. The job needs `debounce_for`.
///
/// The attribute adds `dispatch` and `dispatch_sync` methods, implements [`Job`] and registers
/// the job, so a worker can find it by name. Its options are all optional:
///
/// | Option | Meaning |
/// | --- | --- |
/// | `name = "podcasts.process"` | The name the job is stored under. Defaults to the type's path |
/// | `queue = "podcasts"` | The queue it joins unless its dispatch names another |
/// | `tries = 3` | How many times it may run, releases included |
/// | `max_errors = 2` | How many of its runs may fail |
/// | `backoff = 30.seconds()` or `backoff = [10.seconds(), 1.minutes()]` | How long to wait before each retry |
/// | `timeout = 2.minutes()` | How long one attempt may run |
/// | `retry_for = 1.hours()` | How long after dispatch it may keep being retried, instead of `tries` |
/// | `debounce_for = 30.seconds()` | How long each dispatch waits. Only the latest with the same debounce ID runs |
/// | `max_wait = 2.minutes()` | How long a debounced job's dispatches may keep waiting, with `debounce_for` |
/// | `delete_when_missing_models` | Delete the job, rather than fail it, when a model's row is gone |
///
/// Durations are spans such as `30.seconds()`, or any other value that converts into
/// `jiff::ZonedDateTimeArithmetic`. The attribute imports [`ToSpan`](crate::time::ToSpan) for them.
///
/// ```no_run
/// use laravel::container::Inject;
/// use laravel::queue::{Attempt, job};
/// # pub struct Invoices;
/// # impl Invoices { async fn send(&self, id: i64) -> laravel::Result<()> { Ok(()) } }
/// # impl Invoices { async fn alert(&self, error: &laravel::Error) {} }
///
/// #[derive(laravel::queue::Queueable)]
/// pub struct SendInvoice {
///     pub invoice_id: i64,
/// }
///
/// #[job(name = "invoices.send", tries = 5, backoff = 1.minutes())]
/// impl SendInvoice {
///     async fn handle(self, invoices: Inject<Invoices>, attempt: &Attempt) -> laravel::Result<()> {
///         invoices.send(self.invoice_id).await
///     }
///
///     async fn failed(self, error: &laravel::Error, invoices: Inject<Invoices>) {
///         invoices.alert(error).await;
///     }
/// }
/// ```
///
/// ```compile_fail
/// #[derive(laravel::queue::Queueable)]
/// struct Invalid;
/// #[laravel::queue::job(tries = 0)]
/// impl Invalid { async fn handle(self) {} }
/// ```
///
/// ```compile_fail
/// #[derive(laravel::queue::Queueable)]
/// struct WaitsWithoutDebouncing;
/// #[laravel::queue::job(max_wait = 2.minutes())]
/// impl WaitsWithoutDebouncing { async fn handle(self) {} }
/// ```
///
/// ```compile_fail
/// struct NotSerializable;
/// #[laravel::queue::job]
/// impl NotSerializable { async fn handle(self) {} }
/// ```
pub use laravel_rust_macros::job;

/// Turn an async function into job [`Middleware`]: a struct named after the function.
///
/// The function takes `next: Next` and returns `laravel::Result<()>`, usually from
/// `next.run().await`, which runs the rest of the job. Before `next`, it may take
/// [`Inject<T>`](crate::container::Inject) services, [`Section<T>`](struct@crate::config::Section)
/// config sections and an [`&Attempt`](Attempt), in any order. Parameters go after `next`, and
/// become the struct's fields, so a job passes them when it lists the middleware:
///
/// ```no_run
/// use laravel::container::Inject;
/// use laravel::queue::{Attempt, Next, job, middleware};
/// use laravel::time::ToSpan;
/// # pub struct Accounts;
/// # impl Accounts { async fn is_active(&self, id: i64) -> laravel::Result<bool> { Ok(true) } }
///
/// #[middleware]
/// pub async fn skip_inactive(accounts: Inject<Accounts>, attempt: &Attempt, next: Next, account_id: i64) -> laravel::Result<()> {
///     if !accounts.is_active(account_id).await? {
///         attempt.delete();
///         return Ok(());
///     }
///
///     next.run().await
/// }
///
/// #[derive(laravel::queue::Queueable)]
/// pub struct SyncContacts {
///     pub account_id: i64,
/// }
///
/// #[job]
/// impl SyncContacts {
///     fn middleware(&self) -> skip_inactive {
///         skip_inactive(self.account_id)
///     }
///
///     async fn handle(self) -> laravel::Result<()> {
///         // ...
///         Ok(())
///     }
/// }
/// ```
pub use laravel_rust_macros::job_middleware as middleware;

/// Make a [`Queueable`](derive@Queueable) struct a batch or chain [`Callback`], from the `impl`
/// holding its async `then`, `catch` or `finally` methods. `#[callback(name = "..")]` stores it
/// under another name.
///
/// A worker calls the methods the moment a batch or chain reaches their point, rather than
/// queueing them: `then` once every job of a batch has succeeded, `catch` when a job fails for
/// good, and `finally` once every job of a batch has run. `then` and `finally` may take the
/// [`&Batch`](Batch), and `catch` may take the `&Batch` and the job's [`&laravel::Error`](crate::Error).
/// Each may also take [`Inject<T>`](crate::container::Inject) services and
/// [`Section<T>`](struct@crate::config::Section) config sections, in any order. A chain calls only
/// `catch` methods that don't take a `&Batch`.
///
/// A callback isn't retried. Its error or panic is reported, and the job still counts as it
/// ended. If the worker stops before calling it, it doesn't run, so dispatch a job from it for
/// work that must happen.
///
/// ```no_run
/// use laravel::container::Inject;
/// use laravel::queue::{Batch, callback};
/// # pub struct Imports;
/// # impl Imports { async fn finish(&self, id: i64, jobs: u64) -> laravel::Result<()> { Ok(()) } }
/// # impl Imports { async fn fail(&self, id: i64, error: String) -> laravel::Result<()> { Ok(()) } }
///
/// #[derive(laravel::queue::Queueable)]
/// pub struct ImportFinished {
///     pub import_id: i64,
/// }
///
/// #[callback]
/// impl ImportFinished {
///     async fn then(self, batch: &Batch, imports: Inject<Imports>) -> laravel::Result<()> {
///         imports.finish(self.import_id, batch.total_jobs()).await
///     }
///
///     async fn catch(self, error: &laravel::Error, imports: Inject<Imports>) -> laravel::Result<()> {
///         imports.fail(self.import_id, error.to_string()).await
///     }
/// }
/// ```
///
/// A chain can't call a `catch` that takes a `&Batch`:
///
/// ```compile_fail
/// # #[derive(laravel::queue::Queueable)] pub struct Ship;
/// # #[laravel::queue::job] impl Ship { async fn handle(self) {} }
/// #[derive(laravel::queue::Queueable)]
/// pub struct BatchOnly;
///
/// #[laravel::queue::callback]
/// impl BatchOnly {
///     async fn catch(self, batch: &laravel::queue::Batch) {}
/// }
///
/// let chain = laravel::queue::chain(Ship).catch(BatchOnly);
/// ```
///
/// For one action, annotate an async function. Owned parameters become stored constructor
/// arguments; services, config, `&Batch` and `&Error` are supplied when the worker calls it.
/// A function taking `&Error` supports `catch`; other functions support `then` and `finally`.
///
/// ```no_run
/// use laravel::container::Inject;
/// use laravel::queue::{self, Batch, callback};
/// # pub struct Imports;
/// # impl Imports { async fn finish(&self, id: i64, jobs: u64) -> laravel::Result<()> { Ok(()) } }
/// # #[derive(laravel::queue::Queueable)] struct ImportRow;
/// # #[queue::job] impl ImportRow { async fn handle(self) {} }
///
/// #[callback]
/// async fn finish_import(import_id: i64, batch: &Batch, imports: Inject<Imports>) -> laravel::Result<()> {
///     imports.finish(import_id, batch.total_jobs()).await
/// }
///
/// # async fn example(import_id: i64) -> laravel::Result<()> {
/// queue::batch([ImportRow]).then(finish_import(import_id)).await?;
/// # Ok(()) }
/// ```
pub use laravel_rust_macros::queue_callback as callback;

/// A connection whose driver its factory creates on first use.
type LazyConnection = LazyDriver<ConnectionDefinition, Arc<dyn ErasedDriver>>;

/// The application's queue connections, by name.
///
/// Resolve it with [`manager`] or inject it with `Inject<QueueManager>`. Each connection's driver
/// is created on first use and kept for the life of the application.
pub struct QueueManager {
    config: QueueConfig,
    fakes: Arc<fake::Fakes>,
    drivers: Factories,
    created: Mutex<HashMap<String, Arc<LazyConnection>>>,
    services: Container,
    /// Whether the application runs in the `testing` environment, where every job goes to the
    /// default connection.
    testing: bool,
}

impl QueueManager {
    pub(crate) fn new(config: &QueueConfig, drivers: Factories, services: Container, testing: bool) -> Self {
        Self {
            config: config.clone(),
            testing,
            fakes: Arc::default(),
            drivers,
            created: Mutex::default(),
            services,
        }
    }

    pub(crate) fn of(services: &Services) -> Inject<Self> {
        Inject::from(
            services
                .built()
                .expect("the application registers its queue manager as an instance"),
        )
    }

    /// The default connection's name, from `config.queue.default`.
    #[must_use]
    pub fn default_connection(&self) -> &str {
        &self.config.default
    }

    /// The names of every connection, sorted.
    #[must_use]
    pub fn connection_names(&self) -> Vec<String> {
        self.config.connections.keys().cloned().collect()
    }

    fn connection(&self, name: &str) -> Result<&ConnectionConfig> {
        self.config
            .connections
            .get(name)
            .ok_or_else(|| crate::error::fail(format!("queue connection `{name}` isn't defined")))
    }

    /// Where a job goes: the chosen connection or the default one, and the chosen queue or the
    /// connection's.
    pub(crate) fn route(&self, connection: Option<&str>, queue: Option<&str>) -> Result<(String, String)> {
        let connection = connection.unwrap_or(&self.config.default);
        let queue = queue.unwrap_or(self.connection(connection)?.queue());

        Ok((connection.to_owned(), queue.to_owned()))
    }

    fn messaging_system(&self, connection: &str) -> Option<&str> {
        match self.connection(connection).ok()? {
            ConnectionConfig::Sqs(_) | ConnectionConfig::Cloud(_) => Some("aws_sqs"),
            config => Some(config.driver()),
        }
    }

    /// The connection a job sent to `connection` goes to. In the `testing` environment it's the
    /// default connection, `sync` unless the test sets `QUEUE_CONNECTION`, so jobs, chains,
    /// batches, and queued listeners, mail, and notifications that name their own connection
    /// still run inline. The named connection must still be defined.
    fn target<'a>(&'a self, connection: &'a str) -> Result<&'a str> {
        self.connection(connection)?;

        Ok(if self.testing { &self.config.default } else { connection })
    }

    /// Whether a job sent to `connection` runs as it's sent, on a `sync` connection.
    pub(crate) fn runs_inline(&self, connection: &str) -> Result<bool> {
        Ok(matches!(
            self.connection(self.target(connection)?)?,
            ConnectionConfig::Sync
        ))
    }

    async fn push(&self, connection: &str, queue: &str, payload: &Payload, delay: Duration) -> Result<()> {
        let connection = self.target(connection)?;
        match self.connection(connection)? {
            ConnectionConfig::Discard => Ok(()),
            ConnectionConfig::Sync => payload.run_once(connection, queue).await,
            _ => {
                self.driver(connection)
                    .await?
                    .push(queue, payload.encode()?, delay)
                    .await
            }
        }
    }

    pub(crate) async fn bulk(&self, connection: &str, queue: &str, payloads: &[Payload]) -> Result<()> {
        let connection = self.target(connection)?;
        if matches!(self.connection(connection)?, ConnectionConfig::Discard) {
            return Ok(());
        }
        let payloads = payloads.iter().map(Payload::encode).collect::<Result<Vec<_>>>()?;

        self.driver(connection).await?.bulk(queue, payloads).await
    }

    /// Count the jobs on a connection's queue by state, or return `None` when its driver can't.
    ///
    /// The `sync` and `discard` connections keep no jobs, so their counts are zero. On SQS, the
    /// counts are estimates, `oldest_pending` is `None`, and a released job counts as reserved
    /// until its delay passes.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let manager = laravel::queue::manager();
    /// if let Some(sizes) = manager.sizes(manager.default_connection(), "podcasts").await? {
    ///     println!("{} waiting, {} running", sizes.pending, sizes.reserved);
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the connection isn't defined, its driver can't be created, or its queue can't
    /// be read.
    pub async fn sizes(&self, connection: &str, queue: &str) -> Result<Option<QueueSizes>> {
        if matches!(
            self.connection(connection)?,
            ConnectionConfig::Sync | ConnectionConfig::Discard
        ) {
            return Ok(Some(QueueSizes::default()));
        }

        self.driver(connection).await?.sizes(queue).await
    }

    async fn driver(&self, name: &str) -> Result<Arc<dyn ErasedDriver>> {
        let config = self.connection(name)?;
        if matches!(config, ConnectionConfig::Sync | ConnectionConfig::Discard) {
            return Err(crate::error::fail(format!(
                "queue connection `{name}` uses the `{}` driver, which keeps no jobs to work",
                config.driver()
            )));
        }
        let driver = self.created().get(name).cloned();
        let driver = driver.unwrap_or_else(|| {
            let factory = self
                .drivers
                .0
                .get(&config.driver().to_ascii_lowercase())
                .cloned()
                .unwrap_or_else(|| Arc::new(|services, definition| Box::pin(built_in(services, definition))));
            let driver = LazyDriver::new(
                format!("queue connection `{name}`"),
                ConnectionDefinition::new(name, config.clone()),
                factory,
                self.services.clone(),
            );

            Arc::clone(self.created().entry(name.to_owned()).or_insert(Arc::new(driver)))
        });

        driver.get().await
    }

    #[cfg(all(feature = "sqs", feature = "database"))]
    pub(crate) fn cloud(&self) -> Option<&crate::config::queue::CloudQueue> {
        self.config
            .connections
            .values()
            .find_map(|connection| match connection {
                ConnectionConfig::Cloud(cloud) => Some(cloud),
                _ => None,
            })
    }

    fn created(&self) -> MutexGuard<'_, HashMap<String, Arc<LazyConnection>>> {
        self.created.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(feature = "database")]
    fn database(&self) -> Result<Arc<crate::db::DatabaseManager>> {
        self.services
            .built::<crate::db::DatabaseManager>()
            .ok_or_else(|| crate::error::fail("the database queue needs the database manager"))
    }

    #[cfg(feature = "database")]
    pub(crate) fn failed(&self) -> Result<Option<database::Failed>> {
        match &self.config.failed {
            FailedJobs::Database(config) => {
                let database = self.database()?;
                Ok(Some(database::Failed::new(&database, config)?))
            }
            FailedJobs::Discard => Ok(None),
            _ => unreachable!("every failed job store the configuration defines is handled above"),
        }
    }

    #[cfg(not(feature = "database"))]
    pub(crate) fn failed(&self) -> Result<Option<std::convert::Infallible>> {
        match &self.config.failed {
            FailedJobs::Database(_) => Err(crate::error::fail(
                "failed jobs are kept in a database table, which needs a database driver feature: \
                 `database-sqlite`, `database-postgres` or `database-mysql`; to discard them, set \
                 `config.queue.failed` to `FailedJobs::Discard`",
            )),
            FailedJobs::Discard => Ok(None),
            _ => unreachable!("every failed job store the configuration defines is handled above"),
        }
    }
}

#[cfg_attr(
    not(any(feature = "database", feature = "redis")),
    expect(unused_variables, reason = "only the database and redis drivers resolve services")
)]
async fn built_in(services: Container, definition: ConnectionDefinition) -> Result<Arc<dyn ErasedDriver>> {
    match definition.config() {
        #[cfg(feature = "database")]
        ConnectionConfig::Database(config) => {
            let database = services
                .built::<crate::db::DatabaseManager>()
                .ok_or_else(|| crate::error::fail("the database queue needs the database manager"))?;
            Ok(Arc::new(database::Jobs::new(database, config)))
        }
        #[cfg(not(feature = "database"))]
        ConnectionConfig::Database(_) => Err(crate::error::fail(
            "the database queue needs a database driver feature: `database-sqlite`, `database-postgres` or `database-mysql`",
        )),
        #[cfg(feature = "redis")]
        ConnectionConfig::Redis(config) => {
            let redis = services
                .built::<crate::redis::RedisManager>()
                .ok_or_else(|| crate::error::fail("the Redis queue needs the Redis manager"))?;
            Ok(Arc::new(redis::RedisDriver::new(redis, config)))
        }
        #[cfg(not(feature = "redis"))]
        ConnectionConfig::Redis(_) => Err(crate::error::fail("the `redis` queue driver needs the `redis` feature")),
        #[cfg(feature = "sqs")]
        ConnectionConfig::Sqs(config) => Ok(Arc::new(sqs::SqsDriver(Arc::new(sqs::Sqs::connect(config).await)))),
        #[cfg(feature = "sqs")]
        ConnectionConfig::Cloud(config) => Ok(Arc::new(cloud::CloudDriver::connect(config).await?)),
        #[cfg(not(feature = "sqs"))]
        ConnectionConfig::Sqs(_) | ConnectionConfig::Cloud(_) => Err(crate::error::fail(format!(
            "the `{}` queue driver needs the `sqs` feature",
            definition.config().driver()
        ))),
        ConnectionConfig::Sync | ConnectionConfig::Discard | ConnectionConfig::Custom(_) => {
            Err(crate::error::fail(format!(
                "queue connection `{}` uses the driver `{}`, which isn't registered",
                definition.name(),
                definition.config().driver()
            )))
        }
        _ => unreachable!("every queue connection the configuration defines is handled above"),
    }
}

impl fmt::Debug for QueueManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QueueManager")
            .field("default", &self.config.default)
            .field("connections", &self.connection_names())
            .finish_non_exhaustive()
    }
}

pub(crate) fn validate(config: &QueueConfig) -> Result<(), String> {
    if !config.connections.contains_key(&config.default) {
        return Err(format!(
            "the default queue connection `{}` isn't defined",
            config.default
        ));
    }

    #[cfg(feature = "database")]
    for (name, connection) in &config.connections {
        if let ConnectionConfig::Database(database) = connection
            && !database::is_valid_table(&database.table)
        {
            return Err(format!(
                "queue connection `{name}` uses the table `{}`, which must be letters, digits and underscores, \
                 optionally schema-qualified",
                database.table
            ));
        }
    }
    #[cfg(feature = "database")]
    for table in [&config.batches.table, &config.batches.jobs_table] {
        if !database::is_valid_table(table) {
            return Err(format!(
                "batches use the table `{table}`, which must be letters, digits and underscores, optionally schema-qualified"
            ));
        }
    }
    #[cfg(feature = "database")]
    if let FailedJobs::Database(failed) = &config.failed
        && !database::is_valid_table(&failed.table)
    {
        return Err(format!(
            "failed jobs use the table `{}`, which must be letters, digits and underscores, optionally schema-qualified",
            failed.table
        ));
    }

    job::check_names()?;
    callback::check_names()
}

/// Resolve the application's queue manager from its context.
///
/// # Panics
///
/// Panics outside an application context.
#[must_use]
#[track_caller]
pub fn manager() -> Inject<QueueManager> {
    container::built("laravel::queue::manager()")
}

/// Dispatch a job: await the returned [`PendingDispatch`] to push it, after optionally choosing
/// its connection, queue and delay. Jobs marked with [`#[job]`](macro@job) have a `dispatch`
/// method that calls this.
///
/// Awaiting returns the job's [`JobId`]. Inside a database transaction, the job waits for the
/// transaction to commit, and is discarded if it rolls back.
///
/// # Errors
///
/// Awaiting fails when the connection isn't defined, the job can't be encoded, or the connection
/// can't take it. A job on the `sync` connection runs as it's pushed, so its error is returned too.
///
/// # Panics
///
/// Awaiting panics outside a request, command or [`Application::scope`](crate::Application::scope).
#[track_caller]
pub fn dispatch<J: Job>(job: J) -> PendingDispatch<J> {
    PendingDispatch::new(job)
}

/// Chain jobs: await the returned [`PendingChain`] to dispatch the first of `jobs`, then each
/// later job once the one before it succeeds. `jobs` is a job, a tuple of jobs of any types, an
/// iterable of jobs of one type, or a batch, and [`then`](PendingChain::then) adds more.
///
/// Awaiting returns a [`ChainDispatched`] identifying the first step. The rest of the chain travels
/// in each job's payload, so a worker that runs the job dispatches the next one. A job may add
/// to its chain as it runs, with [`Attempt::prepend_to_chain`] and [`Attempt::append_to_chain`].
///
/// # Errors
///
/// Awaiting fails as [`dispatch`] does: when the connection isn't defined, a job can't be encoded,
/// or the connection can't take the first job. It also fails when the chain has no steps, or
/// when a chain starting with a batch has a delay. A leading batch needs the batches tables.
/// On the `sync` connection, jobs run as they're dispatched. A job's error returns, while a
/// batch reports its jobs' errors and cancels unless it allows failures.
///
/// # Panics
///
/// Awaiting panics outside a request, command or [`Application::scope`](crate::Application::scope).
#[track_caller]
pub fn chain<Kind>(jobs: impl IntoJobs<Kind>) -> PendingChain {
    PendingChain::new(jobs)
}

/// Push several jobs at once: await the returned [`PendingBulk`] to push `jobs`, in order, in as
/// few round trips as the connection's driver allows. `jobs` is a job, a tuple of jobs of any
/// types, or an iterable of jobs of one type. Iterables are consumed and encoded immediately.
///
/// Awaiting returns the jobs' [`JobId`]s, in order. Unlike a [`batch`], the jobs aren't tracked
/// together, so they need no batches tables. A debounced job is pushed on its own. Inside a
/// database transaction, the jobs wait for the transaction to commit, and are discarded if it
/// rolls back.
///
/// # Errors
///
/// Awaiting fails when the connection isn't defined, a job can't be encoded, `jobs` holds a
/// batch, or the connection can't take the jobs, in which case the jobs before the failing one
/// may have been pushed. On the `sync` connection, the jobs run as they're pushed, and the first
/// error returns.
///
/// # Panics
///
/// Awaiting panics outside a request, command or [`Application::scope`](crate::Application::scope).
#[track_caller]
pub fn bulk<Kind>(jobs: impl IntoJobs<Kind>) -> PendingBulk {
    PendingBulk::new(jobs)
}

/// Batch jobs: await the returned [`PendingBatch`] to dispatch every one of `jobs` at once, and
/// once they've all run, call the batch's [`then`](PendingBatch::then),
/// [`catch`](PendingBatch::catch) and [`finally`](PendingBatch::finally)
/// [callbacks](macro@callback). `jobs` is a job or [`chain`], a tuple of jobs and chains of any
/// types, or an iterable of jobs or chains of one type. Iterables are consumed and encoded
/// immediately.
///
/// Awaiting returns the batch's [`BatchId`], which [`find_batch`] reads the batch by. Each job of
/// the batch can read the ID with [`Attempt::batch_id`], add jobs to the batch with
/// [`Attempt::add_to_batch`], and cancel it with [`Attempt::cancel_batch`]. A batch passed to
/// [`PendingChain::then`] is a step of the chain.
///
/// # Errors
///
/// Awaiting fails when a job can't be encoded, a job's connection isn't defined, the batches
/// tables can't be written, or a job can't be dispatched, which cancels the batch. On the `sync` connection, the jobs run as
/// they're dispatched, and their errors are reported rather than returned.
///
/// # Panics
///
/// Awaiting panics outside a request, command or [`Application::scope`](crate::Application::scope).
#[track_caller]
pub fn batch<Kind>(jobs: impl IntoBatchJobs<Kind>) -> PendingBatch {
    PendingBatch::new(jobs)
}

/// Run a job straight away in this process, rather than queueing it, as the `sync` connection
/// does. Jobs marked with [`#[job]`](macro@job) have a `dispatch_sync` method that calls this.
///
/// The job runs in a fresh context of the application, with the dispatching context's values,
/// and doesn't wait for a database transaction to commit. A failure runs its `failed` hook.
///
/// # Errors
///
/// Returns the job's error, or a failure to encode or decode it.
///
/// # Panics
///
/// Panics outside a request, command or [`Application::scope`](crate::Application::scope).
#[track_caller]
pub fn dispatch_sync<J: Job>(job: J) -> impl Future<Output = Result<()>> + Send {
    dispatch::run_now(job, std::panic::Location::caller())
}
