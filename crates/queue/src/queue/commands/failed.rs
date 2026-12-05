use crate::console::ConsoleInternals as _;

use comfy_table::Cell;

use crate::Result;
use crate::console::markup::clean;
use crate::console::theme::type_label;
use crate::console::{Commands, Console, clap};
use crate::container::Inject;
use crate::queue::failed::not_kept;
use crate::queue::{FailedJob, JobId, QueueManager, failed_jobs, forget_failed_job, retry_failed_job};

pub(super) fn register(commands: &mut Commands) {
    commands
        .add::<ListFailed>()
        .add::<Retry>()
        .add::<Forget>()
        .add::<Flush>();
}

/// List failed queue jobs.
#[derive(clap::Parser)]
#[command(name = "queue:failed")]
struct ListFailed;

#[crate::console::command]
impl ListFailed {
    async fn handle(self, manager: Inject<QueueManager>, console: &mut Console) -> Result<()> {
        if manager.failed()?.is_none() {
            console.warn(NOT_KEPT);
            return Ok(());
        }
        let jobs = failed_jobs().await?;
        if jobs.is_empty() {
            console.info("No failed jobs found.");
            return Ok(());
        }

        console.listing(
            vec!["ID", "Queue", "Job", "Failed at"],
            jobs.iter().map(|job| {
                vec![
                    Cell::new(job.id),
                    Cell::new(format!("{}:{}", job.connection, job.queue)),
                    Cell::new(job.name.as_deref().map(type_label).unwrap_or_default()),
                    Cell::new(failed_at(job)),
                ]
            }),
        );
        Ok(())
    }
}

/// Retry failed queue jobs.
#[derive(clap::Parser)]
#[command(name = "queue:retry")]
struct Retry {
    /// The failed jobs' IDs, `all`, or a Laravel Cloud URL for failed jobs it kept.
    #[arg(required = true)]
    ids: Vec<String>,
}

#[crate::console::command]
impl Retry {
    async fn handle(self, manager: Inject<QueueManager>, console: &mut Console) -> Result<u8> {
        #[cfg(feature = "sqs")]
        let (urls, ids): (Vec<String>, Vec<String>) = self.ids.into_iter().partition(|id| id.starts_with("https://"));
        #[cfg(not(feature = "sqs"))]
        let ids = self.ids;
        let mut failing = false;
        #[cfg(feature = "sqs")]
        for url in &urls {
            failing |= !retry_from_cloud(&manager, url, console).await;
        }
        #[cfg(feature = "sqs")]
        if ids.is_empty() && !urls.is_empty() {
            return Ok(u8::from(failing));
        }

        if manager.failed()?.is_none() {
            return Err(not_kept());
        }
        let ids: Vec<_> = if ids.iter().any(|id| id == "all") {
            let jobs = failed_jobs().await?;
            if jobs.is_empty() {
                console.info("No failed jobs found.");
            }
            jobs.iter().rev().map(|job| Ok(job.id)).collect()
        } else {
            ids.into_iter().map(|id| id.parse::<JobId>().map_err(|_| id)).collect()
        };

        for id in ids {
            failing |= !match id {
                Ok(id) => retry_and_report(id, console).await,
                Err(id) => report_missing(&id, console),
            };
        }

        Ok(u8::from(failing))
    }
}

#[cfg(feature = "sqs")]
async fn retry_from_cloud(manager: &QueueManager, url: &str, console: &mut Console) -> bool {
    use crate::queue::cloud::{Events, dashboard};
    use crate::queue::failed::requeue;

    let Some(cloud) = manager.cloud() else {
        console.error(format!("no failed job has the ID `{url}`"));
        return false;
    };
    let jobs = match dashboard::jobs(url).await {
        Ok(jobs) => jobs,
        Err(error) => {
            console.error(clean(&error.to_string()));
            return false;
        }
    };
    if jobs.is_empty() {
        console.error(format!("no failed jobs were found at `{url}`"));
        return false;
    }

    let events = Events::new(&cloud.events);
    let mut retried = true;
    for job in jobs {
        let requeued = requeue(manager, &job.connection, &job.queue, &job.payload).await;
        if requeued.is_ok() {
            events.retried(&job).await;
        }
        retried &= report_retry(&job.id, &requeued, console);
    }

    retried
}

/// Retry the failed job `id`, and say whether it was retried.
async fn retry_and_report(id: JobId, console: &mut Console) -> bool {
    match retry_failed_job(id).await {
        Ok(true) => report_retry(id, &Ok(()), console),
        Ok(false) => report_missing(id, console),
        Err(error) => report_retry(id, &Err(error), console),
    }
}

fn report_retry(id: impl std::fmt::Display, retried: &Result<()>, console: &mut Console) -> bool {
    match retried {
        Ok(()) => console.success(format!("Failed job `{id}` retried.")),
        Err(error) => console.error(format!(
            "failed job `{id}` couldn't be retried: {}",
            clean(&error.to_string())
        )),
    }

    retried.is_ok()
}

fn report_missing(id: impl std::fmt::Display, console: &mut Console) -> bool {
    console.error(format!("no failed job has the ID `{id}`"));

    false
}

/// Delete a failed queue job.
#[derive(clap::Parser)]
#[command(name = "queue:forget")]
struct Forget {
    /// The failed job's ID.
    id: String,
}

#[crate::console::command]
impl Forget {
    async fn handle(self, manager: Inject<QueueManager>, console: &mut Console) -> Result<u8> {
        if manager.failed()?.is_none() {
            return Err(not_kept());
        }
        let forgotten = match self.id.parse() {
            Ok(id) => forget_failed_job(id).await?,
            Err(_) => false,
        };
        if !forgotten {
            report_missing(&self.id, console);
            return Ok(1);
        }

        console.success(format!("Failed job `{}` deleted.", self.id));
        Ok(0)
    }
}

/// Delete failed queue jobs.
#[derive(clap::Parser)]
#[command(name = "queue:flush")]
struct Flush {
    /// Only delete jobs that failed more than this many hours ago.
    #[arg(long, value_name = "HOURS")]
    hours: Option<u32>,
}

#[crate::console::command]
impl Flush {
    async fn handle(self, manager: Inject<QueueManager>, console: &mut Console) -> Result<()> {
        let Some(failed) = manager.failed()? else {
            console.warn(NOT_KEPT);
            return Ok(());
        };
        let deleted = failed.flush(self.hours.map(super::hours_ago)).await?;

        match deleted {
            0 => console.info("No failed jobs found."),
            1 => console.success("1 failed job deleted."),
            deleted => console.success(format!("{deleted} failed jobs deleted.")),
        }
        Ok(())
    }
}

const NOT_KEPT: &str = "Failed jobs aren't kept. `config.queue.failed` is `FailedJobs::Discard`.";

fn failed_at(job: &FailedJob) -> String {
    job.failed_at
        .to_zoned_datetime(crate::now().time_zone().clone())
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string()
}
