use std::panic::AssertUnwindSafe;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::stream::{FuturesUnordered, StreamExt};
use jiff::{Timestamp, Unit};
use serde::Serialize;
use tokio::process::Command as Process;
use tokio::sync::{Notify, OnceCell, mpsc};
use tokio::time::Instant;

use super::events::{ScheduledTaskFailed, ScheduledTaskFinished, ScheduledTaskSkipped, ScheduledTaskStarting};
use super::{Schedule, Task, TaskInfo, TaskResult};
use crate::console::{Command, Commands, Console, Signal, clap};
use crate::container::Inject;
use crate::context::Context;
use crate::event;
use crate::{Application, Result};

pub(crate) fn register(commands: &mut Commands) {
    commands.add::<Run>().add::<List>().add::<Work>().add::<ClearCache>();
}

/// Execute tasks due in the current minute.
#[derive(clap::Parser)]
#[command(name = "schedule:run")]
struct Run;

#[crate::console::command]
impl Run {
    async fn handle(self, app: &Application, schedule: Inject<Schedule>, console: &mut Console) -> Result<u8> {
        let stopping = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(Notify::new());
        let stop = Arc::clone(&stopping);
        let notify = Arc::clone(&stopped);
        self.trap(stop_signals(), move |_| {
            stop.store(true, Ordering::SeqCst);
            notify.notify_one();
        })?;
        let now = crate::now().timestamp();
        let deadline = Instant::now() + remaining_minute(now);
        let due: Vec<_> = schedule
            .tasks
            .iter()
            .enumerate()
            .filter_map(|(index, task)| task.is_due(now, app.config()).then_some(index))
            .collect();
        let mut failed = false;
        if due.is_empty() {
            console.info("No scheduled tasks are ready to run.")?;
        }
        let captured = console.is_captured();
        let (output, mut messages) = mpsc::channel(32);
        let mut running = FuturesUnordered::new();
        let mut active = vec![false; schedule.tasks.len()];
        let mut repeats = vec![None; schedule.tasks.len()];
        let elections: Vec<_> = schedule.tasks.iter().map(|_| Arc::new(OnceCell::new())).collect();
        let minute = now;
        let has_repeats = due.iter().any(|index| schedule.tasks[*index].repeat_seconds.is_some());
        let mut initial = 0;
        let mut repeat_cursor = 0;
        let mut blocking = None;
        let mut output_error = None;

        loop {
            let now = Instant::now();
            let finished = stopping.load(Ordering::SeqCst)
                || output_error.is_some()
                || (initial == due.len() && (!has_repeats || now >= deadline));
            if finished && running.is_empty() {
                while let Ok(message) = messages.try_recv() {
                    if let Err(error) = write_progress(message, console) {
                        output_error.get_or_insert(error);
                    }
                }
                break;
            }
            let candidate = if finished || blocking.is_some() {
                None
            } else if initial < due.len() {
                Some((initial, due[initial]))
            } else {
                // Resume after the last definition so slow sequential repeats cannot starve later tasks...
                let ready = (0..due.len())
                    .map(|offset| (repeat_cursor + offset) % due.len())
                    .map(|position| (position, due[position]))
                    .find(|(_, index)| repeats[*index].is_some_and(|next| next <= now));
                if ready.is_none() {
                    repeat_cursor = 0;
                }
                ready
            };
            let next = repeats
                .iter()
                .flatten()
                .copied()
                .min()
                .unwrap_or(deadline)
                .min(deadline);
            tokio::select! {
                biased;
                () = stopped.notified() => {}
                Some(message) = messages.recv() => {
                    if let Err(error) = write_progress(message, console) {
                        output_error.get_or_insert(error);
                    }
                }
                Some(completion) = running.next(), if !running.is_empty() => {
                    let (index, result): (usize, Result<bool>) = completion;
                    active[index] = false;
                    if blocking == Some(index) { blocking = None; }
                    match result {
                        Ok(task_failed) => failed |= task_failed,
                        Err(error) => {
                            failed = true;
                            let message = Progress::Error(format!("{}: {error}", schedule.tasks[index].description));
                            Context::expect("scheduled execution failure").report(error);
                            if let Err(error) = write_progress(message, console) {
                                output_error.get_or_insert(error);
                            }
                        }
                    }
                }
                () = std::future::ready(()), if candidate.is_some() => {
                    let (position, index) = candidate.expect("eligible task");
                    let task = &schedule.tasks[index];
                    let checked = Instant::now();
                    if stopping.load(Ordering::SeqCst) { continue; }
                    if initial < due.len() {
                        initial += 1;
                    } else if checked >= deadline {
                        continue;
                    } else {
                        repeat_cursor = (position + 1) % due.len();
                    }
                    // Advance even occupied ticks, without queuing work behind an active execution...
                    repeats[index] = task.repeat_seconds.map(|seconds| checked + Duration::from_secs(u64::from(seconds)));
                    if active[index] { continue; }
                    active[index] = true;
                    if task.sequential { blocking = Some(index); }
                    let app = app.clone();
                    let schedule = schedule.clone();
                    let output = output.clone();
                    let election = Arc::clone(&elections[index]);
                    let handle = crate::task::spawn(async move {
                        catch(run_task(&schedule.tasks[index], &app, captured, &output, &election, minute, schedule.cache_store.as_deref())).await
                    });
                    running.push(async move { (index, handle.await.map_err(crate::Error::from).and_then(|result| result)) });
                }
                () = tokio::time::sleep_until(next), if !finished && blocking.is_none() && initial == due.len() => {}
            }
        }
        if let Some(error) = output_error {
            return Err(error);
        }
        Ok(u8::from(failed))
    }
}

enum Progress {
    Info(String),
    Error(String),
}

fn write_progress(message: Progress, console: &mut Console) -> Result<()> {
    match message {
        Progress::Info(message) => console.info(message)?,
        Progress::Error(message) => console.error(message)?,
    }
    Ok(())
}

async fn run_task(
    task: &Task,
    app: &Application,
    captured: bool,
    output: &mpsc::Sender<Progress>,
    election: &OnceCell<bool>,
    minute: Timestamp,
    cache_store: Option<&str>,
) -> Result<bool> {
    app.scope(async {
        crate::context::add("scheduled_task", &task.description);
        let mut overlap = None;
        match catch(async {
            if !task.filters_pass(minute).await? {
                return Ok(false);
            }
            let lock = task.overlap_lock(cache_store)?;
            if let Some(lock) = &lock
                && lock.is_locked().await?
            {
                return Ok(false);
            }
            if task.on_one_runner {
                // Reuse the minute's election for repeats, including a losing decision...
                if !*election
                    .get_or_try_init(|| task.runner_should_run(minute, cache_store))
                    .await?
                {
                    return Ok(false);
                }
            }
            if let Some(lock) = lock {
                // The earlier check avoids claiming a busy minute; acquisition closes the race...
                if !lock.acquire().await? {
                    return Ok(false);
                }
                overlap = Some(lock);
            }
            Ok(true)
        })
        .await
        {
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
                output
                    .send(Progress::Error(format!(
                        "{}: {}",
                        task.description,
                        result.error.as_deref().unwrap_or_default()
                    )))
                    .await?;
                emit(ScheduledTaskFailed { result }).await?;
                return Ok(true);
            }
            Ok(true) => {}
        }
        let outcome = catch(async {
            output
                .send(Progress::Info(format!("Running [{}]", task.description)))
                .await?;
            let failed = emit(ScheduledTaskStarting { task: task.info() }).await?;
            Ok((failed, task.execute(app, captured).await))
        })
        .await;
        let release_error = match catch(async {
            if let Some(lock) = overlap {
                lock.release().await?;
            }
            Ok(())
        })
        .await
        {
            Ok(()) => None,
            Err(error) => {
                let message = error.to_string();
                Context::expect("scheduled overlap lock release").report(error);
                Some(message)
            }
        };
        let (mut failed, mut result) = outcome?;
        if let Some(error) = release_error {
            result.error.get_or_insert(error);
        }
        failed |= emit(ScheduledTaskFinished { result: result.clone() }).await?;
        if !result.succeeded() {
            failed = true;
            output
                .send(Progress::Error(format!(
                    "{}: {}",
                    task.description,
                    result.error.as_deref().unwrap_or("task failed")
                )))
                .await?;
            emit(ScheduledTaskFailed { result }).await?;
        }
        Ok(failed)
    })
    .await
}

/// List scheduled tasks and their next calendar occurrence.
#[derive(clap::Parser)]
#[command(name = "schedule:list")]
struct List {
    /// Print definitions as JSON.
    #[arg(long)]
    json: bool,
}

struct Listing {
    task: TaskInfo,
    next_run: Option<String>,
    repeat_seconds: Option<u8>,
    has_mutex: bool,
}

#[derive(Serialize)]
struct JsonListing<'a> {
    expression: String,
    command: String,
    description: Option<&'a str>,
    next_due_date: String,
    next_due_date_human: String,
    timezone: &'static str,
    has_mutex: bool,
    repeat_seconds: Option<u8>,
    environments: &'a [String],
    on_one_server: bool,
}

impl<'a> JsonListing<'a> {
    fn new(task: &'a super::Task, now: Timestamp) -> Result<Self> {
        let next = task.next_run(now).ok_or_else(|| {
            crate::Error::msg(
                500,
                format!(
                    "Scheduled task `{}` has no occurrence within four years",
                    task.description
                ),
            )
        })?;
        let current = now.to_zoned(jiff::tz::TimeZone::UTC);
        // Whole months require reaching the same day and time, without month-end clamping...
        let months = (i64::from(next.year()) - i64::from(current.year())) * 12 + i64::from(next.month())
            - i64::from(current.month())
            - i64::from((next.day(), next.time()) < (current.day(), current.time()));
        let seconds = now.until((Unit::Second, next.timestamp()))?.get_seconds();
        let (count, unit) = [
            (months / 12, "year"),
            (months, "month"),
            (seconds / (7 * 86_400), "week"),
            (seconds / 86_400, "day"),
            (seconds / 3_600, "hour"),
            (seconds / 60, "minute"),
            (seconds, "second"),
        ]
        .into_iter()
        .find(|(count, _)| *count > 0)
        .unwrap_or((0, "second"));
        let plural = if count == 1 { "" } else { "s" };
        Ok(Self {
            expression: task.fields.join(" "),
            command: task.command_for_display(),
            description: task.name.as_deref(),
            next_due_date: next.strftime("%Y-%m-%d %H:%M:%S %:z").to_string(),
            next_due_date_human: format!("{count} {unit}{plural} from now"),
            timezone: "UTC",
            has_mutex: false,
            repeat_seconds: task.repeat_seconds,
            environments: &task.environments,
            on_one_server: task.on_one_runner,
        })
    }
}

#[crate::console::command]
impl List {
    async fn handle(self, schedule: Inject<Schedule>, console: &mut Console) -> Result<()> {
        let now = crate::now().timestamp();
        if self.json {
            let mut tasks = Vec::with_capacity(schedule.tasks.len());
            for task in &schedule.tasks {
                let mut listing = JsonListing::new(task, now)?;
                if let Some(lock) = task.overlap_lock(schedule.cache_store.as_deref())? {
                    listing.has_mutex = lock.is_locked().await?;
                }
                tasks.push(listing);
            }
            console.line(serde_json::to_string(&tasks)?)?;
            return Ok(());
        }
        let mut tasks = Vec::with_capacity(schedule.tasks.len());
        for task in &schedule.tasks {
            let has_mutex = match task.overlap_lock(schedule.cache_store.as_deref())? {
                Some(lock) => lock.is_locked().await?,
                None => false,
            };
            tasks.push(Listing {
                task: task.info(),
                next_run: task.next_run(now).map(|time| time.to_string()),
                repeat_seconds: task.repeat_seconds,
                has_mutex,
            });
        }
        if tasks.is_empty() {
            console.info("Your application has no scheduled tasks.")?;
        } else {
            console.table(
                [
                    "Task",
                    "Command",
                    "Expression",
                    "Repeat",
                    "Timezone",
                    "Mutex",
                    "Next Run",
                ],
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
                        task.repeat_seconds
                            .map_or(String::new(), |seconds| format!("{seconds}s")),
                        task.task.timezone.clone(),
                        if task.has_mutex {
                            "Locked".to_owned()
                        } else {
                            String::new()
                        },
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

/// Clear overlap locks for the currently registered schedule, without touching other cache keys.
#[derive(clap::Parser)]
#[command(name = "schedule:clear-cache")]
struct ClearCache;

#[crate::console::command]
impl ClearCache {
    async fn handle(self, schedule: Inject<Schedule>, console: &mut Console) -> Result<()> {
        let mut cleared = false;
        for task in &schedule.tasks {
            if let Some(lock) = task.overlap_lock(schedule.cache_store.as_deref())?
                && lock.is_locked().await?
            {
                lock.force_release().await?;
                console.info(format!("Cleared overlap lock for [{}]", task.description))?;
                cleared = true;
            }
        }
        if !cleared {
            console.info("No scheduled overlap locks were found.")?;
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
    remaining_minute(crate::now().timestamp())
}

fn remaining_minute(now: Timestamp) -> Duration {
    let nanos = now.as_nanosecond().rem_euclid(60_000_000_000);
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
