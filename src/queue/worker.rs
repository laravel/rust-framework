use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tracing::Instrument;

#[cfg(feature = "database")]
use super::database::{self, FailedJob};
use super::events::{JobFailed, JobInfo, JobOutcome, JobProcessed};
use super::job::Registered;
use super::payload::{ContextValues, Outcome, Payload, Place, Ran, unix_now};
use super::{ErasedDriver, ErasedJob, Failed, HEARTBEAT, JobId, JobOptions, JobTimedOut, QueueManager, Reservation};
use crate::context::Context;
use crate::{Error, Result};

const DEFAULT_TRIES: u32 = 1;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

const ERRORS_TTL: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug)]
pub(crate) struct Processed {
    pub(crate) name: String,
    pub(crate) outcome: JobOutcome,
    pub(crate) duration: Duration,
}

pub(crate) type Reserved = Arc<dyn ErasedJob>;

pub(crate) struct Worker {
    connection: String,
    driver: Arc<dyn ErasedDriver>,
    #[cfg(feature = "database")]
    failed: Option<database::Failed>,
}

impl Worker {
    pub(crate) async fn new(manager: &QueueManager, connection: &str) -> Result<(Self, String)> {
        let (driver, queue) = manager.worked(connection).await?;
        #[cfg_attr(
            not(feature = "database"),
            expect(unused_variables, reason = "failed jobs need a database")
        )]
        let failed = manager.failed()?;
        let worker = Self {
            connection: connection.to_owned(),
            driver,
            #[cfg(feature = "database")]
            failed,
        };

        Ok((worker, queue))
    }

    pub(crate) async fn reserve(&self, queues: &[String]) -> Result<Option<Reserved>> {
        self.driver.reserve(queues).await
    }

    pub(crate) async fn process(&self, job: Reserved) -> Result<Processed> {
        let started = Instant::now();
        let payload = match Payload::decode(job.payload()) {
            Ok(payload) => payload,
            Err(error) => return self.unreadable(&job, error, started).await,
        };
        let options = Registered::find(&payload.job)
            .map(|registered| registered.options())
            .unwrap_or_default();
        let place = Place {
            connection: &self.connection,
            queue: job.queue(),
            number: job.attempts(),
        };
        let span = payload.span(place);
        #[cfg(feature = "opentelemetry")]
        crate::foundation::opentelemetry::continue_from(&span, &payload.trace);

        self.run(&job, &payload, place, &options, started)
            .instrument(span)
            .await
    }

    async fn run(
        &self,
        job: &Reserved,
        payload: &Payload,
        place: Place<'_>,
        options: &JobOptions,
        started: Instant,
    ) -> Result<Processed> {
        let timeout = options.timeout.unwrap_or(DEFAULT_TIMEOUT);
        let errors = options.max_errors.map(|max| Errors::new(payload.id, max));

        let (outcome, context) = match exhausted(job, payload, options, errors.as_ref()).await {
            Some(error) => (Outcome::Failed { error, retry: false }, None),
            None => {
                let ran = self
                    .with_heartbeat(job, async {
                        match tokio::time::timeout(timeout, payload.attempt(place)).await {
                            Ok(Ran {
                                outcome,
                                chain,
                                batch,
                                context,
                            }) => {
                                // The job stays queued until its batch and chain have it, so neither is lost...
                                let outcome = match payload.finish(&outcome, chain, batch, context.as_ref()).await {
                                    Ok(()) => outcome,
                                    Err(error) if matches!(outcome, Outcome::Failed { .. }) => {
                                        payload.report(error).await;
                                        outcome
                                    }
                                    Err(error) => Outcome::Failed { error, retry: true },
                                };
                                (outcome, context)
                            }
                            Err(_) => (
                                Outcome::Failed {
                                    error: JobTimedOut::new(timeout).into(),
                                    retry: true,
                                },
                                None,
                            ),
                        }
                    })
                    .await;
                if let Some(errors) = &errors {
                    errors.finished().await;
                }
                ran
            }
        };
        let outcome = self
            .settle(job, payload, place, options, outcome, context.as_ref())
            .await
            .inspect_err(|_| {
                tracing::Span::current().record("otel.status_code", "error");
            })?;
        let duration = started.elapsed();
        if matches!(outcome, JobOutcome::Failed | JobOutcome::Retrying) {
            tracing::Span::current().record("otel.status_code", "error");
        }

        payload
            .in_context(async {
                tracing::info!(target: "laravel::queue", %outcome, duration_ms = duration.as_millis(), "Job processed");
                emit(JobProcessed {
                    job: info(payload, place),
                    outcome,
                    duration,
                })
                .await;
            })
            .await;

        Ok(Processed {
            name: payload.job.clone(),
            outcome,
            duration,
        })
    }

    async fn with_heartbeat<F: Future>(&self, job: &Reserved, future: F) -> F::Output {
        let renewals = heartbeat(Arc::clone(job)).instrument(crate::foundation::logging::untraced());
        let _heartbeat = AbortOnDrop(crate::task::spawn(renewals));

        future.await
    }

    async fn settle(
        &self,
        job: &Reserved,
        payload: &Payload,
        place: Place<'_>,
        options: &JobOptions,
        outcome: Outcome,
        context: Option<&ContextValues>,
    ) -> Result<JobOutcome> {
        let errors = options.max_errors.map(|max| Errors::new(payload.id, max));
        let outcome = match outcome {
            Outcome::Succeeded => {
                self.finish(job.delete().await?);
                JobOutcome::Succeeded
            }
            Outcome::Deleted => {
                self.finish(job.delete().await?);
                JobOutcome::Deleted
            }
            Outcome::Debounced => {
                self.finish(job.delete().await?);
                JobOutcome::Debounced
            }
            Outcome::Skipped => {
                self.finish(job.delete().await?);
                JobOutcome::Deleted
            }
            Outcome::Released(delay) => {
                self.finish(job.release(delay).await?);
                return Ok(JobOutcome::Released);
            }
            Outcome::Failed { error, retry } => {
                let out_of_tries = match options.retry_for {
                    Some(_) => expired(payload, options),
                    None => job.attempts() >= options.tries.unwrap_or(DEFAULT_TRIES),
                };
                let done = !retry
                    || out_of_tries
                    || match &errors {
                        Some(errors) => errors.exceeded().await,
                        None => false,
                    };
                if done {
                    let timeout = options.timeout.unwrap_or(DEFAULT_TIMEOUT);
                    self.fail(job, payload, place, timeout, error, context).await?
                } else {
                    payload.report(error).await;
                    self.finish(job.release(backoff(&options.backoff, job.attempts())).await?);
                    return Ok(JobOutcome::Retrying);
                }
            }
        };
        if let Some(errors) = &errors {
            errors.forget().await;
        }

        Ok(outcome)
    }

    async fn fail(
        &self,
        job: &Reserved,
        payload: &Payload,
        place: Place<'_>,
        timeout: Duration,
        error: Error,
        context: Option<&ContextValues>,
    ) -> Result<JobOutcome> {
        match job.fail(&error).await? {
            Failed::Lost => {
                self.finish(Reservation::Lost);
                return Ok(JobOutcome::Failed);
            }
            Failed::Removed => self.record(job, payload.id, &error).await,
            Failed::Kept => {}
        }
        if tokio::time::timeout(timeout, payload.run_failed_hook(place, &error, context))
            .await
            .is_err()
        {
            payload.report(JobTimedOut::new(timeout).into()).await;
        }
        payload
            .in_context(async {
                emit(JobFailed {
                    job: info(payload, place),
                    error: error.clone(),
                })
                .await;
                Context::expect("a failed job").report(error);
            })
            .await;

        Ok(JobOutcome::Failed)
    }

    async fn unreadable(&self, job: &Reserved, error: Error, started: Instant) -> Result<Processed> {
        let stored: Option<Value> = serde_json::from_str(job.payload()).ok();
        let field = |name: &str| {
            stored
                .as_ref()
                .and_then(|stored| stored.get(name)?.as_str().map(str::to_owned))
        };
        let name = field("job").unwrap_or_else(|| "an unreadable job".to_owned());

        let failed = job.fail(&error).await?;
        if failed == Failed::Removed {
            let id = match field("id").and_then(|id| id.parse().ok()) {
                Some(id) => id,
                None => JobId::generate()?,
            };
            self.record(job, id, &error).await;
        }
        let reservation = match failed {
            Failed::Lost => Reservation::Lost,
            Failed::Removed | Failed::Kept => Reservation::Held,
        };
        if self.finish(reservation) {
            Context::expect("a queue worker").report(error);
        }

        Ok(Processed {
            name,
            outcome: JobOutcome::Failed,
            duration: started.elapsed(),
        })
    }

    #[cfg(feature = "database")]
    async fn record(&self, job: &Reserved, id: JobId, error: &Error) {
        let Some(failed) = &self.failed else {
            return;
        };
        let record = FailedJob {
            id,
            connection: self.connection.clone(),
            queue: job.queue().to_owned(),
            payload: job.payload().to_owned(),
            error: error.to_string(),
            failed_at: unix_now(),
        };

        if let Err(error) = failed.record(&record).await {
            Context::expect("a queue worker").report(error);
        }
    }

    #[cfg(not(feature = "database"))]
    #[expect(clippy::unused_async, reason = "the same signature as with a database")]
    async fn record(&self, _job: &Reserved, _id: JobId, _error: &Error) {}

    fn finish(&self, reservation: Reservation) -> bool {
        if reservation == Reservation::Lost {
            tracing::warn!(
                target: "laravel::queue",
                connection = %self.connection,
                "A job's reservation lapsed before it finished, and another worker took it over"
            );
        }

        reservation == Reservation::Held
    }
}

async fn heartbeat(job: Reserved) {
    let mut interval = tokio::time::interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
    loop {
        interval.tick().await;
        match job.renew().await {
            Ok(Reservation::Held) => {}
            Ok(Reservation::Lost) => {
                tracing::warn!(
                    target: "laravel::queue",
                    "Another worker took over this job after its reservation lapsed, so it may run twice"
                );
                return;
            }
            Err(error) => {
                tracing::warn!(target: "laravel::queue", %error, "The job's reservation couldn't be renewed")
            }
        }
    }
}

struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn exhausted(job: &Reserved, payload: &Payload, options: &JobOptions, errors: Option<&Errors>) -> Option<Error> {
    let tries = options.tries.unwrap_or(DEFAULT_TRIES);
    if expired(payload, options) {
        return Some(Error::msg(
            500,
            format!("`{}` has run past its `retry_for`", payload.job),
        ));
    }
    if options.retry_for.is_none() && job.attempts() > tries {
        return Some(Error::msg(
            500,
            format!(
                "`{}` has been attempted more than its {tries} `tries` allow",
                payload.job
            ),
        ));
    }

    let errors = errors?;
    if errors.started().await {
        return None;
    }
    tracing::warn!(
        target: "laravel::queue",
        job = %payload.job,
        "The worker running this job stopped before it finished, which counts as an error"
    );
    errors.exceeded().await.then(|| {
        Error::msg(
            500,
            format!(
                "`{}` stopped its worker, and that was the last of its {} `max_errors`",
                payload.job, errors.max
            ),
        )
    })
}

fn expired(payload: &Payload, options: &JobOptions) -> bool {
    options.retry_for.is_some_and(|window| {
        let window = i64::try_from(window.as_secs()).unwrap_or(i64::MAX);
        payload.dispatched_at.saturating_add(window) <= unix_now()
    })
}

struct Errors {
    max: u32,
    count: String,
    running: String,
}

impl Errors {
    fn new(id: JobId, max: u32) -> Self {
        Self {
            max,
            count: format!("laravel:job-errors:{id}"),
            running: format!("laravel:job-running:{id}"),
        }
    }

    async fn started(&self) -> bool {
        let added = async {
            crate::cache::manager()
                .default_store()?
                .add(&self.running, true, ERRORS_TTL)
                .await
        };

        added.await.unwrap_or_else(|error| {
            cache_failed(&error);
            true
        })
    }

    async fn finished(&self) {
        let forgotten = async { crate::cache::manager().default_store()?.forget(&self.running).await };
        if let Err(error) = forgotten.await {
            cache_failed(&error);
        }
    }

    async fn exceeded(&self) -> bool {
        let counted = async {
            crate::cache::manager()
                .default_store()?
                .increment_or_add(&self.count, 1, ERRORS_TTL)
                .await
        };

        match counted.await {
            Ok(count) => count >= i64::from(self.max),
            Err(error) => {
                cache_failed(&error);
                false
            }
        }
    }

    async fn forget(&self) {
        for key in [&self.count, &self.running] {
            let forgotten = async { crate::cache::manager().default_store()?.forget(key).await };
            if let Err(error) = forgotten.await {
                cache_failed(&error);
            }
        }
    }
}

fn cache_failed(error: &Error) {
    tracing::warn!(target: "laravel::queue", %error, "A job's errors couldn't be counted in the cache");
}

fn backoff(delays: &[Duration], attempt: u32) -> Duration {
    let index = usize::try_from(attempt.saturating_sub(1)).unwrap_or(usize::MAX);

    delays
        .get(index)
        .or_else(|| delays.last())
        .copied()
        .unwrap_or(Duration::ZERO)
}

fn info(payload: &Payload, place: Place<'_>) -> JobInfo {
    JobInfo {
        id: payload.id,
        name: payload.job.clone(),
        connection: place.connection.to_owned(),
        queue: place.queue.to_owned(),
        attempt: place.number,
    }
}

async fn emit<E: Send + Sync + 'static>(event: E) {
    if let Err(error) = super::catch(crate::event::dispatch(event)).await {
        Context::expect("a queue event").report(error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_follows_the_delays_and_repeats_the_last() {
        let delays = [Duration::from_secs(10), Duration::from_secs(60)];

        assert_eq!(backoff(&delays, 1), Duration::from_secs(10));
        assert_eq!(backoff(&delays, 2), Duration::from_secs(60));
        assert_eq!(backoff(&delays, 5), Duration::from_secs(60));
        assert_eq!(backoff(&[], 3), Duration::ZERO);
    }
}
