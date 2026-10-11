use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use laravel::Application;
use laravel::config::Env;
use laravel::console::{Console, clap};
use laravel::container::{Inject, Registrar};
use laravel::event::Event;
use laravel::foundation::{ApplicationBuilder, ServiceProvider, StartupError};
use laravel::schedule::{
    ScheduledTaskFailed, ScheduledTaskFinished, ScheduledTaskSkipped, ScheduledTaskStarting, TaskResult,
};
use laravel::testing::MakesConsoleRequests;
use laravel::time::Timestamp;

#[derive(Default)]
struct Records(Mutex<Vec<String>>);

impl Records {
    fn add(&self, value: impl Into<String>) {
        self.0.lock().unwrap().push(value.into());
    }
}

fn configure() -> ApplicationBuilder {
    Application::configure().with_env(Env::default()).with_services(|app| {
        app.instance(Records::default());
    })
}

fn at(app: &Application, time: &str) {
    app.travel_to(time.parse::<Timestamp>().unwrap());
}

async fn records(app: &Application) -> Vec<String> {
    app.resolve::<Records>().await.0.lock().unwrap().clone()
}

struct Package;

impl ServiceProvider for Package {
    fn register(&self, app: &mut Registrar) {
        assert_eq!(app.config().app.name, "Configured");
        app.schedule()
            .call(|records: Inject<Records>| async move {
                records.add(format!("package:{}", laravel::config().app.name));
            })
            .name("package");
    }
}

#[tokio::test]
async fn provider_and_application_tasks_use_final_config_and_execute_in_registration_order() {
    let app = configure()
        .with_config(|config, _| {
            config.app.name = "Configured".to_owned();
        })
        .with_providers(|providers| {
            providers.add(Package);
        })
        .with_schedule(|schedule, config| {
            assert_eq!(config.app.name, "Configured");
            schedule
                .call(|records: Inject<Records>| async move {
                    tokio::task::yield_now().await;
                    records.add("application");
                })
                .name("application");
        })
        .create();
    app.command("schedule:run").await.assert_successful();
    assert_eq!(records(&app).await, ["package:Configured", "application"]);
}

#[tokio::test]
async fn minute_matching_ignores_seconds_and_neither_replays_nor_deduplicates() {
    let count = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&count);
    let app = configure()
        .with_schedule(move |schedule, _| {
            schedule
                .call(move || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    async {}
                })
                .name("five-minute")
                .every_five_minutes();
        })
        .create();
    at(&app, "2026-10-05T09:05:47Z");
    app.command("schedule:run").await.assert_successful();
    app.command("schedule:run").await.assert_successful();
    assert_eq!(count.load(Ordering::SeqCst), 2);
    at(&app, "2026-10-05T09:11:00Z");
    app.command("schedule:run")
        .await
        .assert_successful()
        .assert_error_output_contains("No scheduled tasks");
    assert_eq!(count.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn restricted_day_fields_use_union_even_with_wildcard_steps() {
    let app = configure()
        .with_schedule(|schedule, _| {
            schedule
                .call(|records: Inject<Records>| async move {
                    records.add("union");
                })
                .name("union")
                .cron("0 12 */2 * MON");
        })
        .create();
    for (time, expected) in [
        ("2026-10-05T12:00:39Z", 1),
        ("2026-10-07T12:00:00Z", 2),
        ("2026-10-12T12:00:00Z", 3),
        ("2026-10-06T12:00:00Z", 3),
        ("2026-10-07T12:01:00Z", 3),
    ] {
        at(&app, time);
        app.command("schedule:run").await.assert_successful();
        assert_eq!(records(&app).await.len(), expected, "{time}");
    }
    at(&app, "2026-10-06T12:00:00Z");
    let listing = app.command("schedule:list --json").await;
    let listing: serde_json::Value = serde_json::from_str(listing.output()).unwrap();
    assert_eq!(listing[0]["next_due_date"], "2026-10-07 12:00:00 +00:00");
}

#[tokio::test]
async fn tasks_have_fresh_contexts_and_once_memos() {
    async fn number() -> usize {
        laravel::once(|| async { laravel::resolve::<AtomicUsize>().fetch_add(1, Ordering::SeqCst) }).await
    }
    let app = configure()
        .with_services(|services| {
            services.instance(AtomicUsize::new(0));
        })
        .with_schedule(|schedule, _| {
            schedule
                .call(|records: Inject<Records>| async move {
                    let value = number().await;
                    assert_eq!(value, number().await);
                    laravel::context::add("task-only", "first");
                    records.add(value.to_string());
                })
                .name("first");
            schedule
                .call(|records: Inject<Records>| async move {
                    assert!(!laravel::context::has("task-only"));
                    records.add(number().await.to_string());
                })
                .name("second");
        })
        .create();
    app.command("schedule:run").await.assert_successful();
    assert_eq!(records(&app).await, ["0", "1"]);
}

#[tokio::test]
async fn due_selection_is_frozen_even_if_a_task_crosses_the_minute_boundary() {
    struct Advance(Mutex<Option<Application>>);
    let app = configure()
        .with_services(|services| {
            services.instance(Advance(Mutex::new(None)));
        })
        .with_schedule(|schedule, _| {
            schedule
                .call(|clock: Inject<Advance>| async move {
                    let app = clock.0.lock().unwrap().take().unwrap();
                    at(&app, "2026-10-05T09:01:00Z");
                })
                .name("advance");
            schedule
                .call(|records: Inject<Records>| async move {
                    records.add("snapshot");
                })
                .name("snapshot")
                .daily_at("09:00");
            schedule
                .call(|records: Inject<Records>| async move {
                    records.add("not-due-at-start");
                })
                .name("later")
                .daily_at("09:01");
        })
        .create();
    *app.resolve::<Advance>().await.0.lock().unwrap() = Some(app.clone());
    at(&app, "2026-10-05T09:00:00Z");
    app.command("schedule:run").await.assert_successful();
    assert_eq!(records(&app).await, ["snapshot"]);
}

#[tokio::test]
async fn filters_use_utc_inclusive_overnight_windows_and_injected_services() {
    let app = configure()
        .with_schedule(|schedule, _| {
            schedule
                .call(|records: Inject<Records>| async move {
                    records.add("night");
                })
                .name("night")
                .between("23:00", "04:00")
                .when(|_: Inject<Records>| async { true })
                .skip(|| async { false });
            schedule
                .call(|records: Inject<Records>| async move {
                    records.add("day");
                })
                .name("day")
                .unless_between("23:00", "04:00");
            schedule
                .call(|records: Inject<Records>| async move {
                    records.add("excluded");
                })
                .environments(["staging"]);
            schedule
                .call(|records: Inject<Records>| async move {
                    records.add("false");
                })
                .when(|| async { false });
            schedule
                .call(|records: Inject<Records>| async move {
                    records.add("skip");
                })
                .skip(|| async { true });
        })
        .create();
    for (time, expected) in [
        ("2026-10-05T22:59:59Z", "day"),
        ("2026-10-05T23:00:00Z", "night"),
        ("2026-10-06T04:00:00Z", "night"),
        ("2026-10-06T04:00:01Z", "day"),
    ] {
        at(&app, time);
        app.command("schedule:run").await.assert_successful();
        assert_eq!(records(&app).await.last().unwrap(), expected);
    }
    assert_eq!(records(&app).await, ["day", "night", "night", "day"]);
}

#[tokio::test]
async fn failures_and_panics_do_not_stop_later_tasks_or_completion_hooks() {
    async fn panicking_task() {
        panic!("callback panic");
    }
    let app = configure()
        .with_schedule(|schedule, _| {
            schedule
                .call(panicking_task)
                .name("panic")
                .after(|result: Event<TaskResult>, records: Inject<Records>| async move {
                    assert!(!result.succeeded());
                    records.add("after-panic");
                })
                .on_failure(|_: Event<TaskResult>, records: Inject<Records>| async move {
                    records.add("failed-panic");
                });
            schedule
                .call(|records: Inject<Records>| async move {
                    records.add("must-not-run");
                })
                .name("before-error")
                .before(|| async { Err(laravel::Error::msg(500, "before failed")) })
                .after(|_: Event<TaskResult>, records: Inject<Records>| async move {
                    records.add("after-before");
                });
            schedule
                .call(|| async {})
                .name("hook-error")
                .after(|_: Event<TaskResult>| async { Err(laravel::Error::msg(500, "after failed")) })
                .on_success(|result: Event<TaskResult>, records: Inject<Records>| async move {
                    assert!(result.succeeded());
                    records.add("success-after-hook-error");
                });
            schedule
                .call(|| async {})
                .name("filter-error")
                .when(|| async { Err(laravel::Error::msg(500, "filter failed")) });
            schedule
                .call(|records: Inject<Records>| async move {
                    records.add("last");
                })
                .name("last");
        })
        .create();
    app.command("schedule:run")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("callback panic")
        .assert_error_output_contains("before failed")
        .assert_error_output_contains("after failed")
        .assert_error_output_contains("filter failed");
    assert_eq!(
        records(&app).await,
        [
            "after-panic",
            "failed-panic",
            "after-before",
            "success-after-hook-error",
            "last"
        ]
    );
}

#[tokio::test]
async fn lifecycle_events_observe_execution_and_listener_failures_do_not_prevent_work() {
    let app = configure()
        .with_schedule(|schedule, _| {
            schedule
                .call(|records: Inject<Records>| async move {
                    records.add("body");
                })
                .name("success");
            schedule.call(|| async {}).name("skipped").when(|| async { false });
            schedule
                .call(|| async { Err(laravel::Error::msg(500, "failed")) })
                .name("failure");
        })
        .with_events(|events, _| {
            events.listen(
                |event: Event<ScheduledTaskStarting>, records: Inject<Records>| async move {
                    records.add(format!("start:{}", event.task.name));
                    if event.task.name == "success" {
                        return Err(laravel::Error::msg(500, "observer failed"));
                    }
                    Ok(())
                },
            );
            events.listen(
                |event: Event<ScheduledTaskFinished>, records: Inject<Records>| async move {
                    records.add(format!("finish:{}", event.result.task.name));
                },
            );
            events.listen(
                |event: Event<ScheduledTaskSkipped>, records: Inject<Records>| async move {
                    records.add(format!("skip:{}", event.task.name));
                },
            );
            events.listen(
                |event: Event<ScheduledTaskFailed>, records: Inject<Records>| async move {
                    records.add(format!("fail:{}", event.result.task.name));
                },
            );
        })
        .create();
    app.command("schedule:run").await.assert_exit_code(1);
    assert_eq!(
        records(&app).await,
        [
            "start:success",
            "body",
            "finish:success",
            "skip:skipped",
            "start:failure",
            "finish:failure",
            "fail:failure"
        ]
    );
}

#[derive(clap::Parser)]
#[command(name = "greet", alias = "hello")]
struct Greet {
    name: String,
}

#[laravel::console::command]
impl Greet {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        console.line(format!("Hello, {}!", self.name))?;
        Ok(())
    }
}

#[tokio::test]
async fn application_commands_preserve_exact_arguments_and_write_or_append_output() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().to_owned();
    let app = configure()
        .with_config(move |config, _| {
            config.app.base_path = path;
        })
        .with_commands(|commands, _| {
            commands.add::<Greet>();
        })
        .with_schedule(|schedule, _| {
            schedule
                .command("hello")
                .args(["Taylor; $HOME"])
                .send_output_to("greetings.txt");
            schedule
                .command("greet")
                .args(["--", "-Jess"])
                .append_output_to("greetings.txt")
                .on_success(|result: Event<TaskResult>| async move {
                    let output = std::fs::read_to_string(result.output.as_ref().unwrap()).unwrap();
                    assert_eq!(output, "Hello, Taylor; $HOME!\nHello, -Jess!\n");
                });
        })
        .create();
    for _ in 0..2 {
        app.command("schedule:run").await.assert_successful();
        assert_eq!(
            std::fs::read_to_string(directory.path().join("greetings.txt")).unwrap(),
            "Hello, Taylor; $HOME!\nHello, -Jess!\n"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn external_processes_use_base_path_merge_output_and_report_nonzero_exit_codes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().to_owned();
    let app = configure()
        .with_config(move |config, _| {
            config.app.base_path = path;
        })
        .with_schedule(|schedule, _| {
            schedule
                .exec("printf")
                .args(["%s", "literal; $HOME"])
                .send_output_to("out.txt");
            schedule
                .shell("printf ':stderr' >&2; printf ':stdout'; printf 'cwd' > marker; exit 7")
                .name("failure")
                .append_output_to("out.txt")
                .on_failure(|result: Event<TaskResult>, records: Inject<Records>| async move {
                    assert_eq!(result.exit_code, Some(7));
                    records.add("exit-7");
                });
            schedule.exec("omega-missing-program").name("missing");
            schedule.call(|records: Inject<Records>| async move {
                records.add("last");
            });
        })
        .create();
    app.command("schedule:run")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("status 7");
    assert_eq!(
        std::fs::read_to_string(directory.path().join("out.txt")).unwrap(),
        "literal; $HOME:stderr:stdout"
    );
    assert_eq!(std::fs::read_to_string(directory.path().join("marker")).unwrap(), "cwd");
    assert_eq!(records(&app).await, ["exit-7", "last"]);
}

#[tokio::test]
async fn definitions_and_listings_stay_in_utc_across_local_dst_transitions() {
    let app = configure()
        .with_env(Env::from_iter([("APP_TIMEZONE", "America/New_York")]))
        .with_schedule(|schedule, _| {
            schedule
                .call(|records: Inject<Records>| async move {
                    records.add("fall");
                })
                .name("fall")
                .daily_at("01:30");
            schedule
                .call(|records: Inject<Records>| async move {
                    records.add("spring");
                })
                .name("spring")
                .daily_at("02:30");
        })
        .create();
    for time in [
        "2026-11-01T01:30:00Z",
        "2026-11-01T05:30:00Z",
        "2026-11-01T06:30:00Z",
        "2026-03-08T02:30:00Z",
        "2026-03-08T07:00:00Z",
        "2026-03-08T07:30:00Z",
    ] {
        at(&app, time);
        app.command("schedule:run").await.assert_successful();
    }
    assert_eq!(records(&app).await, ["fall", "spring"]);
    at(&app, "2026-11-01T05:31:00Z");
    let list = app.command("schedule:list --json").await;
    let list: serde_json::Value = serde_json::from_str(list.output()).unwrap();
    assert_eq!(list[0]["timezone"], "UTC");
    assert_eq!(list[0]["expression"], "30 1 * * *");
    assert_eq!(list[0]["next_due_date"], "2026-11-02 01:30:00 +00:00");
    at(&app, "2026-03-08T06:59:00Z");
    let list = app.command("schedule:list --json").await;
    let list: serde_json::Value = serde_json::from_str(list.output()).unwrap();
    assert_eq!(list[1]["next_due_date"], "2026-03-09 02:30:00 +00:00");
}

#[tokio::test]
async fn listing_respects_composed_frequencies_leap_days_and_empty_schedules() {
    let app = configure()
        .with_schedule(|schedule, _| {
            schedule.call(|| async {}).name("weekly").weekly().mondays().at("13:17");
            schedule.call(|| async {}).name("month-end").last_day_of_month("15:00");
            schedule.call(|| async {}).name("leap").yearly_on(2, 29, "09:00");
        })
        .create();
    at(&app, "2027-02-01T00:00:00Z");
    let listing = app.command("schedule:list --json").await;
    listing.assert_successful();
    let listing: serde_json::Value = serde_json::from_str(listing.output()).unwrap();
    assert_eq!(listing[0]["expression"], "17 13 * * 1");
    assert_eq!(listing[0]["next_due_date"], "2027-02-01 13:17:00 +00:00");
    assert_eq!(listing[1]["next_due_date"], "2027-02-28 15:00:00 +00:00");
    assert_eq!(listing[2]["next_due_date"], "2028-02-29 09:00:00 +00:00");
    let empty = configure().create();
    empty
        .command("schedule:list --json")
        .await
        .assert_successful()
        .assert_output_contains("[]");
    empty
        .command("schedule:list")
        .await
        .assert_successful()
        .assert_error_output_contains("no scheduled tasks");
}

#[tokio::test]
async fn json_listing_matches_classic_fixtures_without_evaluating_tasks_or_filters() {
    let fixtures: Vec<serde_json::Value> = serde_json::from_str(include_str!("fixtures/schedule-list.json")).unwrap();
    for fixture in fixtures {
        let expression = fixture["expression"].as_str().unwrap().to_owned();
        let seconds = fixture["repeat_seconds"].as_u64();
        let app = configure()
            .with_schedule(move |schedule, _| {
                let task = schedule.call(|| async { Err(laravel::Error::msg(500, "must not execute")) });
                match seconds {
                    Some(1) => task.every_second(),
                    Some(2) => task.every_two_seconds(),
                    Some(5) => task.every_five_seconds(),
                    Some(10) => task.every_ten_seconds(),
                    Some(15) => task.every_fifteen_seconds(),
                    Some(20) => task.every_twenty_seconds(),
                    Some(30) => task.every_thirty_seconds(),
                    None => task,
                    _ => panic!("unsupported fixture interval"),
                }
                .name("probe")
                .cron(expression)
                .environments(["production", "staging"])
                .when(|| async { Err(laravel::Error::msg(500, "must not evaluate")) });
            })
            .create();
        at(&app, fixture["now"].as_str().unwrap());
        let listing = app.command("schedule:list --json").await;
        listing.assert_successful();
        let listing: serde_json::Value = serde_json::from_str(listing.output()).unwrap();
        assert_eq!(
            listing, fixture["rows"],
            "{} / {}",
            fixture["now"], fixture["expression"]
        );
    }
}

#[tokio::test]
async fn json_listing_preserves_command_arguments_and_nullable_descriptions() {
    async fn named_callback() {}
    let app = configure()
        .with_commands(|commands, _| {
            commands.add::<Greet>();
        })
        .with_schedule(|schedule, _| {
            schedule.command("greet").args(["O'Neil"]);
            schedule.exec("printf").args(["%s", "two words"]);
            schedule.shell("echo hello | cat").name("shell");
            schedule.call(named_callback);
        })
        .create();
    let listing = app.command("schedule:list --json").await;
    listing.assert_successful();
    let rows: serde_json::Value = serde_json::from_str(listing.output()).unwrap();
    assert_eq!(rows[0]["command"], "app greet 'O'\\''Neil'");
    assert_eq!(rows[0]["description"], serde_json::Value::Null);
    assert_eq!(rows[0]["environments"], serde_json::json!([]));
    assert_eq!(rows[1]["command"], "printf '%s' 'two words'");
    assert_eq!(rows[2]["command"], "echo hello | cat");
    assert_eq!(rows[2]["description"], "shell");
    assert!(rows[3]["command"].as_str().unwrap().ends_with("::named_callback"));
    assert_eq!(rows[3]["description"], serde_json::Value::Null);
    let impossible = configure()
        .with_schedule(|schedule, _| {
            schedule.call(|| async {}).name("impossible").cron("0 0 31 2 *");
        })
        .create();
    impossible.command("schedule:list --json").await.assert_exit_code(1);
}

#[tokio::test(start_paused = true)]
async fn sub_minute_tasks_start_immediately_repeat_in_order_and_reset_each_invocation() {
    let started = tokio::time::Instant::now();
    let app = configure()
        .with_schedule(move |schedule, _| {
            for (name, seconds) in [("five", 5), ("ten", 10)] {
                let task = schedule.call(move |records: Inject<Records>| async move {
                    records.add(format!("{name}:{}", started.elapsed().as_secs()));
                });
                if seconds == 5 {
                    task.every_five_seconds();
                } else {
                    task.every_ten_seconds();
                }
                task.mondays();
            }
            schedule.call(|records: Inject<Records>| async move {
                records.add("minute");
            });
        })
        .create();
    at(&app, "2026-10-05T12:00:43.250Z");
    app.command("schedule:run").await.assert_successful();
    assert_eq!(
        records(&app).await,
        ["five:0", "ten:0", "minute", "five:5", "five:10", "ten:10", "five:15"]
    );
    assert_eq!(started.elapsed().as_secs(), 16);

    app.resolve::<Records>().await.0.lock().unwrap().clear();
    at(&app, "2026-10-05T12:00:59.900Z");
    app.command("schedule:run").await.assert_successful();
    assert_eq!(records(&app).await, ["five:16", "ten:16", "minute"]);

    app.resolve::<Records>().await.0.lock().unwrap().clear();
    at(&app, "2026-10-06T12:00:00Z");
    let before = tokio::time::Instant::now();
    app.command("schedule:run").await.assert_successful();
    assert_eq!(records(&app).await, ["minute"]);
    assert_eq!(before.elapsed(), std::time::Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn slow_repeats_skip_missed_ticks_and_drain_hooks_without_admitting_after_the_deadline() {
    let started = tokio::time::Instant::now();
    let first = Arc::new(AtomicUsize::new(0));
    let app = configure()
        .with_schedule(move |schedule, _| {
            schedule
                .call(move |records: Inject<Records>| {
                    let first = Arc::clone(&first);
                    async move {
                        let elapsed = started.elapsed().as_secs();
                        records.add(format!("slow:{elapsed}"));
                        let seconds = if first.fetch_add(1, Ordering::SeqCst) == 0 {
                            5
                        } else if elapsed == 9 {
                            3
                        } else {
                            0
                        };
                        tokio::time::sleep(std::time::Duration::from_secs(seconds)).await;
                    }
                })
                .every_two_seconds()
                .after(move |_: Event<TaskResult>, records: Inject<Records>| async move {
                    records.add(format!("after:{}", started.elapsed().as_secs()));
                });
            schedule
                .call(move |records: Inject<Records>| async move {
                    records.add(format!("fast:{}", started.elapsed().as_secs()));
                })
                .every_second();
        })
        .create();
    at(&app, "2026-10-05T12:00:50Z");
    app.command("schedule:run").await.assert_successful();
    assert_eq!(
        records(&app).await,
        [
            "slow:0", "after:5", "fast:5", "slow:5", "after:5", "fast:6", "slow:7", "after:7", "fast:7", "fast:8",
            "slow:9", "after:12",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn repeat_filters_recheck_injected_services_and_continue_after_skips_and_errors() {
    let checks = Arc::new(AtomicUsize::new(0));
    let reject = Arc::clone(&checks);
    let app = configure()
        .with_config(|config, _| config.app.name = "Scheduler".to_owned())
        .with_schedule(move |schedule, _| {
            schedule
                .call(|records: Inject<Records>| async move {
                    records.add("ran");
                })
                .every_two_seconds()
                .when(move |records: Inject<Records>| {
                    let attempt = checks.fetch_add(1, Ordering::SeqCst);
                    async move {
                        assert_eq!(laravel::config().app.name, "Scheduler");
                        records.add(format!("check:{attempt}"));
                        match attempt {
                            0 => Ok(false),
                            1 => Err(laravel::Error::msg(500, "filter failed")),
                            _ => Ok(true),
                        }
                    }
                })
                .skip(move |_: Inject<Records>| {
                    let attempt = reject.load(Ordering::SeqCst);
                    async move { attempt == 3 }
                })
                .on_success(|_: Event<TaskResult>, records: Inject<Records>| async move {
                    records.add("success");
                });
        })
        .create();
    at(&app, "2026-10-05T12:00:53Z");
    app.command("schedule:run").await.assert_exit_code(1);
    assert_eq!(
        records(&app).await,
        ["check:0", "check:1", "check:2", "check:3", "ran", "success"]
    );
}

#[tokio::test(start_paused = true)]
async fn task_failures_allow_later_repeats_but_no_attempt_starts_at_the_minute_boundary() {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = configure()
        .with_schedule(move |schedule, _| {
            schedule
                .call(move |records: Inject<Records>| {
                    let attempt = calls.fetch_add(1, Ordering::SeqCst);
                    async move {
                        records.add(format!("attempt:{attempt}"));
                        if attempt == 0 {
                            Err(laravel::Error::msg(500, "first attempt failed"))
                        } else {
                            Ok(())
                        }
                    }
                })
                .every_two_seconds()
                .on_failure(|_: Event<TaskResult>, records: Inject<Records>| async move {
                    records.add("failure");
                })
                .on_success(|_: Event<TaskResult>, records: Inject<Records>| async move {
                    records.add("success");
                });
        })
        .create();
    at(&app, "2026-10-05T12:00:56Z");
    app.command("schedule:run").await.assert_exit_code(1);
    assert_eq!(records(&app).await, ["attempt:0", "failure", "attempt:1", "success"]);
}

#[rstest::rstest]
#[case::seconds("* * * * * *")]
#[case::bad_minute("60 * * * *")]
#[case::bad_day("0 0 * * 8")]
#[case::zero_step("*/0 * * * *")]
#[case::timezone("0 0 * * * America/Chicago")]
fn invalid_cron_definitions_fail_startup_with_the_task_name(#[case] expression: &'static str) {
    let error = configure()
        .with_schedule(move |schedule, _| {
            schedule.call(|| async {}).name("invalid").cron(expression);
        })
        .try_create()
        .unwrap_err();
    assert!(matches!(error, StartupError::Schedule(_)));
    assert!(error.to_string().contains("invalid"));
}

#[test]
fn invalid_times_and_process_options_fail_at_startup() {
    let schedules: [fn(&mut laravel::schedule::Schedule); 5] = [
        |schedule| {
            schedule.call(|| async {}).daily_at("25:00");
        },
        |schedule| {
            schedule.call(|| async {}).between("00:00", "12:60");
        },
        |schedule| {
            schedule.call(|| async {}).send_output_to("out.txt");
        },
        |schedule| {
            schedule.command("missing");
        },
        |schedule| {
            schedule.command("schedule:run");
        },
    ];
    for schedule in schedules {
        assert!(
            configure()
                .with_schedule(move |tasks, _| {
                    schedule(tasks);
                })
                .try_create()
                .is_err()
        );
    }
}
