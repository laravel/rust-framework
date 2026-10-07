//! The `schedule:run`, `schedule:work` and `schedule:list` commands.

use tokio::sync::{mpsc, watch};

use super::runner::{self, minute_of};
use crate::Application;
use crate::console::{Command, Console, Signal, clap};

/// Run the scheduled tasks that are due this minute.
#[derive(clap::Parser)]
#[command(name = "schedule:run")]
pub(super) struct ScheduleRun;

#[crate::console::command]
impl ScheduleRun {
    async fn handle(self, app: &Application, console: &mut Console) -> crate::Result<()> {
        let (sender, mut reports) = mpsc::unbounded_channel();
        let mut running = std::pin::pin!(runner::run_due(app.clone(), minute_of(&crate::now()), sender));
        let mut started = false;
        loop {
            tokio::select! {
                () = &mut running => break,
                Some(report) = reports.recv() => started |= report.write(console)?,
            }
        }
        while let Ok(report) = reports.try_recv() {
            started |= report.write(console)?;
        }
        if !started {
            console.info("No scheduled tasks are due.")?;
        }
        Ok(())
    }
}

/// Run scheduled tasks each minute, until stopped.
#[derive(clap::Parser)]
#[command(name = "schedule:work")]
pub(super) struct ScheduleWork;

#[crate::console::command]
impl ScheduleWork {
    async fn handle(self, app: &Application, console: &mut Console) -> crate::Result<()> {
        // The first signal stops gracefully; a second stops at once.
        let (sent, received) = watch::channel(0u32);
        #[cfg(unix)]
        let signals = [Signal::Interrupt, Signal::Terminate];
        #[cfg(not(unix))]
        let signals = [Signal::Interrupt];
        self.trap(signals, move |_| {
            sent.send_modify(|count| *count += 1);
        })?;

        console.info("Running scheduled tasks every minute. Press Ctrl+C to stop.")?;
        let signaled = |times: u32| {
            let mut received = received.clone();
            async move {
                let _ = received.wait_for(|count| *count >= times).await;
            }
        };
        let grace = app.config().server.shutdown_timeout;
        runner::work(app, console, signaled(1), signaled(2), grace, runner::sleep_until).await?;
        Ok(())
    }
}

/// List the scheduled tasks and when they're next due.
#[derive(clap::Parser)]
#[command(name = "schedule:list")]
pub(super) struct ScheduleList;

#[crate::console::command]
impl ScheduleList {
    async fn handle(self, app: &Application, console: &mut Console) -> crate::Result<()> {
        let tasks = app.schedule().tasks();
        if tasks.is_empty() {
            console.info("No scheduled tasks have been defined.")?;
            return Ok(());
        }

        let now = crate::now();
        let application_zone = app.config().app.timezone.name();
        let rows = tasks.iter().map(|task| {
            let mut expression = task.get_expression().to_owned();
            if task.get_timezone() != application_zone {
                expression = format!("{expression} ({})", task.get_timezone());
            }
            let mut name = task.get_name();
            if let Some(description) = task.get_description() {
                name = format!("{name}\n{description}");
            }
            let next = match task.next_due(&now) {
                Some(next) => {
                    let local = next.with_time_zone(now.time_zone().clone());
                    format!("{} ({})", local.strftime("%Y-%m-%d %H:%M %Z"), relative(&now, &local))
                }
                None if task.runs_in_environment() => "Never".to_owned(),
                None => format!("Not in the `{}` environment", app.config().app.env.as_str()),
            };
            [expression, name, next]
        });
        console.table(["Expression", "Task", "Next Due"], rows)?;
        Ok(())
    }
}

/// How long until a time, in its largest whole unit, such as `in 5 minutes`.
fn relative(now: &crate::time::Zoned, then: &crate::time::Zoned) -> String {
    let seconds = then.timestamp().as_second() - now.timestamp().as_second();
    let (count, unit) = match seconds {
        ..60 => (seconds.max(0), "second"),
        60..3_600 => (seconds / 60, "minute"),
        3_600..86_400 => (seconds / 3_600, "hour"),
        _ => (seconds / 86_400, "day"),
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("in {count} {unit}{plural}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_times_use_the_largest_whole_unit() {
        let now: crate::time::Zoned = "2026-10-07T12:00:00+00:00[UTC]".parse().unwrap();
        let at = |text: &str| text.parse::<crate::time::Zoned>().unwrap();
        assert_eq!(relative(&now, &at("2026-10-07T12:00:30+00:00[UTC]")), "in 30 seconds");
        assert_eq!(relative(&now, &at("2026-10-07T12:01:00+00:00[UTC]")), "in 1 minute");
        assert_eq!(relative(&now, &at("2026-10-07T14:59:00+00:00[UTC]")), "in 2 hours");
        assert_eq!(relative(&now, &at("2026-10-09T12:00:00+00:00[UTC]")), "in 2 days");
    }
}
