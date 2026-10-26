#[cfg(feature = "database")]
mod batches;
mod control;
#[cfg(feature = "database")]
mod failed;

use std::sync::Arc;
use std::time::Duration;

use futures_util::stream::{FuturesUnordered, StreamExt};
use tokio::time::Instant;
use tracing::Instrument;

use self::control::{Next, Signals};
use super::QueueManager;
use super::events::JobOutcome;
use super::worker::{Processed, Worker};
use crate::console::{Commands, Console, clap, trap_stop};
use crate::container::Inject;
use crate::context::Context;
use crate::foundation::logging::untraced;
use crate::{Error, Result};

pub(crate) fn register(commands: &mut Commands) {
    commands.add::<Work>().add::<Clear>();
    control::register(commands);
    #[cfg(feature = "database")]
    failed::register(commands);
    #[cfg(feature = "database")]
    batches::register(commands);
}

const LINE_WIDTH: usize = 100;

const MAX_ERROR_WAIT: Duration = Duration::from_secs(60);

/// Process jobs on the queue.
#[derive(clap::Parser)]
#[command(name = "queue:work")]
struct Work {
    /// The queue connection to work.
    connection: Option<String>,
    /// The queues to work, in priority order, as `high,default`, instead of the connection's.
    #[arg(long, value_delimiter = ',')]
    queue: Vec<String>,
    /// How many jobs to run at the same time.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..))]
    concurrency: u16,
    /// How many seconds to wait before checking again when no job is available.
    #[arg(long, default_value_t = 3)]
    sleep: u64,
    /// Stop after taking this many jobs, once they finish.
    #[arg(long)]
    max_jobs: Option<u64>,
    /// Stop after this many seconds, once running jobs finish.
    #[arg(long)]
    max_time: Option<u64>,
    /// Stop once no job is available.
    #[arg(long)]
    stop_when_empty: bool,
}

#[crate::console::command]
impl Work {
    async fn handle(self, manager: Inject<QueueManager>, console: &mut Console) -> Result<()> {
        let mut stop = trap_stop(&self)?;
        let connection = self
            .connection
            .clone()
            .unwrap_or_else(|| manager.default_connection().to_owned());
        let (worker, queue) = Worker::new(&manager, &connection).await?;
        let worker = Arc::new(worker);
        let queues = if self.queue.is_empty() {
            vec![queue]
        } else {
            self.queue.clone()
        };
        console.info(format!(
            "Processing jobs from the `{}` {} on the `{connection}` connection.",
            queues.join("`, `"),
            if queues.len() == 1 { "queue" } else { "queues" },
        ));

        let deadline = self
            .max_time
            .map(|seconds| Instant::now() + Duration::from_secs(seconds));
        let sleep = Duration::from_secs(self.sleep);
        let mut running = FuturesUnordered::new();
        let mut taken = 0_u64;
        let mut error_wait = None;
        let mut signals = Signals::new(&connection, &queues).instrument(untraced()).await;
        let mut lost = None;
        loop {
            if *stop.borrow()
                || lost.is_some()
                || self.max_jobs.is_some_and(|max| taken >= max)
                || deadline.is_some_and(|deadline| Instant::now() >= deadline)
            {
                break;
            }
            if running.len() >= usize::from(self.concurrency) {
                tokio::select! {
                    biased;
                    Ok(()) = stop.changed() => {}
                    Some(finished) = running.next() => lost = lost.or(write(finished, console)),
                }
                continue;
            }

            let unpaused = match signals.check(console).instrument(untraced()).await {
                Next::Restart => {
                    console.info("Restarting, as `queue:restart` asked.");
                    break;
                }
                Next::Reserve(unpaused) => unpaused,
            };
            let reserved = if unpaused.is_empty() {
                Ok(None)
            } else {
                tokio::select! {
                    biased;
                    Ok(()) = stop.changed() => continue,
                    reserved = worker.reserve(&unpaused).instrument(untraced()) => reserved,
                }
            };
            let wait = match reserved {
                Ok(Some(job)) => {
                    taken += 1;
                    error_wait = None;
                    let worker = Arc::clone(&worker);
                    running.push(crate::task::spawn(async move { worker.process(job).await }));
                    continue;
                }
                Ok(None) if self.stop_when_empty && running.is_empty() => break,
                Ok(None) => {
                    error_wait = None;
                    (!self.stop_when_empty).then_some(sleep)
                }
                Err(error) if self.stop_when_empty || stops_worker(&error) => {
                    while let Some(finished) = running.next().await {
                        let _ = write(finished, console);
                    }
                    return Err(error);
                }
                Err(error) => {
                    let wait = error_wait.map_or(sleep.max(Duration::from_secs(1)), |wait: Duration| {
                        (wait * 2).min(MAX_ERROR_WAIT)
                    });
                    error_wait = Some(wait);
                    console.error(format!("couldn't reserve a job, trying again in {wait:?}: {error}"));
                    Context::expect("queue:work").report(error);
                    Some(wait)
                }
            };

            tokio::select! {
                biased;
                Ok(()) = stop.changed() => {}
                Some(finished) = running.next(), if !running.is_empty() => lost = lost.or(write(finished, console)),
                () = tokio::time::sleep(wait.unwrap_or_default()), if wait.is_some() => {}
            }
        }

        match running.len() {
            0 => {}
            1 => console.info("Waiting for 1 running job to finish."),
            running => console.info(format!("Waiting for {running} running jobs to finish.")),
        }
        while let Some(finished) = running.next().await {
            lost = lost.or(write(finished, console));
        }

        lost.map_or(Ok(()), Err)
    }
}

fn stops_worker(error: &Error) -> bool {
    #[cfg(feature = "sqs")]
    return error.is::<super::cloud::AgentUnreachable>();
    #[cfg(not(feature = "sqs"))]
    {
        let _ = error;
        false
    }
}

#[must_use]
fn write(
    finished: std::result::Result<Result<Processed>, tokio::task::JoinError>,
    console: &mut Console,
) -> Option<Error> {
    match finished.map_err(Error::from).and_then(|processed| processed) {
        Ok(processed) => {
            let time = crate::now().strftime("%Y-%m-%d %H:%M:%S").to_string();
            let label = if console.is_captured() {
                label(processed.outcome).to_owned()
            } else {
                styled(processed.outcome).to_string()
            };
            console.line(format!("{} {label}", line(&time, &processed)));
        }
        Err(error) if stops_worker(&error) => return Some(error),
        Err(error) => {
            console.error(format!("a job couldn't be settled: {error}"));
            Context::expect("queue:work").report(error);
        }
    }

    None
}

fn line(time: &str, processed: &Processed) -> String {
    let left = format!("  {time} {}", processed.name);
    let right = duration(processed.duration);
    let label = label(processed.outcome).len();
    let dots = LINE_WIDTH
        .saturating_sub(left.chars().count() + right.chars().count() + label + 3)
        .max(3);

    format!("{left} {} {right}", ".".repeat(dots))
}

fn styled(outcome: JobOutcome) -> ::console::StyledObject<&'static str> {
    let label = ::console::style(label(outcome)).bold();
    match outcome {
        JobOutcome::Succeeded | JobOutcome::Deleted | JobOutcome::Debounced => label.green(),
        JobOutcome::Released | JobOutcome::Retrying => label.yellow(),
        JobOutcome::Failed => label.red(),
    }
}

const fn label(outcome: JobOutcome) -> &'static str {
    match outcome {
        JobOutcome::Succeeded => "DONE",
        JobOutcome::Released => "RELEASED",
        JobOutcome::Deleted => "DELETED",
        JobOutcome::Debounced => "DEBOUNCED",
        JobOutcome::Retrying => "RETRYING",
        JobOutcome::Failed => "FAILED",
    }
}

fn duration(duration: Duration) -> String {
    if duration < Duration::from_secs(1) {
        format!("{:.2}ms", duration.as_secs_f64() * 1000.0)
    } else {
        format!("{:.2}s", duration.as_secs_f64())
    }
}

/// Delete all jobs on a queue.
#[derive(clap::Parser)]
#[command(name = "queue:clear")]
struct Clear {
    /// The queue connection to clear.
    connection: Option<String>,
    /// The queue to clear, instead of the connection's.
    #[arg(long)]
    queue: Option<String>,
}

#[crate::console::command]
impl Clear {
    async fn handle(self, manager: Inject<QueueManager>, console: &mut Console) -> Result<()> {
        let connection = self
            .connection
            .unwrap_or_else(|| manager.default_connection().to_owned());
        let (driver, queue) = manager.worked(&connection).await?;
        let queue = self.queue.unwrap_or(queue);
        let deleted = driver.clear(&queue).await?;

        console.info(format!(
            "Cleared {deleted} {} from the `{queue}` queue on the `{connection}` connection.",
            if deleted == 1 { "job" } else { "jobs" }
        ));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_lines_pad_between_the_job_and_its_outcome() {
        let processed = Processed {
            name: "app::jobs::ProcessPodcast".into(),
            outcome: JobOutcome::Retrying,
            duration: Duration::from_micros(12_345),
        };
        let line = format!("{} RETRYING", line("2026-10-19 14:00:01", &processed));

        assert!(
            line.starts_with("  2026-10-19 14:00:01 app::jobs::ProcessPodcast ...."),
            "{line}"
        );
        assert!(line.ends_with("... 12.35ms RETRYING"), "{line}");
        assert_eq!(line.chars().count(), LINE_WIDTH);
    }
}
