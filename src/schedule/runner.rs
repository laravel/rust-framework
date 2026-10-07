//! Running the tasks due in a minute, once, or every minute as a worker.

use std::io;
use std::panic::AssertUnwindSafe;
use std::time::{Duration, Instant, SystemTime};

use futures_util::FutureExt;
use jiff::{SignedDuration, Timestamp, Zoned};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tracing::Instrument;

use super::cron::floor_to_minute;
use crate::Application;
use crate::console::Console;
use crate::context::Context;

/// What happened to a task, for the console.
#[derive(Debug)]
pub(super) enum Report {
    Started {
        name: String,
        at: Zoned,
        background: bool,
    },
    Finished {
        name: String,
        elapsed: Duration,
    },
    Failed {
        name: String,
        elapsed: Duration,
        error: String,
    },
    StillRunning {
        name: String,
    },
    Skipped {
        name: String,
    },
}

pub(super) type Reports = mpsc::UnboundedSender<Report>;

impl Report {
    /// Write the report, returning whether a task started.
    pub(super) fn write(self, console: &mut Console) -> io::Result<bool> {
        match self {
            Self::Started { name, at, background } => {
                let background = if background { " in the background" } else { "" };
                console.step(format!(
                    "{} Running [{name}]{background}",
                    at.strftime("%Y-%m-%d %H:%M:%S")
                ))?;
                return Ok(true);
            }
            Self::Finished { name, elapsed } => {
                console.success(format!("[{name}] finished in {}", seconds(elapsed)))?
            }
            Self::Failed { name, elapsed, error } => {
                console.error(format!("[{name}] failed after {}: {error}", seconds(elapsed)))?;
            }
            Self::StillRunning { name } => console.warn(format!("Skipping [{name}]: it's still running"))?,
            Self::Skipped { name } => console.verbose(format!("Skipping [{name}]: its conditions weren't met"))?,
        }
        Ok(false)
    }
}

fn seconds(elapsed: Duration) -> String {
    format!("{:.2}s", elapsed.as_secs_f64())
}

/// The minute an instant is in, in the application's time zone.
pub(super) fn minute_of(now: &Zoned) -> Zoned {
    floor_to_minute(now.timestamp()).to_zoned(now.time_zone().clone())
}

/// Run the tasks due in a minute, in the order they were scheduled: each
/// after the one before finishes, unless it runs in the background. Once
/// stopping begins, no more start. Returns once every task has finished.
pub(super) async fn run_due(app: Application, minute: Zoned, reports: Reports) {
    let mut background = JoinSet::new();
    for (index, task) in app.schedule().tasks().iter().enumerate() {
        if app.shared().shutdown.is_stopping() {
            break;
        }
        if !task.is_due(&minute) {
            continue;
        }
        let attempt = attempt(app.clone(), index, minute.clone(), reports.clone());
        if task.runs_in_background() {
            background.spawn(attempt);
        } else {
            attempt.await;
        }
    }
    while background.join_next().await.is_some() {}
}

/// Run one task in an application context of its own, reporting failures
/// and panics rather than letting them reach other tasks.
async fn attempt(app: Application, index: usize, minute: Zoned, reports: Reports) {
    let task = &app.schedule().tasks()[index];
    let name = task.get_name();
    let context = Context::new(std::sync::Arc::clone(app.shared()), None);
    let span = tracing::info_span!(target: "laravel::schedule", "task", name = %name);
    let report = |report| {
        let _ = reports.send(report);
    };

    context
        .clone()
        .scope(async {
            let started = Instant::now();
            let passes = std::panic::catch_unwind(AssertUnwindSafe(|| task.passes_conditions()))
                .map_err(|panic| crate::exceptions::panic::into_error(&*panic));
            match passes {
                Ok(true) => {}
                Ok(false) => return report(Report::Skipped { name }),
                Err(error) => {
                    report(Report::Failed {
                        name,
                        elapsed: started.elapsed(),
                        error: error.to_string(),
                    });
                    return context.report(error);
                }
            }
            let Some(_claim) = task.claim() else {
                return report(Report::StillRunning { name });
            };

            report(Report::Started {
                name: name.clone(),
                at: minute,
                background: task.runs_in_background(),
            });
            let result = AssertUnwindSafe(task.run(&app))
                .catch_unwind()
                .await
                .unwrap_or_else(|panic| Err(crate::exceptions::panic::into_error(&*panic)));
            let elapsed = started.elapsed();
            match result {
                Ok(()) => report(Report::Finished { name, elapsed }),
                Err(error) => {
                    report(Report::Failed {
                        name,
                        elapsed,
                        error: error.to_string(),
                    });
                    context.report(error);
                }
            }
        })
        .instrument(span)
        .await;
}

/// Run the due tasks each minute until stopped, then give running tasks
/// until the grace period is over to finish, or until `force` resolves, as
/// at a second signal.
///
/// Each minute's tasks run in a task of their own, so a long task doesn't
/// hold up the next minute. Waking is computed from the clock each time,
/// so it doesn't drift; `sleep_until` waits for an instant, which tests
/// replace to move the application's clock instead.
pub(super) async fn work<S, F>(
    app: &Application,
    console: &mut Console,
    stop: impl Future<Output = ()>,
    force: impl Future<Output = ()>,
    grace: Duration,
    mut sleep_until: S,
) -> io::Result<()>
where
    S: FnMut(Timestamp) -> F,
    F: Future<Output = ()>,
{
    let (sender, mut reports) = mpsc::unbounded_channel();
    let mut minutes = JoinSet::new();
    let mut last = minute_of(&crate::now()).timestamp();
    let mut stop = std::pin::pin!(stop);

    loop {
        let now = minute_of(&crate::now());
        // Only the current minute runs: minutes the process slept through
        // are skipped, and a clock moved back waits to catch up.
        if now.timestamp() > last {
            last = now.timestamp();
            minutes.spawn(run_due(app.clone(), now.clone(), sender.clone()));
        }
        let next = now
            .timestamp()
            .saturating_add(SignedDuration::from_mins(1))
            .unwrap_or(now.timestamp());

        tokio::select! {
            biased;
            () = &mut stop => break,
            Some(report) = reports.recv() => {
                report.write(console)?;
            }
            Some(finished) = minutes.join_next(), if !minutes.is_empty() => report_panic(finished),
            () = sleep_until(next) => {}
        }
    }

    let shutdown = &app.shared().shutdown;
    shutdown.begin();
    if !minutes.is_empty() {
        console.info(format!(
            "Stopping: waiting for running tasks to finish, for up to {}",
            seconds(grace)
        ))?;
    }

    let finishing = async {
        loop {
            tokio::select! {
                Some(report) = reports.recv() => {
                    report.write(console)?;
                }
                finished = minutes.join_next() => match finished {
                    Some(finished) => report_panic(finished),
                    None => break,
                },
            }
        }
        shutdown.background_finished().await;
        Ok::<_, io::Error>(())
    };
    let mut force = std::pin::pin!(force);
    let finished = tokio::select! {
        biased;
        () = &mut force => None,
        finished = tokio::time::timeout(grace, finishing) => Some(finished),
    };

    if !matches!(finished, Some(Ok(_))) {
        shutdown.cut_off();
        minutes.shutdown().await;
    }
    while let Ok(report) = reports.try_recv() {
        report.write(console)?;
    }
    match finished {
        Some(Ok(result)) => {
            result?;
            console.info("Stopped.")
        }
        Some(Err(_)) => console.warn(format!(
            "Stopped with tasks still running after {}: they were cancelled",
            seconds(grace)
        )),
        None => console.warn("Stopped at a second signal: running tasks were cancelled"),
    }
}

fn report_panic(finished: Result<(), tokio::task::JoinError>) {
    if let Err(error) = finished
        && error.is_panic()
    {
        crate::report(crate::exceptions::panic::into_error(&*error.into_panic()));
    }
}

/// Wait for an instant by the application's clock, using the system's timer.
pub(super) async fn sleep_until(at: Timestamp) {
    let wait = SystemTime::from(at)
        .duration_since(crate::clock::system_now())
        .unwrap_or_default();
    tokio::time::sleep(wait).await;
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use tokio::sync::Notify;

    use super::*;
    use crate::config::Env;

    /// Run a test on a thread of its own, failing it if it doesn't finish in time.
    fn within_seconds(seconds: u64, test: impl FnOnce() + Send + 'static) {
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            test();
            let _ = done.send(());
        });
        finished
            .recv_timeout(Duration::from_secs(seconds))
            .expect("the test finished in time");
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn the_worker_runs_each_minute_on_its_boundary_without_drifting() {
        within_seconds(10, || {
            runtime().block_on(async {
                let calls = Arc::new(AtomicUsize::new(0));
                let enough = Arc::new(Notify::new());
                let app = Application::configure()
                    .with_env(Env::default())
                    .with_schedule({
                        let calls = Arc::clone(&calls);
                        let enough = Arc::clone(&enough);
                        move |schedule, _| {
                            // Stop once both tasks have run for every minute up to 14:33.
                            let count = move || {
                                let calls = Arc::clone(&calls);
                                let enough = Arc::clone(&enough);
                                async move {
                                    if calls.fetch_add(1, Ordering::SeqCst) + 1 == 6 {
                                        enough.notify_one();
                                    }
                                }
                            };
                            schedule.call(count.clone()).name("every-minute");
                            schedule.call(count).every_two_minutes().name("every-two-minutes");
                        }
                    })
                    .create();
                app.travel_to(at("2026-10-07T14:29:30Z"));

                // Wake seven seconds late each time, as a busy machine might.
                let waits = Arc::new(Mutex::new(Vec::new()));
                let sleep = {
                    let app = app.clone();
                    let waits = Arc::clone(&waits);
                    move |until: Timestamp| {
                        let app = app.clone();
                        let waits = Arc::clone(&waits);
                        async move {
                            if until > at("2026-10-07T14:33:00Z") {
                                return std::future::pending().await;
                            }
                            waits.lock().unwrap().push(until);
                            app.travel_to(until.checked_add(SignedDuration::from_secs(7)).unwrap());
                            tokio::task::yield_now().await;
                        }
                    }
                };

                let mut console = Console::captured();
                app.scope(work(
                    &app,
                    &mut console,
                    enough.notified(),
                    std::future::pending(),
                    Duration::from_secs(5),
                    sleep,
                ))
                .await
                .unwrap();

                assert_eq!(calls.load(Ordering::SeqCst), 6);
                let waits = waits.lock().unwrap();
                assert!(waits.iter().all(|wait| wait.as_second() % 60 == 0), "{waits:?}");
                assert_eq!(waits.first(), Some(&at("2026-10-07T14:30:00Z")));

                let (_, errors) = console.into_output();
                // Minutes run concurrently, so their lines can interleave.
                let mut started: Vec<&str> = errors.lines().filter(|line| line.contains("Running")).collect();
                started.sort_unstable();
                assert_eq!(
                    started,
                    [
                        "2026-10-07 14:30:00 Running [every-minute]",
                        "2026-10-07 14:30:00 Running [every-two-minutes]",
                        "2026-10-07 14:31:00 Running [every-minute]",
                        "2026-10-07 14:32:00 Running [every-minute]",
                        "2026-10-07 14:32:00 Running [every-two-minutes]",
                        "2026-10-07 14:33:00 Running [every-minute]",
                    ]
                );
                assert!(errors.ends_with("Stopped.\n"), "{errors}");
            });
        });
    }

    #[test]
    fn stopping_starts_none_of_the_minutes_remaining_tasks() {
        within_seconds(10, || {
            runtime().block_on(async {
                let entered = Arc::new(Notify::new());
                let started = Arc::new(Mutex::new(Vec::new()));
                let app = Application::configure()
                    .with_env(Env::default())
                    .with_schedule({
                        let entered = Arc::clone(&entered);
                        let started = Arc::clone(&started);
                        move |schedule, _| {
                            let first = Arc::clone(&started);
                            schedule
                                .call(move || {
                                    let entered = Arc::clone(&entered);
                                    let started = Arc::clone(&first);
                                    async move {
                                        started.lock().unwrap().push("first");
                                        entered.notify_one();
                                        tokio::time::sleep(Duration::from_millis(200)).await;
                                    }
                                })
                                .name("first");
                            schedule
                                .call(move || {
                                    let started = Arc::clone(&started);
                                    async move { started.lock().unwrap().push("second") }
                                })
                                .name("second");
                        }
                    })
                    .create();
                app.travel_to(at("2026-10-07T14:29:59Z"));
                let sleep = {
                    let app = app.clone();
                    move |until: Timestamp| {
                        let app = app.clone();
                        async move {
                            if until > at("2026-10-07T14:30:00Z") {
                                return std::future::pending().await;
                            }
                            app.travel_to(until);
                        }
                    }
                };

                let mut console = Console::captured();
                let stop = entered.notified();
                app.scope(work(
                    &app,
                    &mut console,
                    stop,
                    std::future::pending(),
                    Duration::from_secs(5),
                    sleep,
                ))
                .await
                .unwrap();

                assert_eq!(*started.lock().unwrap(), ["first"]);
                let (_, errors) = console.into_output();
                assert!(errors.contains("[first] finished in"), "{errors}");
                assert!(!errors.contains("[second]"), "{errors}");
            });
        });
    }

    struct Dropped(Arc<AtomicUsize>);

    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn a_second_signal_cancels_running_tasks_without_waiting_for_the_deadline() {
        within_seconds(10, || {
            runtime().block_on(async {
                let (entered, entering) = tokio::sync::watch::channel(false);
                let dropped = Arc::new(AtomicUsize::new(0));
                let app = Application::configure()
                    .with_env(Env::default())
                    .with_schedule({
                        let dropped = Arc::clone(&dropped);
                        move |schedule, _| {
                            schedule
                                .call(move || {
                                    let dropped = Dropped(Arc::clone(&dropped));
                                    entered.send_replace(true);
                                    async move {
                                        std::future::pending::<()>().await;
                                        drop(dropped);
                                    }
                                })
                                .name("stuck");
                        }
                    })
                    .create();
                app.travel_to(at("2026-10-07T14:29:59Z"));
                let sleep = {
                    let app = app.clone();
                    move |until: Timestamp| {
                        let app = app.clone();
                        async move {
                            if until > at("2026-10-07T14:30:00Z") {
                                return std::future::pending().await;
                            }
                            app.travel_to(until);
                        }
                    }
                };
                let signaled = |delay: u64| {
                    let mut entering = entering.clone();
                    async move {
                        let _ = entering.wait_for(|entered| *entered).await;
                        tokio::time::sleep(Duration::from_millis(delay)).await;
                    }
                };

                let mut console = Console::captured();
                let grace = Duration::from_secs(60);
                app.scope(work(&app, &mut console, signaled(0), signaled(50), grace, sleep))
                    .await
                    .unwrap();

                assert_eq!(dropped.load(Ordering::SeqCst), 1);
                let (_, errors) = console.into_output();
                assert!(
                    errors.ends_with("Stopped at a second signal: running tasks were cancelled\n"),
                    "{errors}"
                );
            });
        });
    }

    #[test]
    fn stopping_waits_for_running_tasks_until_the_deadline_then_cancels_them() {
        for finishes in [true, false] {
            within_seconds(10, move || {
                runtime().block_on(async {
                    let entered = Arc::new(Notify::new());
                    let release = Arc::new(Notify::new());
                    let dropped = Arc::new(AtomicUsize::new(0));
                    let app = Application::configure()
                        .with_env(Env::default())
                        .with_schedule({
                            let entered = Arc::clone(&entered);
                            let release = Arc::clone(&release);
                            let dropped = Arc::clone(&dropped);
                            move |schedule, _| {
                                schedule
                                    .call(move || {
                                        let entered = Arc::clone(&entered);
                                        let release = Arc::clone(&release);
                                        let dropped = Dropped(Arc::clone(&dropped));
                                        async move {
                                            entered.notify_one();
                                            release.notified().await;
                                            drop(dropped);
                                        }
                                    })
                                    .name("slow");
                            }
                        })
                        .create();
                    app.travel_to(at("2026-10-07T14:29:59Z"));

                    let sleep = {
                        let app = app.clone();
                        move |until: Timestamp| {
                            let app = app.clone();
                            async move {
                                if until > at("2026-10-07T14:30:00Z") {
                                    return std::future::pending().await;
                                }
                                app.travel_to(until);
                            }
                        }
                    };
                    let stop = {
                        let entered = Arc::clone(&entered);
                        let release = Arc::clone(&release);
                        async move {
                            entered.notified().await;
                            if finishes {
                                release.notify_one();
                            }
                        }
                    };

                    let mut console = Console::captured();
                    let grace = if finishes {
                        Duration::from_secs(5)
                    } else {
                        Duration::from_millis(100)
                    };
                    app.scope(work(&app, &mut console, stop, std::future::pending(), grace, sleep))
                        .await
                        .unwrap();

                    // Finished or cancelled, the task's future is gone.
                    assert_eq!(dropped.load(Ordering::SeqCst), 1);
                    let (_, errors) = console.into_output();
                    assert!(errors.contains("Stopping: waiting for running tasks"), "{errors}");
                    if finishes {
                        assert!(errors.contains("[slow] finished in"), "{errors}");
                        assert!(errors.ends_with("Stopped.\n"), "{errors}");
                    } else {
                        assert!(!errors.contains("[slow] finished"), "{errors}");
                        assert!(
                            errors.contains("Stopped with tasks still running after 0.10s"),
                            "{errors}"
                        );
                    }
                });
            });
        }
    }
}
