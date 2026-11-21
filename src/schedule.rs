//! Define your recurring tasks, such as a nightly report or an hourly cleanup, in Rust instead
//! of one cron entry per task.
//!
//! A [`Schedule`] holds the tasks: callbacks, application commands, programs, and shell
//! commands. Each [`Task`] sets its frequency, constraints, overlap and single-runner locks,
//! output, and hooks. The
//! [scheduling guide](https://github.com/laravel/rust-framework/blob/1.x/docs/scheduling.md)
//! walks through each of these.
//!
//! Define tasks in a [`#[schedule::tasks]`](macro@tasks) function,
//! [`ApplicationBuilder::with_schedule`](crate::foundation::ApplicationBuilder::with_schedule),
//! or [`Registrar::schedule`](crate::container::Registrar::schedule). Run the application's
//! `schedule:run` command every minute in production, or `schedule:work` locally. Tasks run
//! concurrently unless marked [`Task::sequential`]. `schedule:run` waits for every task it
//! starts, and doesn't make up missed minutes. A due sub-minute task keeps it running for the
//! rest of that minute.
//!
//! ```
//! use laravel::Application;
//! Application::configure().with_schedule(|schedule, _| {
//!     schedule.call(|| async {}).name("prune").daily_at("02:00");
//!     schedule.command("inspire").hourly();
//! });
//! ```
//!
//! `schedule:run` starts every task due in the current UTC minute, whatever second it starts in.
//! Running it twice in one minute runs its tasks twice, unless they use [`Task::on_one_runner`].
//! When a task fails, by returning an error, exiting with a nonzero status, or panicking, the
//! scheduler reports the failure and still runs the other tasks. If any task, constraint, hook, or
//! event listener fails, `schedule:run` exits with status `1`. On `SIGINT` or `SIGTERM`, it stops
//! starting tasks and repeats, and waits for the running ones.
//!
//! A sub-minute task's repeats count from when `schedule:run` started, so starting at `12:00:23`
//! runs an `every_ten_seconds` task right away, then around `:33`, `:43`, and `:53`. Each repeat
//! checks the task's constraints again. A repeat that comes due while the previous run is still
//! going is skipped, not queued, and no repeat starts after the minute ends.
//!
//! `schedule:list --json` lists each task's `expression`, `command`, `description`,
//! `next_due_date`, `next_due_date_human`, `timezone`, `has_mutex`, `repeat_seconds`,
//! `environments`, and `on_one_server`. `command` shows an application command with an `app`
//! prefix, and a callback by its path. `has_mutex` says whether the task's overlap lock is held.
//! A task with no occurrence in the next four years makes `--json` fail.

#[doc(hidden)]
pub use laravel_schedule::schedule::__Registration;
pub(crate) use laravel_schedule::schedule::*;
#[doc(inline)]
pub use laravel_schedule::schedule::{FilterResult, Schedule, Task, TaskInfo, TaskResult, events, tasks};
