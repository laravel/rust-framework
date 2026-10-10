use std::panic::AssertUnwindSafe;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::stream::{FuturesUnordered, StreamExt};
use serde::Serialize;
use tokio::process::Command as Process;
use tokio::sync::Notify;

use super::{
    Schedule, ScheduledTaskFailed, ScheduledTaskFinished, ScheduledTaskSkipped, ScheduledTaskStarting, TaskInfo,
    TaskResult,
};
use crate::console::{Command, Commands, Console, Signal, clap};
use crate::container::Inject;
use crate::context::Context;
use crate::event;
use crate::{Application, Result};

pub(crate) fn register(commands: &mut Commands) {
    commands.add::<Run>().add::<List>().add::<Work>();
}

/// Execute tasks due in the current minute.
#[derive(clap::Parser)]
#[command(name = "schedule:run")]
struct Run;

#[crate::console::command]
impl Run {
    async fn handle(self, app: &Application, schedule: Inject<Schedule>, console: &mut Console) -> Result<u8> {
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stopping);
        self.trap(stop_signals(), move |_| {
            stop.store(true, Ordering::SeqCst);
        })?;
        let now = crate::now().timestamp();
        let due: Vec<_> = schedule
            .tasks
            .iter()
            .filter(|task| task.is_due(now, app.config()))
            .collect();
        let mut failed = false;
        if due.is_empty() {
            console.info("No scheduled tasks are ready to run.")?;
        }
        for task in due {
            if stopping.load(Ordering::SeqCst) {
                break;
            }
            failed |= app
                .scope(async {
                    crate::context::add("scheduled_task", &task.description);
                    match catch(task.filters_pass()).await {
                        Ok(false) => return emit(ScheduledTaskSkipped { task: task.info() }).await,
                        Err(error) => {
                            let result = TaskResult {
                                task: task.info(),
                                exit_code: None,
                                error: Some(error.to_string()),
                                duration: Duration::ZERO,
                                output: None,
                            };
                            Context::expect("scheduled filter failure").report(error);
                            console.error(format!(
                                "{}: {}",
                                task.description,
                                result.error.as_deref().unwrap_or_default()
                            ))?;
                            emit(ScheduledTaskFailed { result }).await?;
                            return Ok(true);
                        }
                        Ok(true) => {}
                    }
                    console.info(format!("Running [{}]", task.description))?;
                    let mut failed = emit(ScheduledTaskStarting { task: task.info() }).await?;
                    let result = task.execute(app, console.is_captured()).await;
                    failed |= emit(ScheduledTaskFinished { result: result.clone() }).await?;
                    if !result.succeeded() {
                        failed = true;
                        console.error(format!(
                            "{}: {}",
                            task.description,
                            result.error.as_deref().unwrap_or("task failed")
                        ))?;
                        emit(ScheduledTaskFailed { result }).await?;
                    }
                    Ok::<_, crate::Error>(failed)
                })
                .await?;
        }
        Ok(u8::from(failed))
    }
}

/// List scheduled tasks and their next calendar occurrence.
#[derive(clap::Parser)]
#[command(name = "schedule:list")]
struct List {
    /// Print definitions as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Serialize)]
struct Listing {
    #[serde(flatten)]
    task: TaskInfo,
    next_run: Option<String>,
}

#[crate::console::command]
impl List {
    async fn handle(self, schedule: Inject<Schedule>, console: &mut Console) -> Result<()> {
        let now = crate::now().timestamp();
        let tasks: Vec<_> = schedule
            .tasks
            .iter()
            .map(|task| Listing {
                task: task.info(),
                next_run: task.next_run(now).map(|time| time.to_string()),
            })
            .collect();
        if self.json {
            console.line(serde_json::to_string_pretty(&tasks)?)?;
        } else if tasks.is_empty() {
            console.info("Your application has no scheduled tasks.")?;
        } else {
            console.table(
                ["Task", "Command", "Expression", "Timezone", "Next Run"],
                tasks.iter().map(|task| {
                    [
                        task.task.name.clone(),
                        task.task.command.as_ref().map_or(String::new(), |command| {
                            std::iter::once(command.clone())
                                .chain(task.task.arguments.iter().map(|argument| format!("{argument:?}")))
                                .collect::<Vec<_>>()
                                .join(" ")
                        }),
                        task.task.expression.clone(),
                        task.task.timezone.clone(),
                        task.next_run
                            .clone()
                            .unwrap_or_else(|| "No occurrence within four years".to_owned()),
                    ]
                }),
            )?;
        }
        Ok(())
    }
}

/// Run the scheduler every minute until interrupted.
#[derive(clap::Parser)]
#[command(name = "schedule:work")]
struct Work;

#[crate::console::command]
impl Work {
    async fn handle(self, app: &Application, console: &mut Console) -> Result<u8> {
        if console.is_captured() {
            console.error("The schedule:work command requires the application's binary. Use schedule:run to test scheduled tasks in-process.")?;
            return Ok(1);
        }
        let stopping = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(Notify::new());
        let stop = Arc::clone(&stopping);
        let notify = Arc::clone(&stopped);
        self.trap(stop_signals(), move |_| {
            stop.store(true, Ordering::SeqCst);
            notify.notify_one();
        })?;
        console.info("Running the scheduler every minute. Press Ctrl+C to stop.")?;
        let mut runs = FuturesUnordered::new();
        let timer = tokio::time::sleep(until_next_minute());
        tokio::pin!(timer);
        let mut last_minute = None;
        loop {
            if stopping.load(Ordering::SeqCst) {
                break;
            }
            tokio::select! {
                biased;
                () = stopped.notified() => break,
                result = runs.next(), if !runs.is_empty() => {
                    if let Some(Err(error)) = result {
                        console.error(format!("Failed to wait for scheduler process: {error}"))?;
                    }
                }
                () = &mut timer => {
                    let minute = crate::now().timestamp().as_second().div_euclid(60);
                    if last_minute != Some(minute) {
                        let mut command = Process::new(std::env::current_exe()?);
                        command.arg("schedule:run").arg("--no-interaction")
                            .current_dir(&app.config().app.base_path).stdin(Stdio::null()).kill_on_drop(true);
                        if console.is_quiet() { command.arg("--quiet"); }
                        let mut child = command.spawn()?;
                        runs.push(async move { child.wait().await });
                        last_minute = Some(minute);
                    }
                    timer.as_mut().reset(tokio::time::Instant::now() + until_next_minute());
                }
            }
        }
        while let Some(result) = runs.next().await {
            result?;
        }
        Ok(0)
    }
}

fn until_next_minute() -> Duration {
    let nanos = crate::now().timestamp().as_nanosecond().rem_euclid(60_000_000_000);
    Duration::from_nanos((60_000_000_000 - nanos) as u64)
}

fn stop_signals() -> Vec<Signal> {
    let mut signals = vec![Signal::Interrupt];
    #[cfg(unix)]
    signals.push(Signal::Terminate);
    signals
}

pub(super) async fn catch<F, T>(future: F) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    AssertUnwindSafe(future)
        .catch_unwind()
        .await
        .unwrap_or_else(|panic| Err(crate::exceptions::panic::into_error(&*panic)))
}

async fn emit<E: Send + Sync + 'static>(event: E) -> Result<bool> {
    match catch(event::dispatch(event)).await {
        Ok(()) => Ok(false),
        Err(error) => {
            Context::expect("scheduler event failure").report(error);
            Ok(true)
        }
    }
}
