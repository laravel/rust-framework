//! Lifecycle events dispatched as scheduled tasks start, finish, fail or are skipped.
//!
//! ```
//! use laravel::Application;
//! use laravel::event::Event;
//! use laravel::schedule::events::ScheduledTaskFailed;
//!
//! Application::configure().with_events(|events, _| {
//!     events.listen(|event: Event<ScheduledTaskFailed>| async move {
//!         tracing::error!(task = %event.result.task.name, error = ?event.result.error, "Scheduled task failed");
//!     });
//! });
//! ```

use super::{TaskInfo, TaskResult};

/// Dispatched immediately before a task's before hooks and execution.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ScheduledTaskStarting {
    /// The task about to execute.
    pub task: TaskInfo,
}

/// Dispatched after task execution and completion hooks, including unsuccessful tasks.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ScheduledTaskFinished {
    /// The task's completion information.
    pub result: TaskResult,
}

/// Dispatched when an otherwise due task is filtered, loses an election or has an occupied overlap lock.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ScheduledTaskSkipped {
    /// The task that was skipped.
    pub task: TaskInfo,
}

/// Dispatched when task execution, a filter, a cache lock operation or a hook fails.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ScheduledTaskFailed {
    /// The task's completion information, including the failure.
    pub result: TaskResult,
}
