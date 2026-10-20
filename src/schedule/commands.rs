use std::panic::AssertUnwindSafe;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use comfy_table::Cell;
use futures_util::FutureExt;
use futures_util::stream::{FuturesUnordered, StreamExt};
use jiff::{Timestamp, Unit, Zoned};
use serde::Serialize;
use tokio::sync::{OnceCell, mpsc, watch};
use tokio::time::Instant;
use tracing::Instrument;

use super::events::{ScheduledTaskFailed, ScheduledTaskFinished, ScheduledTaskSkipped, ScheduledTaskStarting};
use super::{Schedule, Task, TaskResult};
use crate::cache::Lock;
use crate::console::{Command, Commands, Console, Signal, clap};
use crate::container::Inject;
use crate::context::Context;
use crate::event;
use crate::{Application, Result};

pub fn register(commands: &mut Commands) {
    commands.add::<Run>().add::<List>().add::<Work>().add::<ClearCache>();
}

/// Run due scheduled tasks.
#[derive(clap::Parser)]
#[command(name = "schedule:run")]
struct Run;

#[crate::console::command]
impl Run {
    async fn handle(self, app: &Application, schedule: Inject<Schedule>, console: &mut Console) -> Result<u8> {
        let mut stop = trap_stop(&self)?;
        let now = crate::now().timestamp();
        let deadline = Instant::now() + remaining_minute(now);

        let due: Vec<_> = schedule
            .tasks
            .iter()
            .enumerate()
            .filter_map(|(index, task)| task.is_due(now, app.config()).then_some(index))
            .collect();
        if due.is_empty() {
            console.info("No scheduled tasks are ready to run.");
        }

        let (output, mut messages) = mpsc::channel(32);
        let invocation = Invocation {
            app: app.clone(),
            schedule: schedule.clone(),
            elections: schedule.tasks.iter().map(|_| OnceCell::new()).collect(),
            output,
            minute: now,
            captured: console.is_captured(),
        };

        let mut running = FuturesUnordered::new();
        let mut active = vec![false; schedule.tasks.len()];
        let mut repeats = vec![None; schedule.tasks.len()];
        let has_repeats = due.iter().any(|index| schedule.tasks[*index].repeat_seconds.is_some());
        let mut initial = 0;
        let mut repeat_cursor = 0;
        let mut blocking = None;
        let mut failed = false;
        let mut output_error = None;

        loop {
            let now = Instant::now();
            let finished =
                *stop.borrow() || output_error.is_some() || (initial == due.len() && (!has_repeats || now >= deadline));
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
                Ok(()) = stop.changed() => {}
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
                            let message = Progress::Error(format!("Task failed [{}]: {error}", schedule.tasks[index].description));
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
                    if *stop.borrow() { continue; }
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
                    let invocation = invocation.clone();
                    let handle = crate::task::spawn(async move { catch(invocation.attempt(index)).await });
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
        Progress::Info(message) => console.info(message),
        Progress::Error(message) => console.error(message),
    }

    // Stop starting tasks once nothing reads the output...
    Ok(console.ensure_written()?)
}

/// What every attempt in one `schedule:run` invocation shares.
#[derive(Clone)]
struct Invocation {
    app: Application,
    schedule: Inject<Schedule>,
    elections: Arc<[OnceCell<bool>]>,
    output: mpsc::Sender<Progress>,
    minute: Timestamp,
    captured: bool,
}

/// Whether a due attempt may execute, holding its overlap lock when it has one.
enum Admission {
    Skipped,
    Admitted(Option<Lock>),
}

impl Invocation {
    /// Check, claim and execute one attempt in a fresh application scope, returning whether anything failed.
    async fn attempt(self, index: usize) -> Result<bool> {
        let task = &self.schedule.tasks[index];
        let span = tracing::info_span!(target: crate::foundation::logging::SCHEDULE_TARGET, "scheduled_task", task = %task.description, otel.name = %task.description);
        self.app
            .scope(async {
                crate::context::add("scheduled_task", &task.description);
                let overlap = match catch(self.admit(index)).await {
                    Ok(Admission::Admitted(overlap)) => overlap,
                    Ok(Admission::Skipped) => return Ok(emit(ScheduledTaskSkipped { task: task.info() }).await),
                    Err(error) => {
                        let result = TaskResult {
                            task: task.info(),
                            exit_code: None,
                            error: Some(error.to_string()),
                            duration: Duration::ZERO,
                            output: None,
                        };
                        Context::expect("scheduled filter failure").report(error);
                        self.fail(result).await?;
                        return Ok(true);
                    }
                };
                let outcome = catch(async {
                    self.output
                        .send(Progress::Info(format!("Running [{}]", task.description)))
                        .await?;
                    let failed = emit(ScheduledTaskStarting { task: task.info() }).await;
                    Ok((failed, task.execute(&self.app, self.captured).await))
                })
                .await;
                let released = release(overlap).await;
                let (mut failed, mut result) = outcome?;
                if let Err(error) = released {
                    result.error.get_or_insert(error);
                }
                failed |= emit(ScheduledTaskFinished { result: result.clone() }).await;
                if !result.succeeded() {
                    self.fail(result).await?;
                    failed = true;
                }
                Ok(failed)
            })
            .instrument(span)
            .await
    }

    async fn admit(&self, index: usize) -> Result<Admission> {
        let task = &self.schedule.tasks[index];
        let store = self.schedule.cache_store.as_deref();
        if !task.filters_pass(self.minute).await? {
            return Ok(Admission::Skipped);
        }
        let overlap = task.overlap_lock(store)?;

        // Check the overlap lock before the election, so a busy definition doesn't claim the minute...
        if let Some(lock) = &overlap
            && lock.is_locked().await?
        {
            return Ok(Admission::Skipped);
        }

        if task.on_one_runner
            && !*self.elections[index]
                .get_or_try_init(|| task.runner_should_run(self.minute, store))
                .await?
        {
            return Ok(Admission::Skipped);
        }

        if let Some(lock) = &overlap
            && !lock.acquire().await?
        {
            return Ok(Admission::Skipped);
        }
        Ok(Admission::Admitted(overlap))
    }

    /// Print a failed attempt and dispatch its failed event.
    async fn fail(&self, result: TaskResult) -> Result<()> {
        let error = result.error.as_deref().unwrap_or("task failed.");
        self.output
            .send(Progress::Error(format!("Task failed [{}]: {error}", result.task.name)))
            .await?;
        emit(ScheduledTaskFailed { result }).await;
        Ok(())
    }
}

/// Release an attempt's overlap lock, reporting a failure and returning its message.
async fn release(overlap: Option<Lock>) -> Result<(), String> {
    let Some(lock) = overlap else {
        return Ok(());
    };
    catch(lock.release()).await.map(drop).map_err(|error| {
        let message = error.to_string();
        Context::expect("scheduled overlap lock release").report(error);
        message
    })
}

/// List scheduled tasks.
#[derive(clap::Parser)]
#[command(name = "schedule:list")]
struct List {
    /// Print the tasks as JSON.
    #[arg(long)]
    json: bool,
}

#[crate::console::command]
impl List {
    async fn handle(self, schedule: Inject<Schedule>, console: &mut Console) -> Result<()> {
        let now = crate::now().timestamp();
        let mut locked = Vec::with_capacity(schedule.tasks.len());
        for task in &schedule.tasks {
            locked.push(match task.overlap_lock(schedule.cache_store.as_deref())? {
                Some(lock) => lock.is_locked().await?,
                None => false,
            });
        }
        let tasks = schedule.tasks.iter().zip(locked);

        if self.json {
            let tasks = tasks
                .map(|(task, has_mutex)| JsonListing::new(task, now, has_mutex))
                .collect::<Result<Vec<_>>>()?;
            console.line(serde_json::to_string(&tasks)?);
        } else if schedule.tasks.is_empty() {
            console.info("No scheduled tasks found.");
        } else {
            let verbose = console.is_verbose();
            let repeats = schedule.tasks.iter().any(|task| task.repeat_seconds.is_some());
            let mut headers = vec!["Task"];
            if verbose {
                headers.push("Command");
            }
            headers.push("Schedule");
            if repeats {
                headers.push("Repeat");
            }
            headers.push("Next run (UTC)");

            console.listing(
                headers,
                tasks.map(|(task, has_mutex)| {
                    let label = if has_mutex {
                        format!("{} [locked]", task.description)
                    } else {
                        task.description.clone()
                    };
                    let mut row = vec![Cell::new(label)];
                    if verbose {
                        row.push(Cell::new(task.command_line().unwrap_or_default()));
                    }
                    row.push(Cell::new(task.fields.join(" ")));
                    if repeats {
                        row.push(Cell::new(
                            task.repeat_seconds
                                .map_or(String::new(), |seconds| format!("{seconds}s")),
                        ));
                    }
                    row.push(Cell::new(task.next_run(now).map_or_else(
                        || "No occurrence within four years".to_owned(),
                        |next| next.strftime("%Y-%m-%d %H:%M:%S").to_string(),
                    )));
                    row
                }),
            );
        }
        Ok(())
    }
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
    fn new(task: &'a Task, now: Timestamp, has_mutex: bool) -> Result<Self> {
        let next = task.next_run(now).ok_or_else(|| {
            crate::Error::msg(
                500,
                format!(
                    "Scheduled task [{}] has no occurrence within four years.",
                    task.description
                ),
            )
        })?;
        Ok(Self {
            expression: task.fields.join(" "),
            command: task.command_line().unwrap_or_else(|| task.description.clone()),
            description: task.name.as_deref(),
            next_due_date: due_date(&next),
            next_due_date_human: from_now(now, &next)?,
            timezone: "UTC",
            has_mutex,
            repeat_seconds: task.repeat_seconds,
            environments: &task.environments,
            on_one_server: task.on_one_runner,
        })
    }
}

fn due_date(time: &Zoned) -> String {
    time.strftime("%Y-%m-%d %H:%M:%S %:z").to_string()
}

/// Describe a future time in the largest whole calendar unit, such as `3 days from now`.
fn from_now(now: Timestamp, next: &Zoned) -> Result<String> {
    let current = now.to_zoned(jiff::tz::TimeZone::UTC);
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
    Ok(format!("{count} {unit}{plural} from now"))
}

/// Clear scheduled task overlap locks.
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
                console.success(format!("Overlap lock cleared [{}].", task.description));
                cleared = true;
            }
        }
        if !cleared {
            console.info("No scheduled overlap locks were found.");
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
            console.error("The schedule:work command requires the application's binary. Use schedule:run to test scheduled tasks in-process.");
            return Ok(1);
        }
        let mut stop = trap_stop(&self)?;
        console.info("Running the scheduler every minute. Press Ctrl+C to stop.");
        let mut runs = FuturesUnordered::new();
        let timer = tokio::time::sleep(until_next_minute());
        tokio::pin!(timer);
        let mut last_minute = None;
        loop {
            if *stop.borrow() {
                break;
            }
            tokio::select! {
                biased;
                Ok(()) = stop.changed() => break,
                result = runs.next(), if !runs.is_empty() => {
                    if let Some(Err(error)) = result {
                        console.error(format!("Failed to wait for scheduler process: {error}"));
                    }
                }
                () = &mut timer => {
                    let minute = crate::now().timestamp().as_second().div_euclid(60);
                    if last_minute != Some(minute) {
                        let mut child = spawn_run(app, console.is_quiet())?;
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

/// Start `schedule:run` in a fresh process of the application.
fn spawn_run(app: &Application, quiet: bool) -> std::io::Result<tokio::process::Child> {
    let mut command = tokio::process::Command::new(std::env::current_exe()?);
    command
        .arg("schedule:run")
        .arg("--no-interaction")
        .current_dir(&app.config().app.base_path)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    if quiet {
        command.arg("--quiet");
    }

    command.spawn()
}

fn until_next_minute() -> Duration {
    remaining_minute(crate::now().timestamp())
}

fn remaining_minute(now: Timestamp) -> Duration {
    let nanos = now.as_nanosecond().rem_euclid(60_000_000_000);
    Duration::from_nanos((60_000_000_000 - nanos) as u64)
}

/// Trap SIGINT and SIGTERM for this invocation, flagging the returned receiver when either arrives.
fn trap_stop(command: &impl Command) -> std::io::Result<watch::Receiver<bool>> {
    let mut signals = vec![Signal::Interrupt];
    #[cfg(unix)]
    signals.push(Signal::Terminate);

    let (stop, stopping) = watch::channel(false);
    command.trap(signals, move |_| {
        stop.send_replace(true);
    })?;
    Ok(stopping)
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

/// Dispatch a lifecycle event, reporting a listener failure and returning whether one failed.
async fn emit<E: Send + Sync + 'static>(event: E) -> bool {
    let Err(error) = catch(event::dispatch(event)).await else {
        return false;
    };
    Context::expect("scheduler event failure").report(error);
    true
}
