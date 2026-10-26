use std::time::Duration;

use jiff::Timestamp;
use serde_json::Value;

use crate::Result;
use crate::console::{Commands, Console, clap};
use crate::container::Inject;
use crate::queue::QueueManager;
use crate::queue::database::{Failed, FailedJob};
use crate::queue::payload::{Payload, unix_now};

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
        let Some(failed) = manager.failed()? else {
            console.warn(NOT_KEPT);
            return Ok(());
        };
        let jobs = failed.all().await?;
        if jobs.is_empty() {
            console.info("No failed jobs found.");
            return Ok(());
        }

        console.table(
            ["ID", "Connection", "Queue", "Job", "Failed at"],
            jobs.iter().map(|job| {
                [
                    job.id.to_string(),
                    job.connection.clone(),
                    job.queue.clone(),
                    job_name(job),
                    failed_at(job),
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

        let Some(failed) = manager.failed()? else {
            console.warn(NOT_KEPT);
            return Ok(1);
        };
        let jobs = if ids.iter().any(|id| id == "all") {
            failed.all().await?.into_iter().rev().map(Ok).collect()
        } else {
            let mut jobs = Vec::new();
            for id in &ids {
                jobs.push(match id.parse() {
                    Ok(parsed) => failed.find(parsed).await?.ok_or_else(|| id.clone()),
                    Err(_) => Err(id.clone()),
                });
            }
            jobs
        };

        for job in jobs {
            let job = match job {
                Ok(job) => job,
                Err(id) => {
                    console.error(format!("no failed job has the ID `{id}`"));
                    failing = true;
                    continue;
                }
            };
            failing |= !retry_and_report(&manager, &failed, &job, console).await;
        }

        Ok(u8::from(failing))
    }
}

#[cfg(feature = "sqs")]
async fn retry_from_cloud(manager: &QueueManager, url: &str, console: &mut Console) -> bool {
    use crate::queue::cloud::{Events, dashboard};

    let Some(cloud) = manager.cloud() else {
        console.error(format!("no failed job has the ID `{url}`"));
        return false;
    };
    let jobs = match dashboard::jobs(url).await {
        Ok(jobs) => jobs,
        Err(error) => {
            console.error(error.to_string());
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
        let pushed = async {
            let mut payload = Payload::decode(&job.payload)?;
            payload.dispatched_at = unix_now();
            payload.deduplication_id = None;
            manager
                .push(&job.connection, &job.queue, &payload, Duration::ZERO)
                .await
        };
        match pushed.await {
            Ok(()) => {
                events.retried(&job).await;
                console.info(format!(
                    "Pushed failed job `{}` back onto the `{}` queue.",
                    job.id, job.queue
                ));
            }
            Err(error) => {
                console.error(format!("failed job `{}` couldn't be retried: {error}", job.id));
                retried = false;
            }
        }
    }

    retried
}

pub(super) async fn retry_and_report(
    manager: &QueueManager,
    failed: &Failed,
    job: &FailedJob,
    console: &mut Console,
) -> bool {
    match retry(manager, failed, job).await {
        Ok(()) => {
            console.success(format!(
                "Pushed failed job `{}` back onto the `{}` queue.",
                job.id, job.queue
            ));
            true
        }
        Err(error) => {
            console.error(format!("failed job `{}` couldn't be retried: {error}", job.id));
            false
        }
    }
}

async fn retry(manager: &QueueManager, failed: &Failed, job: &FailedJob) -> Result<()> {
    let mut payload = Payload::decode(&job.payload)?;
    payload.dispatched_at = unix_now();
    payload.deduplication_id = None;
    manager
        .push(&job.connection, &job.queue, &payload, Duration::ZERO)
        .await?;

    failed.forget(job.id).await?;

    Ok(())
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
        let Some(failed) = manager.failed()? else {
            console.warn(NOT_KEPT);
            return Ok(1);
        };
        let forgotten = match self.id.parse() {
            Ok(id) => failed.forget(id).await?,
            Err(_) => false,
        };
        if !forgotten {
            console.error(format!("no failed job has the ID `{}`", self.id));
            return Ok(1);
        }

        console.info(format!("Deleted failed job `{}`.", self.id));
        Ok(0)
    }
}

/// Delete failed queue jobs.
#[derive(clap::Parser)]
#[command(name = "queue:flush")]
struct Flush {
    /// Only delete jobs that failed more than this many hours ago.
    #[arg(long)]
    hours: Option<u32>,
}

#[crate::console::command]
impl Flush {
    async fn handle(self, manager: Inject<QueueManager>, console: &mut Console) -> Result<()> {
        let Some(failed) = manager.failed()? else {
            console.warn(NOT_KEPT);
            return Ok(());
        };
        let before = self
            .hours
            .map(|hours| unix_now().saturating_sub(i64::from(hours) * 3600));
        let deleted = failed.flush(before).await?;

        console.info(match deleted {
            1 => "Deleted 1 failed job.".to_owned(),
            deleted => format!("Deleted {deleted} failed jobs."),
        });
        Ok(())
    }
}

pub(super) const NOT_KEPT: &str = "Failed jobs aren't kept, since `config.queue.failed` is `FailedJobs::Discard`.";

fn job_name(job: &FailedJob) -> String {
    serde_json::from_str::<Value>(&job.payload)
        .ok()
        .and_then(|payload| Some(payload.get("job")?.as_str()?.to_owned()))
        .unwrap_or_default()
}

fn failed_at(job: &FailedJob) -> String {
    Timestamp::from_second(job.failed_at).map_or_else(
        |_| job.failed_at.to_string(),
        |time| {
            time.to_zoned(crate::now().time_zone().clone())
                .strftime("%Y-%m-%d %H:%M:%S")
                .to_string()
        },
    )
}
