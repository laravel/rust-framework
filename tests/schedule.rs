use std::future::IntoFuture;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::console::{Console, Signal, clap};
use laravel::container::Inject;
use laravel::foundation::{ApplicationBuilder, StartupError};
use laravel::schedule::Schedule;
use laravel::testing::MakesConsoleRequests;
use laravel::time::{Timestamp, Zoned, civil};

#[derive(Default)]
struct Log(Mutex<Vec<String>>);

impl Log {
    fn push(&self, entry: impl Into<String>) {
        self.0.lock().unwrap().push(entry.into());
    }

    fn entries(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

/// Send a report to a team.
#[derive(clap::Parser)]
#[command(name = "reports:send")]
struct SendReports {
    team: String,
    #[arg(long)]
    force: bool,
}

#[laravel::console::command]
impl SendReports {
    async fn handle(self, log: Inject<Log>, console: &mut Console) -> laravel::Result<u8> {
        log.push(format!("reports:send {} force={}", self.team, self.force));
        console.line("This output is discarded.")?;
        Ok(if self.team == "broken" { 3 } else { 0 })
    }
}

fn configure(schedule: impl FnOnce(&mut Schedule) + 'static) -> ApplicationBuilder {
    Application::configure()
        .with_env(Env::default())
        .with_services(|services| {
            services.instance(Log::default());
        })
        .with_commands(|commands, _| {
            commands.add::<SendReports>();
        })
        .with_schedule(move |tasks, _| schedule(tasks))
}

fn app(schedule: impl FnOnce(&mut Schedule) + 'static) -> Application {
    configure(schedule).create()
}

fn utc(year: i16, month: i8, day: i8, hour: i8, minute: i8) -> Timestamp {
    civil::date(year, month, day)
        .at(hour, minute, 0, 0)
        .in_tz("UTC")
        .unwrap()
        .timestamp()
}

/// A closure task that logs its name.
fn logs<'a>(schedule: &'a mut Schedule, name: &'static str) -> &'a mut laravel::schedule::Task {
    schedule
        .call(move |log: Inject<Log>| async move { log.push(name) })
        .name(name)
}

#[tokio::test]
async fn due_tasks_run_in_order_and_others_wait() {
    let app = app(|schedule| {
        schedule
            .command("reports:send acme --force")
            .daily_at("9:00")
            .weekdays();
        logs(schedule, "hourly").hourly();
        logs(schedule, "every-five").every_five_minutes();
    });

    // Monday at 9:00.
    app.travel_to(utc(2026, 10, 5, 9, 0));
    app.command("schedule:run")
        .await
        .assert_successful()
        .assert_error_output_contains("2026-10-05 09:00:00 Running [reports:send acme --force]")
        .assert_error_output_contains("[hourly] finished in");
    assert_eq!(
        app.resolve::<Log>().await.entries(),
        ["reports:send acme force=true", "hourly", "every-five"]
    );

    // Saturday at 9:01: nothing is due.
    app.travel_to(utc(2026, 10, 10, 9, 1));
    let result = app.command("schedule:run").await;
    result
        .assert_successful()
        .assert_error_output_contains("No scheduled tasks are due.");
    assert!(!result.output().contains("discarded"));
    assert_eq!(app.resolve::<Log>().await.entries().len(), 3);
}

#[tokio::test]
async fn failing_and_panicking_tasks_are_reported_without_stopping_the_others() {
    let app = app(|schedule| {
        schedule
            .call(|| async { Err(anyhow::anyhow!("the export failed").into()) })
            .name("fails");
        schedule
            .call(|| async {
                if true {
                    panic!("the import panicked");
                }
            })
            .name("panics");
        schedule.command("reports:send broken");
        logs(schedule, "survivor");
    });

    app.command("schedule:run")
        .await
        .assert_successful()
        .assert_error_output_contains("[fails] failed after")
        .assert_error_output_contains("the export failed")
        .assert_error_output_contains("[panics] failed after")
        .assert_error_output_contains("the import panicked")
        .assert_error_output_contains("`reports:send broken` exited with status 3")
        .assert_error_output_contains("[survivor] finished in");
    assert_eq!(
        app.resolve::<Log>().await.entries(),
        ["reports:send broken force=false", "survivor"]
    );
}

#[tokio::test]
async fn failures_go_to_the_exception_handlers_reporters() {
    let reported = Arc::new(Mutex::new(Vec::new()));
    let app = configure(|schedule| {
        schedule.call(|| async { Err(anyhow::anyhow!("the export failed").into()) });
    })
    .with_exceptions({
        let reported = Arc::clone(&reported);
        move |exceptions, _| {
            exceptions.report_all(move |error| reported.lock().unwrap().push(error.to_string()));
        }
    })
    .create();

    app.command("schedule:run").await.assert_successful();

    assert_eq!(*reported.lock().unwrap(), ["the export failed"]);
}

#[tokio::test]
async fn each_task_runs_in_a_context_of_its_own() {
    let app = app(|schedule| {
        for name in ["first", "second"] {
            schedule.call(move |log: Inject<Log>| async move {
                let seen: Option<String> = laravel::context::get("task");
                log.push(format!("{name} saw {seen:?}"));
                laravel::context::add("task", name);
                let memo = laravel::once(|| async { laravel::context::get::<String>("task") }).await;
                log.push(format!("{name} memoized {memo:?}"));
            });
        }
    });

    app.command("schedule:run").await.assert_successful();

    assert_eq!(
        app.resolve::<Log>().await.entries(),
        [
            "first saw None",
            "first memoized Some(\"first\")",
            "second saw None",
            "second memoized Some(\"second\")"
        ]
    );
}

#[tokio::test]
async fn conditions_environments_and_windows_decide_whether_a_task_runs() {
    let app = configure(|schedule| {
        logs(schedule, "when-true").when(|| true);
        logs(schedule, "when-false").when(|| false);
        logs(schedule, "skipped").skip(|| laravel::config().app.name == "Scheduler");
        logs(schedule, "production").environments(["production"]);
        logs(schedule, "local").environments(["local", "staging"]);
        logs(schedule, "office-hours").between("9:00", "17:00");
        logs(schedule, "overnight").between("22:00", "6:00");
        logs(schedule, "not-overnight").unless_between("22:00", "6:00");
    })
    .with_config(|config, _| config.app.name = "Scheduler".to_owned())
    .create();

    app.travel_to(utc(2026, 10, 7, 23, 30));
    app.command("schedule:run -v")
        .await
        .assert_successful()
        .assert_error_output_contains("Skipping [when-false]: its conditions weren't met");
    assert_eq!(
        app.resolve::<Log>().await.entries(),
        ["when-true", "production", "overnight"]
    );
}

#[tokio::test]
async fn times_are_in_the_tasks_time_zone_or_the_applications() {
    let app = configure(|schedule| {
        logs(schedule, "chicago").daily_at("9:00").timezone("America/Chicago");
        logs(schedule, "tokyo").daily_at("9:00");
    })
    .with_config(|config, _| {
        config.app.timezone = "Asia/Tokyo".parse().unwrap();
    })
    .create();

    // 9:00 in Chicago, during daylight saving time.
    app.travel_to(utc(2026, 10, 7, 14, 0));
    app.command("schedule:run").await.assert_successful();
    // 9:00 in Tokyo.
    app.travel_to(utc(2026, 10, 8, 0, 0));
    app.command("schedule:run").await.assert_successful();

    assert_eq!(app.resolve::<Log>().await.entries(), ["chicago", "tokyo"]);
}

#[tokio::test]
async fn background_tasks_run_alongside_the_minutes_other_tasks() {
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let app = app({
        let barrier = Arc::clone(&barrier);
        move |schedule| {
            for name in ["left", "right"] {
                let barrier = Arc::clone(&barrier);
                schedule
                    .call(move |log: Inject<Log>| {
                        let barrier = Arc::clone(&barrier);
                        async move {
                            // Each waits for the other, so they must run together.
                            barrier.wait().await;
                            log.push(name);
                        }
                    })
                    .name(name)
                    .run_in_background();
            }
        }
    });

    let result = tokio::time::timeout(Duration::from_secs(5), app.command("schedule:run").into_future())
        .await
        .expect("background tasks ran together");
    result
        .assert_successful()
        .assert_error_output_contains("Running [left] in the background");
    let mut entries = app.resolve::<Log>().await.entries();
    entries.sort();
    assert_eq!(entries, ["left", "right"]);
}

#[tokio::test]
async fn tasks_without_overlapping_skip_while_still_running() {
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let app = app({
        let entered = Arc::clone(&entered);
        let release = Arc::clone(&release);
        let calls = Arc::clone(&calls);
        move |schedule| {
            schedule
                .call(move || {
                    let entered = Arc::clone(&entered);
                    let release = Arc::clone(&release);
                    calls.fetch_add(1, Ordering::SeqCst);
                    async move {
                        entered.notify_one();
                        release.notified().await;
                    }
                })
                .name("slow")
                .without_overlapping();
        }
    });

    let first = tokio::spawn(app.command("schedule:run").into_future());
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    app.command("schedule:run")
        .await
        .assert_successful()
        .assert_error_output_contains("Skipping [slow]: it's still running");
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), first)
        .await
        .unwrap()
        .unwrap()
        .assert_successful();
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Finished, it runs again.
    let again = tokio::spawn(app.command("schedule:run").into_future());
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), again)
        .await
        .unwrap()
        .unwrap()
        .assert_successful();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn the_list_shows_each_tasks_expression_and_next_due_time() {
    let app = configure(|schedule| {
        schedule
            .command("reports:send acme")
            .weekly_on(civil::Weekday::Monday, "8:00")
            .description("Weekly reports");
        logs(schedule, "chicago").daily_at("9:00").timezone("America/Chicago");
        logs(schedule, "staging-only").environments(["staging"]);
    })
    .with_config(|config, _| {
        config.app.timezone = "America/New_York".parse().unwrap();
    })
    .create();
    app.travel_to(utc(2026, 10, 7, 12, 0));

    let result = app.command("schedule:list").await;
    result.assert_successful();
    let output = result.output();
    assert!(output.contains("0 8 * * 1"), "{output}");
    assert!(output.contains("reports:send acme"), "{output}");
    assert!(output.contains("Weekly reports"), "{output}");
    assert!(output.contains("2026-10-12 08:00 EDT (in 5 days)"), "{output}");
    assert!(output.contains("0 9 * * * (America/Chicago)"), "{output}");
    assert!(output.contains("2026-10-07 10:00 EDT (in 2 hours)"), "{output}");
    assert!(output.contains("Not in the `production` environment"), "{output}");
}

#[tokio::test]
async fn an_empty_schedule_lists_and_runs_nothing() {
    let app = app(|_| {});
    app.command("schedule:list")
        .await
        .assert_successful()
        .assert_error_output_contains("No scheduled tasks have been defined.");
    app.command("schedule:run")
        .await
        .assert_successful()
        .assert_error_output_contains("No scheduled tasks are due.");
}

#[tokio::test]
async fn the_worker_stops_gracefully_on_a_signal() {
    let app = app(|schedule| {
        logs(schedule, "every-minute");
    });

    let result = tokio::time::timeout(
        Duration::from_secs(5),
        app.command("schedule:work")
            .sends_signal(Signal::Interrupt)
            .into_future(),
    )
    .await
    .expect("the worker stopped");
    result
        .assert_successful()
        .assert_error_output_contains("Running scheduled tasks every minute")
        .assert_error_output_contains("Stopped.");
}

#[cfg(unix)]
#[tokio::test]
async fn the_worker_stops_on_sigterm_too() {
    let app = app(|_| {});
    tokio::time::timeout(
        Duration::from_secs(5),
        app.command("schedule:work")
            .sends_signal(Signal::Terminate)
            .into_future(),
    )
    .await
    .expect("the worker stopped")
    .assert_successful();
}

#[tokio::test]
async fn tests_can_assert_what_is_due_after_time_travel() {
    let app = app(|schedule| {
        schedule.command("reports:send acme").weekdays().daily_at("9:00");
        logs(schedule, "monthly").monthly_on(31, "0:00");
        logs(schedule, "month-end").last_day_of_month("0:00");
        logs(schedule, "never").when(|| false);
    });

    app.scope(async {
        app.travel_to(utc(2026, 10, 5, 9, 0));
        app.schedule()
            .assert_scheduled("reports:send")
            .assert_scheduled("reports:send acme")
            .assert_due("reports:send")
            .assert_not_due("monthly")
            .assert_not_due("never");

        app.travel_to(utc(2026, 10, 10, 9, 0));
        app.schedule().assert_not_due("reports:send");

        // February has no 31st; its last day is the 28th.
        app.travel_to(utc(2027, 2, 28, 0, 0));
        app.schedule().assert_not_due("monthly").assert_due("month-end");
        app.travel_to(utc(2027, 3, 31, 0, 0));
        app.schedule().assert_due("monthly").assert_due("month-end");

        let due: Vec<String> = app.schedule().due().iter().map(|task| task.get_name()).collect();
        assert_eq!(due, ["monthly", "month-end"]);
    })
    .await;
}

#[tokio::test]
#[should_panic(expected = "Expected `reports:send` to be due at 2026-10-10T09:00:00+00:00[UTC]")]
async fn due_assertions_explain_failures() {
    let app = app(|schedule| {
        schedule.command("reports:send acme").weekdays().daily_at("9:00");
    });
    app.scope(async {
        app.travel_to(utc(2026, 10, 10, 9, 0));
        app.schedule().assert_due("reports:send");
    })
    .await;
}

#[test]
#[should_panic(expected = "Expected a task named `reports:sned` to be scheduled")]
fn scheduled_assertions_name_the_missing_task() {
    app(|schedule| {
        schedule.command("reports:send acme");
    })
    .schedule()
    .assert_scheduled("reports:sned");
}

#[test]
fn mistakes_in_the_schedule_stop_the_application_from_starting() {
    let error = configure(|schedule| {
        schedule.command("reports:sned acme");
        schedule.command("reports:send");
        schedule.command("reports:send acme --loud");
        schedule.command("reports:send 'acme");
        schedule.call(|| async {}).name("bad-cron").cron("61 * * * *");
        schedule.call(|| async {}).name("bad-time").daily_at("25:00");
        schedule
            .call(|| async {})
            .name("bad-zone")
            .timezone("Mars/Olympus_Mons");
        schedule.call(|| async {}).name("bad-window").between("9", "noon");
        schedule.call(|| async {}).name("bad-day").monthly_on(32, "0:00");
        schedule.call(|| async {}).name("never").cron("0 0 30 2 *");
    })
    .try_create()
    .unwrap_err();

    let StartupError::Schedule(errors) = &error else {
        panic!("expected a schedule error, got {error}");
    };
    let expected = [
        "`reports:sned acme`: `reports:sned` isn't a registered command",
        "`reports:send`: the following required arguments were not provided:",
        "`reports:send acme --loud`: unexpected argument '--loud' found",
        "`reports:send 'acme`: the command line contains an unmatched quote or escape",
        "`bad-cron`: `61` isn't a valid minute field",
        "`bad-time`: `25:00` isn't a time of day",
        "`bad-zone`: `Mars/Olympus_Mons` isn't a time zone",
        "`bad-window`: `noon` isn't a time of day",
        "`bad-day`: `monthly_on(32, ..)` needs a day from 1 to 31",
        "`never`: `0 0 30 2 *` never runs",
    ];
    assert_eq!(errors.len(), expected.len(), "{errors:#?}");
    for (error, expected) in errors.iter().zip(expected) {
        assert!(error.starts_with(expected), "{error:?} should start with {expected:?}");
    }
    assert!(
        error
            .to_string()
            .starts_with("The application's schedule is invalid:\n  - ")
    );
}

#[test]
fn closures_are_named_by_where_theyre_scheduled() {
    let app = app(|schedule| {
        schedule.call(|| async {});
    });
    let name = app.schedule().tasks()[0].get_name();
    assert!(name.starts_with("Closure at tests/schedule.rs:"), "{name}");
}

#[test]
fn frequencies_build_cron_expressions() {
    use civil::Weekday;

    type Frequency = fn(&mut laravel::schedule::Task);
    let cases: [(Frequency, &str); 22] = [
        (
            |task| {
                task.every_minute();
            },
            "* * * * *",
        ),
        (
            |task| {
                task.every_two_minutes();
            },
            "*/2 * * * *",
        ),
        (
            |task| {
                task.every_three_minutes();
            },
            "*/3 * * * *",
        ),
        (
            |task| {
                task.every_four_minutes();
            },
            "*/4 * * * *",
        ),
        (
            |task| {
                task.every_five_minutes();
            },
            "*/5 * * * *",
        ),
        (
            |task| {
                task.every_ten_minutes();
            },
            "*/10 * * * *",
        ),
        (
            |task| {
                task.every_fifteen_minutes();
            },
            "*/15 * * * *",
        ),
        (
            |task| {
                task.every_thirty_minutes();
            },
            "*/30 * * * *",
        ),
        (
            |task| {
                task.hourly();
            },
            "0 * * * *",
        ),
        (
            |task| {
                task.hourly_at(17);
            },
            "17 * * * *",
        ),
        (
            |task| {
                task.daily();
            },
            "0 0 * * *",
        ),
        (
            |task| {
                task.daily_at("13:05");
            },
            "5 13 * * *",
        ),
        (
            |task| {
                task.twice_daily(1, 13);
            },
            "0 1,13 * * *",
        ),
        (
            |task| {
                task.weekly();
            },
            "0 0 * * 0",
        ),
        (
            |task| {
                task.weekly_on(Weekday::Friday, "8:30");
            },
            "30 8 * * 5",
        ),
        (
            |task| {
                task.monthly();
            },
            "0 0 1 * *",
        ),
        (
            |task| {
                task.monthly_on(15, "9:00");
            },
            "0 9 15 * *",
        ),
        (
            |task| {
                task.last_day_of_month("23:00");
            },
            "0 23 L * *",
        ),
        (
            |task| {
                task.quarterly();
            },
            "0 0 1 1-12/3 *",
        ),
        (
            |task| {
                task.yearly();
            },
            "0 0 1 1 *",
        ),
        (
            |task| {
                task.weekdays().hourly();
            },
            "0 * * * 1-5",
        ),
        (
            |task| {
                task.cron("@daily").weekends();
            },
            "0 0 * * 6,0",
        ),
    ];
    for (frequency, expected) in cases {
        let app = app(move |schedule| frequency(schedule.call(|| async {})));
        assert_eq!(app.schedule().tasks()[0].get_expression(), expected);
    }

    let app = app(|schedule| {
        schedule.call(|| async {}).mondays().fridays();
        schedule.call(|| async {}).days([Weekday::Tuesday, Weekday::Sunday]);
    });
    assert_eq!(app.schedule().tasks()[0].get_expression(), "* * * * 5");
    assert_eq!(app.schedule().tasks()[1].get_expression(), "* * * * 2,0");
}

#[test]
fn next_due_times_follow_daylight_saving_time() {
    let app = app(|schedule| {
        logs(schedule, "fixed").daily_at("2:30").timezone("America/New_York");
    });
    let task = &app.schedule().tasks()[0];
    let before: Zoned = "2026-03-07T12:00:00-05:00[America/New_York]".parse().unwrap();
    assert_eq!(
        task.next_due(&before).unwrap().to_string(),
        "2026-03-08T03:30:00-04:00[America/New_York]"
    );
}

#[test]
#[should_panic(expected = "`Schedule::assert_due()` can only be used inside the application")]
fn due_checks_need_the_applications_clock() {
    let app = app(|schedule| {
        schedule.command("reports:send acme").daily_at("9:00");
    });
    // Outside `app.scope`, the traveled time would be ignored.
    app.travel_to(utc(2026, 10, 5, 9, 0));
    app.schedule().assert_due("reports:send");
}
