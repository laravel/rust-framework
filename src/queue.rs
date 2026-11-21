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

pub(crate) use laravel_queue::queue::*;
#[doc(hidden)]
pub use laravel_queue::queue::{__CallbackRegistration, __Registration, __queueable};
#[doc(inline)]
pub use laravel_queue::queue::{
    Attempt, Batch, BatchId, Callback, CallbackList, Catch, ChainCatch, ChainDispatched, ConnectionDefinition, Driver,
    Drivers, Failed, Finally, HEARTBEAT, IntoBatchJob, IntoBatchJobs, IntoJobs, IntoMiddleware, Job, JobId, JobList,
    JobOptions, JobResult, JobTimedOut, JobTypes, LEASE, Middleware, MiddlewareGroup, MissingModels, Next,
    ParseIdError, PendingBatch, PendingBulk, PendingChain, PendingDispatch, Pushed, PushedBatch, QueueFake,
    QueueManager, QueueSizes, Queueable, Reservation, ReservedJob, Then, batch, bulk, callback, cancel_batch, chain,
    dispatch, dispatch_sync, events, fake, find_batch, job, manager, middleware,
};
