use std::sync::Arc;
use std::time::Duration;

use futures_util::stream::{FuturesUnordered, StreamExt};
use jiff::Timestamp;
use tokio::sync::OnceCell;
use tracing::Instrument;

use super::events::{ScheduledTaskFailed, ScheduledTaskFinished, ScheduledTaskSkipped, ScheduledTaskStarting};
use super::{Schedule, TaskResult};
use crate::Result;
use crate::cache::Lock;
use crate::console::Invoke;
use crate::container::Inject;
use crate::context::{Context, Internals};
use crate::errors::panic;
use crate::event;
use crate::foundation::telemetry::untraced;

/// Run the registered callback and job tasks due at `scheduled_at` inside the current application.
///
/// This is a single scheduler tick for an external trigger. It uses the same filters, locks,
/// hooks and events as the console scheduler. Process tasks and sub-minute repeats require the
/// console runner.
///
/// # Errors
///
/// Returns an error if a due task is unsupported, or if a task, filter, hook or listener fails.
pub async fn run_due_at(scheduled_at: Timestamp) -> Result<()> {
    let context = Context::current().ok_or_else(|| crate::error::fail("scheduler tick needs an application scope"))?;
    let schedule = crate::resolve::<Schedule>().await?;
    let due = schedule
        .tasks
        .iter()
        .enumerate()
        .filter(|(_, task)| task.is_due(scheduled_at, context.config()))
        .collect::<Vec<_>>();
    if let Some((_, task)) = due.iter().find(|(_, task)| !task.supports_tick()) {
        return Err(crate::error::fail(format!(
            "scheduled task `{}` needs the console scheduler",
            task.description
        )));
    }

    let invocation = Invocation::new(schedule.clone(), context, scheduled_at, None, false);
    let mut running = FuturesUnordered::new();
    let mut failed = false;
    for (index, task) in due {
        let invocation = invocation.clone();
        running.push(async move { (index, panic::catch(invocation.attempt(index)).await) });
        if task.blocking {
            while let Some((completed, result)) = running.next().await {
                failed |= tick_failed(result);
                if completed == index {
                    break;
                }
            }
        }
    }
    while let Some((_, result)) = running.next().await {
        failed |= tick_failed(result);
    }

    if failed {
        return Err(crate::error::fail("one or more scheduled tasks failed"));
    }
    Ok(())
}

fn tick_failed(result: Result<(Option<Progress>, bool)>) -> bool {
    match result {
        Ok((_, failed)) => failed,
        Err(error) => {
            Context::expect("scheduled execution failure").report_rendered(&error);
            true
        }
    }
}

pub(super) enum Progress {
    Finished {
        name: String,
        duration: Duration,
    },
    Failed {
        name: String,
        duration: Option<Duration>,
        error: Option<String>,
    },
}

#[derive(Clone)]
pub(super) struct Invocation {
    /// Runs a task's command in the application.
    invoke: Option<Invoke>,
    /// The command's context, whose application each task gets a context of.
    context: Context,
    schedule: Inject<Schedule>,
    elections: Arc<[OnceCell<bool>]>,
    minute: Timestamp,
    captured: bool,
}

enum Admission {
    Skipped,
    Admitted(Option<Lock>),
}

impl Invocation {
    pub(super) fn new(
        schedule: Inject<Schedule>,
        context: Context,
        minute: Timestamp,
        invoke: Option<Invoke>,
        captured: bool,
    ) -> Self {
        let elections = schedule.tasks.iter().map(|_| OnceCell::new()).collect();
        Self {
            invoke,
            context,
            schedule,
            elections,
            minute,
            captured,
        }
    }

    /// Run one task, returning its progress line and whether the task or a listener failed.
    pub(super) async fn attempt(self, index: usize) -> Result<(Option<Progress>, bool)> {
        let task = &self.schedule.tasks[index];
        let task_span = || {
            tracing::info_span!(
                target: crate::foundation::telemetry::SCHEDULE_TARGET,
                "scheduled_task",
                task = %task.description,
                otel.name = %task.description,
                otel.status_code = tracing::field::Empty,
            )
        };

        self.context
            .of_application()
            .scope(async {
                let overlap = match panic::catch(self.admit(index)).await {
                    Ok(Admission::Admitted(overlap)) => overlap,
                    Ok(Admission::Skipped) => {
                        return Ok((None, emit(ScheduledTaskSkipped { task: task.info() }).await));
                    }
                    Err(error) => {
                        let span = task_span();
                        crate::foundation::telemetry::fail(&span, &error);
                        let result = TaskResult {
                            task: task.info(),
                            exit_code: None,
                            error: Some(error.clone()),
                            duration: crate::time::ExactDuration::default(),
                            output: None,
                        };
                        return async {
                            Context::expect("scheduled filter failure").report_rendered(&error);
                            Ok((Some(fail(result).await), true))
                        }
                        .instrument(span)
                        .await;
                    }
                };

                async {
                    let span = tracing::Span::current();
                    let outcome = panic::catch(async {
                        let failed = emit(ScheduledTaskStarting { task: task.info() }).await;
                        Ok((failed, task.execute(self.invoke.as_ref(), self.captured).await))
                    })
                    .await;
                    let released = release(overlap).instrument(untraced()).await;
                    let (mut failed, mut result) =
                        outcome.inspect_err(|error| crate::foundation::telemetry::fail(&span, error))?;
                    if let Err(error) = released {
                        result.error.get_or_insert(error);
                    }
                    failed |= emit(ScheduledTaskFinished { result: result.clone() }).await;
                    if let Some(error) = &result.error {
                        crate::foundation::telemetry::fail(&span, error);
                        return Ok((Some(fail(result).await), true));
                    }
                    if failed {
                        // A failed listener has no reason of its own...
                        crate::foundation::telemetry::fail(
                            &span,
                            &crate::foundation::telemetry::Summary::new("_OTHER", "a listener of the task failed"),
                        );
                    }

                    let progress = Progress::Finished {
                        name: result.task.name.clone(),
                        duration: result.duration.into(),
                    };
                    Ok((Some(progress), failed))
                }
                .instrument(task_span())
                .await
            })
            .await
    }

    async fn admit(&self, index: usize) -> Result<Admission> {
        let task = &self.schedule.tasks[index];
        let store = self.schedule.cache_store.as_deref();
        if !task.filters_pass(self.minute).await? {
            return Ok(Admission::Skipped);
        }
        let overlap = task.overlap_lock(store)?;

        // The scheduler's own locks and claims aren't the application's work, unlike its filters...
        if let Some(lock) = &overlap
            && lock.is_locked().instrument(untraced()).await?
        {
            return Ok(Admission::Skipped);
        }

        if task.on_one_runner
            && !*self.elections[index]
                .get_or_try_init(|| task.runner_should_run(self.minute, store).instrument(untraced()))
                .await?
        {
            return Ok(Admission::Skipped);
        }

        if let Some(lock) = &overlap
            && !lock.acquire().instrument(untraced()).await?
        {
            return Ok(Admission::Skipped);
        }
        Ok(Admission::Admitted(overlap))
    }
}

async fn fail(result: TaskResult) -> Progress {
    let progress = Progress::Failed {
        name: result.task.name.clone(),
        duration: Some(result.duration.into()),
        error: result.error.as_ref().map(ToString::to_string),
    };
    emit(ScheduledTaskFailed { result }).await;
    progress
}

async fn release(overlap: Option<Lock>) -> Result<()> {
    let Some(lock) = overlap else {
        return Ok(());
    };
    panic::catch(lock.release()).await.map(drop).inspect_err(|error| {
        Context::expect("scheduled overlap lock release").report(error.clone());
    })
}

async fn emit<E: Send + Sync + 'static>(event: E) -> bool {
    let Err(error) = panic::catch(event::dispatch(event)).await else {
        return false;
    };
    Context::expect("scheduler event failure").report(error);
    true
}
