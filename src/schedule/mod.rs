//! Concurrent task scheduling, with calendar frequencies and sub-minute repeats.
//!
//! Define tasks with [`ApplicationBuilder::with_schedule`](crate::foundation::ApplicationBuilder::with_schedule)
//! or [`Registrar::schedule`](crate::container::Registrar::schedule). Run the
//! application's `schedule:run` command every minute in production, or use
//! `schedule:work` locally. Tasks run concurrently unless marked [`Task::sequential`].
//! Every admitted task is awaited; missed minutes are not replayed.
//! Due sub-minute tasks keep the runner alive for the remainder of that minute.
//!
//! ```
//! use laravel::Application;
//! Application::configure().with_schedule(|schedule, _| {
//!     schedule.call(|| async {}).name("prune").daily_at("02:00");
//!     schedule.command("inspire").hourly();
//! });
//! ```

mod callback;
pub(crate) mod commands;
mod expression;
mod frequencies;
mod task;

pub use callback::{Callback, CallbackResult, FilterResult};
pub use task::Task;

use std::any::type_name;
use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde::Serialize;

use crate::Result;
use crate::console::Commands;
use crate::event::Event;

type Call = Box<dyn Fn() -> BoxFuture<'static, Result<()>> + Send + Sync>;
type Filter = Box<dyn Fn() -> BoxFuture<'static, Result<bool>> + Send + Sync>;
type Hook = Box<dyn Fn(Event<TaskResult>) -> BoxFuture<'static, Result<()>> + Send + Sync>;

enum Action {
    Call(Call),
    Command(String),
    Exec(OsString),
    Shell(String),
}

/// Tasks registered by providers and the application, in admission order.
///
/// Registration appends tasks, including repeated commands with different options.
/// Each task defaults to every minute and concurrent execution. All schedules use UTC.
#[derive(Default)]
pub struct Schedule {
    pub(super) tasks: Vec<Task>,
    pub(super) cache_store: Option<String>,
}

impl Schedule {
    /// Choose the cache store used for scheduler locks and elections. Defaults to the application's default store.
    /// All scheduler hosts must use the same shared store and cache prefix.
    ///
    /// ```
    /// laravel::Application::configure().with_schedule(|schedule, _| {
    ///     schedule.use_cache("database");
    ///     schedule.call(|| async {}).name("heartbeat").on_one_runner();
    /// });
    /// ```
    pub fn use_cache(&mut self, store: impl Into<String>) -> &mut Self {
        self.cache_store = Some(store.into());
        self
    }

    /// Schedule a reusable async callback, optionally taking `Inject<T>` services.
    /// Return `()` or `laravel::Result<()>`.
    ///
    /// ```
    /// laravel::Application::configure().with_schedule(|schedule, _| {
    ///     schedule.call(|| async { tracing::info!("heartbeat"); }).every_five_minutes();
    /// });
    /// ```
    pub fn call<H, Args>(&mut self, callback: H) -> &mut Task
    where
        H: Callback<Args>,
        H::Output: CallbackResult,
    {
        let callback = Arc::new(callback);
        self.push(
            type_name::<H>().to_owned(),
            Action::Call(Box::new(move || {
                let callback = Arc::clone(&callback);
                Box::pin(async move { callback.call().await?.into_result() })
            })),
        )
    }

    /// Schedule a registered application command in a fresh application process.
    /// Supply its arguments separately with [`Task::args`].
    ///
    /// ```
    /// laravel::Application::configure().with_schedule(|schedule, _| {
    ///     schedule.command("emails:send").args(["Taylor", "--force"]).daily();
    /// });
    /// ```
    pub fn command(&mut self, name: impl Into<String>) -> &mut Task {
        let name = name.into();
        self.push(name.clone(), Action::Command(name))
    }

    /// Schedule an external program without shell expansion or interpolation.
    ///
    /// ```
    /// laravel::Application::configure().with_schedule(|schedule, _| {
    ///     schedule.exec("node").args(["scripts/report.js"]).hourly();
    /// });
    /// ```
    pub fn exec(&mut self, program: impl Into<OsString>) -> &mut Task {
        let program = program.into();
        self.push(program.to_string_lossy().into_owned(), Action::Exec(program))
    }

    /// Schedule a shell command using `sh -c` on Unix or `cmd /C` on Windows.
    /// Only pass trusted application code, never unescaped user input.
    ///
    /// ```
    /// laravel::Application::configure().with_schedule(|schedule, _| {
    ///     schedule.shell("node scripts/report.js > storage/report.txt").daily();
    /// });
    /// ```
    pub fn shell(&mut self, command: impl Into<String>) -> &mut Task {
        let command = command.into();
        self.push(command.clone(), Action::Shell(command))
    }

    fn push(&mut self, description: String, action: Action) -> &mut Task {
        self.tasks.push(Task::new(description, action));
        self.tasks.last_mut().expect("the task was just registered")
    }

    pub(crate) fn validate(&mut self, commands: &Commands) -> Result<(), String> {
        for task in &mut self.tasks {
            task.validate(commands)
                .map_err(|error| format!("Scheduled task `{}`: {error}", task.description))?;
        }
        Ok(())
    }
}

impl fmt::Debug for Schedule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.tasks.iter().map(|task| &task.description))
            .finish()
    }
}

/// A scheduled task's definition, included in lifecycle events.
#[derive(Clone, Debug, Serialize)]
pub struct TaskInfo {
    /// The explicit name, or the callback/command description.
    pub name: String,
    /// The application command, external program or shell script; absent for callbacks.
    pub command: Option<String>,
    /// Process arguments for display. Non-UTF-8 arguments use lossily decoded text here only.
    pub arguments: Vec<String>,
    /// The five-field cron expression.
    pub expression: String,
    /// The timezone used for calendar matching, always `UTC`.
    pub timezone: String,
}

/// Completion information supplied to after, success and failure hooks.
///
/// Hook handlers take `Event<TaskResult>`, followed by optional `Inject<T>` services.
#[derive(Clone, Debug)]
pub struct TaskResult {
    /// The task that ran.
    pub task: TaskInfo,
    /// The process status, or zero for a successful callback. Signals have no numeric status.
    pub exit_code: Option<i32>,
    /// The execution or completion-hook error, if one occurred.
    pub error: Option<String>,
    /// The time spent in before hooks and task execution, excluding completion hooks.
    pub duration: Duration,
    /// The output file, resolved against the application base path.
    pub output: Option<PathBuf>,
}

impl TaskResult {
    /// Whether this result is successful. Hook inputs describe execution; finished
    /// events also include completion-hook failures.
    pub fn succeeded(&self) -> bool {
        self.error.is_none() && self.exit_code == Some(0)
    }
}

/// Dispatched immediately before a task's before hooks and execution.
#[derive(Clone, Debug)]
pub struct ScheduledTaskStarting {
    /// The task about to execute.
    pub task: TaskInfo,
}

/// Dispatched after task execution and completion hooks, including unsuccessful tasks.
#[derive(Clone, Debug)]
pub struct ScheduledTaskFinished {
    /// The task's completion information.
    pub result: TaskResult,
}

/// Dispatched when an otherwise due task is filtered, loses an election or has an occupied overlap lock.
#[derive(Clone, Debug)]
pub struct ScheduledTaskSkipped {
    /// The task that was skipped.
    pub task: TaskInfo,
}

/// Dispatched when task execution, a filter, a cache lock operation or a hook fails.
#[derive(Clone, Debug)]
pub struct ScheduledTaskFailed {
    /// The task's completion information, including the failure.
    pub result: TaskResult,
}
