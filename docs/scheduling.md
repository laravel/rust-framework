# Task Scheduling

- [Introduction](#introduction)
- [Defining Schedules](#defining-schedules)
    - [Scheduling Commands](#scheduling-commands)
    - [Scheduling Closures](#scheduling-closures)
    - [Schedule Frequency Options](#schedule-frequency-options)
    - [Time Zones](#time-zones)
    - [Conditions and Environments](#conditions-and-environments)
    - [Preventing Task Overlaps](#preventing-task-overlaps)
    - [Background Tasks](#background-tasks)
    - [Scheduling From Packages](#scheduling-from-packages)
- [Running the Scheduler](#running-the-scheduler)
    - [Running the Scheduler Locally](#running-the-scheduler-locally)
    - [Stopping Gracefully](#stopping-gracefully)
    - [Running on Laravel Cloud](#running-on-laravel-cloud)
    - [Running From Cron](#running-from-cron)
- [Failures](#failures)
- [Listing Tasks](#listing-tasks)
- [Testing the Schedule](#testing-the-schedule)

<a name="introduction"></a>
## Introduction

As in PHP Laravel, you describe your application's scheduled tasks in code, rather than in a crontab entry for each one. A single process, `schedule:work`, runs them as they come due:

```rust
Application::configure()
    .with_schedule(|schedule, _config| {
        schedule.command("emails:digest").daily_at("8:00");
        schedule.call(prune_sessions).hourly();
    })
```

`with_schedule` is PHP Laravel's `withSchedule` in `bootstrap/app.php`, and `schedule` is the `Schedule` it receives. The schedule is part of your application's binary, so it's versioned and deployed with your code.

<a name="defining-schedules"></a>
## Defining Schedules

Add tasks in `src/app.rs`. When the schedule grows past a few lines, give it a function of its own, as the route files do, such as `src/schedule.rs`:

```rust
use laravel::config::Config;
use laravel::schedule::Schedule;

pub fn schedule(schedule: &mut Schedule, _config: &Config) {
    schedule.command("emails:digest").daily_at("8:00");
    schedule.command("reports:send --force").weekdays().hourly();
}
```

```rust
Application::configure()
    .with_schedule(schedule::schedule)
```

The schedule is fixed once the application is created. A mistake, such as an unknown command, a time that isn't one or an invalid cron expression, stops the application from starting, listing every problem in the schedule, so your tests catch it.

<a name="scheduling-commands"></a>
### Scheduling Commands

`command` schedules a registered [console command](console.md), with its arguments as you'd type them after `cargo run --`:

```rust
schedule.command("emails:send 42 --queue=high").daily();
```

Arguments are quoted as in a shell, without running one. The command and its arguments are checked when the application starts: an unregistered command or an argument it doesn't accept is a startup error.

Each run gets a fresh [application context](context.md) and runs without interaction, so prompts use their defaults. A command's output is discarded. A returned error, a panic or a status other than `0` is a [failure](#failures).

<a name="scheduling-closures"></a>
### Scheduling Closures

`call` schedules an async closure or function. Like an [event listener](events.md), it takes up to fifteen `Inject<T>` services and returns `()` or `laravel::Result<()>`:

```rust
use laravel::container::Inject;

schedule
    .call(|sessions: Inject<Sessions>| async move { sessions.prune().await })
    .hourly();
```

Named functions work too, and keep `src/app.rs` short:

```rust
async fn prune_sessions(sessions: Inject<Sessions>) -> laravel::Result<()> {
    sessions.prune().await
}

schedule.call(prune_sessions).hourly().name("prune-sessions");
```

Each run gets a fresh application context, so `laravel::config`, `laravel::resolve` and `laravel::once` work, and `once` memoizes for that run only.

Tasks are named for listings, output and tests: a command by its command line, and a closure by where it was scheduled, such as `Closure at src/app.rs:14`. Use `name` to give a task a name of your own, and `description` to describe it in `schedule:list`.

<a name="schedule-frequency-options"></a>
### Schedule Frequency Options

A task runs every minute until you say otherwise:

| Method | Runs |
| --- | --- |
| `.cron("* * * * *")` | On a cron expression's schedule |
| `.every_minute()` | Every minute |
| `.every_two_minutes()` | Every two minutes |
| `.every_three_minutes()` | Every three minutes |
| `.every_four_minutes()` | Every four minutes |
| `.every_five_minutes()` | Every five minutes |
| `.every_ten_minutes()` | Every ten minutes |
| `.every_fifteen_minutes()` | Every fifteen minutes |
| `.every_thirty_minutes()` | Every thirty minutes |
| `.hourly()` | Every hour, on the hour |
| `.hourly_at(17)` | Every hour, at 17 minutes past |
| `.daily()` | Every day at midnight |
| `.daily_at("13:00")` | Every day at 13:00 |
| `.twice_daily(1, 13)` | Every day at 1:00 and 13:00 |
| `.weekly()` | Every Sunday at midnight |
| `.weekly_on(Weekday::Monday, "8:00")` | Every Monday at 8:00 |
| `.monthly()` | On the first day of every month, at midnight |
| `.monthly_on(4, "15:00")` | On the 4th of every month at 15:00 |
| `.last_day_of_month("15:00")` | On the last day of every month at 15:00 |
| `.quarterly()` | On the first day of every quarter, at midnight |
| `.yearly()` | On the first day of every year, at midnight |

Frequencies combine with constraints on the day of the week:

| Method | Runs only |
| --- | --- |
| `.weekdays()` | Monday to Friday |
| `.weekends()` | Saturday and Sunday |
| `.mondays()` to `.sundays()` | On that day |
| `.days([Weekday::Monday, Weekday::Friday])` | On those days |
| `.between("9:00", "17:00")` | Between two times of day |
| `.unless_between("23:00", "4:00")` | Outside two times of day |

`Weekday` is `laravel::time::civil::Weekday`. Each frequency sets fields of the task's cron expression, so they chain in any order, as in PHP Laravel:

```rust
// Every weekday at 8:30: `30 8 * * 1-5`.
schedule.command("reports:send").weekdays().daily_at("8:30");

// Every fifteen minutes during office hours.
schedule.command("orders:sync").every_fifteen_minutes().between("9:00", "17:00");
```

Times of day are written `"13:00"` or `"8:30"`. Windows include both of their times, and one that ends before it starts, such as `"22:00"` to `"6:00"`, runs overnight.

`monthly_on(31, ..)` skips months without a 31st, as cron does. For the end of every month, use `last_day_of_month`.

#### Cron Expressions

`cron` takes the five fields every cron uses, for the minute, hour, day of the month, month and day of the week:

```rust
schedule.command("reports:send").cron("*/15 9-17 * * MON-FRI");
```

Fields take lists (`1,15`), ranges (`9-17`), steps (`*/15`, or `5/15` from 5), and names for months and days (`JAN`, `MON`). `0` and `7` are both Sunday. `L` in the day of the month is its last day. When both the day of the month and the day of the week are given, a day matching either runs, as in every cron; when either starts with `*`, as in `*/2`, a day must match both. The macros `@yearly`, `@annually`, `@monthly`, `@weekly`, `@daily`, `@midnight` and `@hourly` stand for their usual expressions. Expressions that can never run, such as February 30th, are startup errors.

<a name="time-zones"></a>
### Time Zones

Tasks run in your application's timezone, `APP_TIMEZONE`, unless they say otherwise:

```rust
schedule.command("reports:send").daily_at("9:00").timezone("America/Chicago");
```

Where daylight saving time applies, tasks fall into two kinds, as in Vixie cron, though skipped times are handled differently:

- **A task at a fixed time**, whose minute and hour are both given, such as `daily_at("2:30")`, runs once a day. When clocks go back and a time happens twice, it runs the first time. When clocks go forward past it, it runs that much later: on the night New York skips from 2:00 to 3:00, a 2:30 task runs at 3:30, the way Jiff resolves a time in the gap. Vixie cron would run it at 3:00, right after the jump.
- **Every other task**, such as `every_five_minutes()` or `hourly_at(30)`, runs at the real minutes that match: twice through a repeated hour, since those minutes happen twice, and not at all through a skipped hour, since those never happen.

So a daily task is never skipped or doubled, and an hourly one keeps running every hour. You may still prefer to schedule tasks outside the hours when clocks change, or in `UTC`.

<a name="conditions-and-environments"></a>
### Conditions and Environments

`when` runs a task only when a condition is true, and `skip` skips it when one is. Conditions are checked just before the task runs, in its application context, so they can use `laravel::config` and `laravel::resolve`:

```rust
schedule
    .command("emails:digest")
    .daily()
    .when(|| laravel::resolve::<Settings>().digests_enabled());
```

`environments` limits a task to the environments named by `APP_ENV`:

```rust
schedule.command("backups:run").daily().environments(["production", "staging"]);
```

Since the schedule is built with the final configuration, you can also decide in code whether to schedule a task at all:

```rust
.with_schedule(|schedule, config| {
    if config.app.env.is_production() {
        schedule.command("backups:run").daily();
    }
})
```

<a name="preventing-task-overlaps"></a>
### Preventing Task Overlaps

Each minute's tasks run independently of the minute before, so a slow task can still be running when it comes due again. `without_overlapping` skips the new run instead:

```rust
schedule.command("feeds:import").every_minute().without_overlapping();
```

This works within one process: `schedule:work`, where it matters most, since its minutes can overlap. It doesn't coordinate separate processes, such as `schedule:run` started by cron each minute, or `schedule:work` on several servers. Locks across processes and servers, PHP Laravel's `withoutOverlapping` with a cache and `onOneServer`, will follow once Laravel Omega has a cache. Until then, run one scheduler.

<a name="background-tasks"></a>
### Background Tasks

A minute's tasks run one after another, in the order they were scheduled, as in PHP Laravel. `run_in_background` lets a task run alongside the others instead:

```rust
schedule.command("analytics:report").daily().run_in_background();
schedule.command("emails:digest").daily();
```

Running one at a time keeps a minute's work predictable: tasks that depend on each other run in order, and a busy minute doesn't start every task at once. A slow task delays the tasks after it in the same minute, but never the next minute's.

`schedule:run` waits for background tasks before it exits.

<a name="scheduling-from-packages"></a>
### Scheduling From Packages

Packages schedule their tasks in their [service provider's](providers.md) `schedule` hook, which takes the same arguments as `with_schedule`:

```rust
use laravel::schedule::Schedule;

fn schedule(&self, schedule: &mut Schedule, _config: &Config) {
    schedule.command("inspire").hourly();
}
```

Every provider's hook runs after every command is registered, then the application's `with_schedule` callbacks run.

<a name="running-the-scheduler"></a>
## Running the Scheduler

`schedule:work` runs the scheduler: it wakes at the start of every minute and runs the tasks due then, until it's stopped:

```shell
cargo run -- schedule:work
```

It wakes at each minute's boundary by the clock, rather than sleeping a minute at a time, so it doesn't drift. Each minute's tasks run in a task of their own, so a task that takes longer than a minute doesn't hold up the next minute. If the machine sleeps through some minutes, their tasks are skipped, as cron would; the scheduler carries on from the current minute.

A deployed application runs its binary directly, such as `./target/release/app schedule:work`. Run one scheduler for the application, alongside its web server.

<a name="running-the-scheduler-locally"></a>
### Running the Scheduler Locally

Run `cargo run -- schedule:work` in a terminal of its own, next to `cargo run`. It prints each task as it starts and finishes:

```text
Running scheduled tasks every minute. Press Ctrl+C to stop.
2026-10-07 14:30:00 Running [emails:digest]
[emails:digest] finished in 0.42s
```

<a name="stopping-gracefully"></a>
### Stopping Gracefully

On Ctrl+C or `SIGTERM`, `schedule:work` starts no more tasks, including the rest of the current minute's, and gives running ones time to finish, as the server does for requests in progress. It waits up to `SERVER_SHUTDOWN_TIMEOUT` seconds, 20 by default, for running tasks and [background events](events.md#background-dispatch), then cancels what's left and exits. A second Ctrl+C or `SIGTERM` cancels running tasks and exits at once. Keep the timeout below your process manager's grace period.

<a name="running-on-laravel-cloud"></a>
### Running on Laravel Cloud

On [Laravel Cloud](https://cloud.laravel.com), run the scheduler as a **background process**: an always-on process on your environment's app or worker cluster. Cloud deploys your release binary to `/var/www/bin`, named after the `[package]` in your `Cargo.toml`, and leaves the `target` directory behind, so add the process with that path:

```shell
/var/www/bin/my-app schedule:work
```

The process shares the web server's container and files, but not its memory. Cloud keeps the process running and restarts it if it exits. When Cloud stops it, such as for a deploy, the `SIGTERM` it sends lets running tasks [finish](#stopping-gracefully) first. Run it on one instance only, since tasks aren't yet coordinated across servers.

For a cron-style setup elsewhere, run [`schedule:run`](#running-from-cron) every minute instead.

<a name="running-from-cron"></a>
### Running From Cron

Where a long-running process doesn't fit, `schedule:run` runs the tasks due in the current minute, once, then exits. Start it every minute from cron, as PHP Laravel applications do:

```shell
* * * * * cd /path-to-your-project && ./target/release/app schedule:run >> /dev/null 2>&1
```

Each run is a separate process, so `without_overlapping` doesn't apply between them.

<a name="failures"></a>
## Failures

A task fails when it returns an error, panics or, for a command, exits with a status other than `0`. A failure never stops the other tasks or the scheduler. It's printed and [reported](errors.md#reporting-errors) through your application's exception handler, so its reporters, such as an error tracker, receive it:

```text
[emails:digest] failed after 0.10s: The mail server refused the connection
```

Following the exception handler's policy, errors with a server status are reported, and those with a client status, such as `abort(404)`, are printed only. `schedule:run` exits with status `0` after failures, as in PHP Laravel.

<a name="listing-tasks"></a>
## Listing Tasks

`schedule:list` shows every task, its cron expression and when it's next due, in the application's timezone:

```shell
cargo run -- schedule:list
```

```text
┌─────────────────────────────┬───────────────┬────────────────────────────────────┐
│ Expression                  ┆ Task          ┆ Next Due                           │
╞═════════════════════════════╪═══════════════╪════════════════════════════════════╡
│ 0 8 * * *                   ┆ emails:digest ┆ 2026-10-08 08:00 UTC (in 17 hours) │
│ 0 9 * * * (America/Chicago) ┆ reports:send  ┆ 2026-10-08 14:00 UTC (in 23 hours) │
└─────────────────────────────┴───────────────┴────────────────────────────────────┘
```

A task in another timezone shows it after its expression. The next due time accounts for time windows, but not `when` and `skip` conditions, which are only known when the task comes due.

<a name="testing-the-schedule"></a>
## Testing the Schedule

`app.schedule()` returns the application's schedule. With [time travel](testing.md#time-travel), assert what's due at a given time:

```rust
use laravel::time::civil;

#[laravel::test]
async fn reports_go_out_on_weekday_mornings(app: Application) -> laravel::Result<()> {
    app.travel_to(civil::date(2026, 10, 5).at(8, 30, 0, 0).in_tz("America/Chicago")?);
    app.schedule().assert_due("reports:send");

    app.travel_to(civil::date(2026, 10, 10).at(8, 30, 0, 0).in_tz("America/Chicago")?);
    app.schedule().assert_not_due("reports:send");
    Ok(())
}
```

`assert_scheduled`, `assert_due` and `assert_not_due` find tasks by name, by command line, or by command name, and fail when no task matches. A task is due when its expression, environments and time windows match, and its `when` and `skip` conditions pass. `due()` returns those tasks, and `tasks()` every task. Each task's `is_due` and `next_due` take an explicit time.

Due checks read the application's clock, the one time travel moves, so they need the application's context: `#[laravel::test]` supplies it, and `app.scope(..)` does in other tests. Outside it, they panic rather than silently reading the system's clock.

To run the tasks themselves, run `schedule:run` with [`MakesConsoleRequests`](console.md#testing-commands) at a traveled time:

```rust
use laravel::testing::MakesConsoleRequests;

app.travel_to(civil::date(2026, 10, 5).at(8, 30, 0, 0).in_tz("America/Chicago")?);
app.command("schedule:run")
    .await
    .assert_successful()
    .assert_error_output_contains("Running [reports:send]");
```

`schedule:work` waits for a stop signal: test it with `sends_signal(Signal::Interrupt)`, and test what its tasks do with `schedule:run`.
