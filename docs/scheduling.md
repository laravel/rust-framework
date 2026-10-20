# Task scheduling

- [Introduction](#introduction)
- [Defining schedules](#defining-schedules)
- [Frequencies and constraints](#frequencies-and-constraints)
- [Running the scheduler](#running-the-scheduler)
- [Concurrent tasks](#concurrent-tasks)
- [Running on one runner](#running-on-one-runner)
    - [Shared cache requirements](#shared-cache-requirements)
    - [Stable task identities](#stable-definition-identities)
- [Preventing overlap](#preventing-overlap)
    - [Clearing stale locks](#clearing-stale-locks)
- [Sub-minute tasks](#sub-minute-tasks)
- [Output and hooks](#output-and-hooks)
- [Testing](#testing)
- [Current scope](#current-scope)
- [Events](#events)

<a name="introduction"></a>
## Introduction

In the past, you may have written a cron entry for every task you needed to run on your server. Then your schedule lives outside source control, and you have to SSH in to change it.

Laravel Omega's scheduler lets you define your schedule in your application's code. Your server needs only a single cron entry, which runs the `schedule:run` command every minute and starts whichever tasks are due.

<a name="defining-schedules"></a>
## Defining schedules

The skeleton defines its schedule in the `schedule` function of `src/console/mod.rs`, next to its commands, and registers it in `src/app.rs`:

```rust
Application::configure()
    .with_schedule(console::schedule)
```

You can schedule application commands, async callbacks, and external programs:

```rust
use laravel::{config::Config, schedule::Schedule};

pub(crate) fn schedule(schedule: &mut Schedule, _: &Config) {
    schedule.command("emails:send").args(["Taylor", "--force"]).daily_at("08:00");
    schedule.call(prune_recent_users).name("prune-recent-users").daily();
    schedule.exec("node").args(["scripts/report.js"]).hourly();
}
```

Callbacks are async functions or closures that return `()` or `laravel::Result<()>`. They can receive `Inject<T>` services, which the scheduler resolves when the task runs:

```rust
async fn prune_recent_users(users: Inject<UserRepository>) -> laravel::Result<()> {
    users.prune_recent().await
}
```

Each task runs in its own fresh application context, so configuration, services, URLs, and error reporting all work as usual. A task has no HTTP request or session.

`command` runs one of your registered commands in a new process of your application, with noninteractive input. Scheduling a command that isn't registered stops the application from starting. `exec` runs another program directly. In both cases, the scheduler passes `args` exactly as given, without a shell to interpret spaces, quotes, or `$`. For trusted shell scripts, use `shell`, which doesn't accept `args`:

```rust
schedule.shell("node scripts/report.js | gzip > storage/report.gz").daily();
```

Processes run in `config.app.base_path`, and relative program and output paths resolve against it. Callbacks shouldn't rely on the scheduler's working directory, so resolve application paths through configuration in callbacks.

<a name="scheduling-from-packages"></a>
#### Scheduling from packages

Packages can schedule tasks from a service provider's `register` method:

```rust
impl ServiceProvider for ReportsProvider {
    fn register(&self, app: &mut Registrar) {
        app.commands().add::<GenerateReport>();
        app.schedule().command("reports:generate").daily_at("06:00");
    }
}
```

Laravel Omega registers provider tasks before the application's, and every schedule callback receives the final configuration. Scheduling the same command twice adds a second task rather than replacing the first.

<a name="frequencies-and-constraints"></a>
## Frequencies and constraints

Tasks run every minute unless you choose another frequency:

| Method | Schedule |
| --- | --- |
| `cron("*/5 8-17 * * MON-FRI")` | A custom five-field cron expression |
| `every_second()`, `every_two_seconds()`, `every_five_seconds()` | Repeat within each eligible minute |
| `every_ten_seconds()`, `every_fifteen_seconds()`, `every_twenty_seconds()`, `every_thirty_seconds()` | Repeat within each eligible minute |
| `every_minute()` | Every minute |
| `every_two_minutes()`, `every_three_minutes()`, `every_four_minutes()` | Every few minutes, counting from zero |
| `every_five_minutes()`, `every_ten_minutes()`, `every_fifteen_minutes()`, `every_thirty_minutes()` | Every few minutes, counting from zero |
| `hourly()`, `hourly_at(17)` | Every hour, at minute zero or the given minute |
| `every_two_hours()`, `every_three_hours()`, `every_four_hours()`, `every_six_hours()` | Every few hours from midnight, at minute zero |
| `daily()`, `daily_at("13:00")` | Every day, at midnight or the given time |
| `twice_daily(1, 13)`, `twice_daily_at(1, 13, 15)` | At two hours, at minute zero or the given minute |
| `weekly()`, `weekly_on(1, "08:00")` | Sunday at midnight, or the given weekday and time |
| `monthly()`, `monthly_on(4, "15:00")` | The first day at midnight, or the given day and time |
| `days_of_month([1, 10, 20])` | The given days of the month, at midnight |
| `twice_monthly(1, 16, "13:00")` | Two days of the month, at the given time |
| `last_day_of_month("15:00")` | The month's last day, at the given time |
| `quarterly()`, `quarterly_on(4, "14:00")` | January, April, July, and October |
| `yearly()`, `yearly_on(6, 1, "17:00")` | January 1st at midnight, or the given month, day, and time |

You can refine a frequency with `at("13:00")`, which sets the hour and minute, and `days([0, 3])`, which sets the days of the week, counting Sunday as 0. `weekdays`, `weekends`, and `sundays` through `saturdays` are shortcuts for common days. Each method sets cron fields, so a later method that sets the same field wins:

```rust
schedule.command("reports:generate").weekly().mondays().at("13:00");
```

Cron expressions support lists, ranges, steps, month and weekday names, and the `L`, `W`, and `#` calendar expressions. They have exactly five fields, without seconds, years, aliases like `@daily`, or a timezone. As in standard cron, when both the day of the month and the day of the week are restricted, either one can match. `0 0 1 * MON` runs both on the first of the month and on every Monday.

<a name="timezones"></a>
#### Timezones

Every schedule runs in UTC, and Laravel Omega has no application or per-task timezone option. UTC has no daylight saving gaps or repeated hours, but a local time like midnight in Chicago isn't one fixed UTC hour all year. If you need a local time, schedule each possible UTC time and use a [`when` constraint](#additional-constraints) that converts to local time to pick the right one.

<a name="additional-constraints"></a>
#### Additional constraints

You can further limit when a task runs:

```rust
schedule.command("reports:generate")
    .hourly()
    .weekdays()
    .between("08:00", "17:00")
    .environments(["staging", "production"])
    .when(|| async { true })
    .skip(|| async { false });
```

`between` and `unless_between` take inclusive UTC times, and the window can span midnight, such as `23:00` to `04:00`. They compare the minute the scheduler started in, so a window ending at `04:00` includes the `04:00` run.

`when` and `skip` take async predicates that return `bool` or `laravel::Result<bool>` and can inject services. The task runs only if every `when` predicate passes and no `skip` predicate does.

Malformed expressions, malformed times, and unsupported option combinations stop the application from starting, with an error that names the task.

<a name="running-the-scheduler"></a>
## Running the scheduler

The scheduler comes with these commands:

```shell
cargo run -- schedule:list
cargo run -- schedule:list --json
cargo run -- schedule:run
cargo run -- schedule:work
```

On your server, add a single cron entry that runs your deployed application's `schedule:run` command every minute:

```cron
* * * * * cd /path/to/app && ./app schedule:run >> /dev/null 2>&1
```

`schedule:run` starts every task due in the current minute, in the order you defined them. Seconds don't matter, so running it at `12:00:47` still runs a task due at `12:00`. The scheduler doesn't catch up on missed minutes, and running the command twice in one minute runs its tasks twice, unless they use [`on_one_runner`](#running-on-one-runner).

When a task fails, whether it returns an error, exits with a nonzero status, or panics, the scheduler reports the failure without stopping the other tasks. If any task, constraint, or hook fails, `schedule:run` exits with status `1`. Event listener failures do not change the exit status. On SIGINT or SIGTERM, it stops starting new tasks and waits for running ones to finish. `--quiet` hides progress messages but not errors.

<a name="running-the-scheduler-locally"></a>
#### Running the scheduler locally

You usually won't add a cron entry on your local machine. Instead, run `schedule:work`, which starts a fresh `schedule:run` process at the top of every minute and shows its output until you stop it.

<a name="listing-tasks"></a>
#### Listing tasks

`schedule:list` shows every task with its next run time, without evaluating constraints or environment restrictions. `--json` emits a JSON list instead:

```json
[{"expression":"* * * * *","command":"probe","description":"probe","next_due_date":"2026-10-05 08:01:00 +00:00","next_due_date_human":"1 minute from now","timezone":"UTC","has_mutex":false,"repeat_seconds":null,"environments":[],"on_one_server":false}]
```

These fields need some explanation:

- `command` shows application commands with an `app` prefix, like `app emails:send 'Taylor' '--force'`. It shows callbacks by their function path, such as `app::console::prune`, or by the place where a closure was scheduled.
- `description` is the task's `name`, or `null`.
- `has_mutex` says whether the task's [overlap lock](#preventing-overlap) is currently held, and `on_one_server` says whether the task uses [`on_one_runner`](#running-on-one-runner).
- `repeat_seconds` is the interval of a [sub-minute task](#sub-minute-tasks), or `null`.

A task with no occurrence in the next four years makes `--json` fail rather than emit an empty date.

<a name="concurrent-tasks"></a>
## Concurrent tasks

Due tasks start in the order you defined them but run concurrently, so they can finish in any order. `schedule:run` waits for every task and its hooks before it exits.

When the tasks after one should wait for it to finish, mark it `sequential`:

```rust
schedule.command("reports:generate").hourly();
schedule.command("accounts:reconcile").hourly().sequential();
schedule.call(check_status).hourly();
```

Here, `check_status` waits for reconciliation to finish, but reconciliation doesn't wait for the report that started before it. If several steps must always run together, put them in one callback or command.

A task never runs twice at once within one `schedule:run`. If a sub-minute repeat comes due while the previous one is still running, the scheduler skips it rather than queuing it. To prevent overlap across invocations and servers, use [`without_overlapping`](#preventing-overlap).

The scheduler doesn't limit how many tasks run at once, so keep your database connections, memory, and external rate limits in mind. Move blocking or CPU-heavy callback work off the async runtime with the [task](tasks.md) APIs.

<a name="running-on-one-runner"></a>
## Running on one runner

When `schedule:run` runs on several servers, every server runs every task by default. `on_one_runner` makes sure that only one of them runs a task in each minute:

```rust
pub(crate) fn schedule(schedule: &mut Schedule, _: &Config) {
    schedule.use_cache("database");

    schedule.command("reports:generate").daily_at("02:00").on_one_runner();
    schedule.call(check_status).name("check-status").every_ten_seconds().on_one_runner();
}
```

A runner is one `schedule:run` invocation, whether competing invocations run on one server or several. The first invocation to reach a task takes an atomic [cache lock](cache.md#atomic-locks) for that task and minute, and runs it. The others skip the task and dispatch `ScheduledTaskSkipped`. A sub-minute task's repeats stay with the invocation that won the minute. A task skipped by its constraints doesn't claim the minute.

The claim lasts an hour and isn't released when the task finishes, so a late invocation can't run the task again for that minute. If the winner crashes, no other invocation takes over its remaining repeats, but the next minute is a fresh election.

> [!WARNING]
> `on_one_runner` doesn't stop a long task from overlapping the next minute's run. Use [`without_overlapping`](#preventing-overlap) for that. Neither method guarantees exactly one run. A lost cache or an expired lock can allow another run.

<a name="shared-cache-requirements"></a>
### Shared cache requirements

Elections use the default cache store, or the store you select with `schedule.use_cache`, which applies to the whole schedule, including packages' tasks.

Every server must use the same shared store and cache prefix, with synchronized clocks and the same schedule. The `database` store works once you've created its [lock table](cache.md#the-database-lock-table). The `memory` store coordinates only within one application, and `null` doesn't coordinate at all. Avoid a `failover` store over independent backends too, because servers that fail over differently can both win.

If the store is missing, doesn't support locks, or fails, the task fails safely. It doesn't run, the scheduler dispatches `ScheduledTaskFailed`, and `schedule:run` exits with status `1`. Other tasks still run, and a later repeat may try again.

<a name="stable-definition-identities"></a>
### Stable task identities

Servers recognize a task by its name, cron expression, repeat interval, kind, and the exact command and arguments it runs. Callbacks that use `on_one_runner` or `without_overlapping` must have a `name`, because a Rust function's type name isn't stable across builds. Give differently parameterized callbacks different names:

```rust
for account in [42, 84] {
    schedule.call(move || async move {
        tracing::info!(account, "Checking account");
    }).name(format!("check-account-{account}")).hourly().on_one_runner();
}
```

Identical tasks share their claims, so a `name` also tells otherwise identical commands apart. Keep names and schedules consistent across servers. If a task's identity changes during a deployment, old and new servers elect it separately.

<a name="preventing-overlap"></a>
## Preventing overlap

By default, a task runs even if its previous run is still going. `without_overlapping` skips a run while an earlier one is still in progress, across minutes and servers:

```rust
schedule.command("reports:generate").every_minute().without_overlapping();

use laravel::time::ToSpan;
schedule.call(sync_accounts)
    .name("sync-accounts")
    .every_minute()
    .without_overlapping_for(10.minutes());
```

The lock expires after 24 hours unless you choose another duration with `without_overlapping_for`, and the scheduler never renews it. Choose a duration longer than the task's longest run, including its hooks. If the lock expires mid-run, another run can start, and a crash leaves the lock in place until it expires.

The lock uses the same store and [task identity](#stable-definition-identities) as `on_one_runner`, and the scheduler holds it through the task's hooks. A run that the lock skips dispatches `ScheduledTaskSkipped` and runs no hooks. If the cache fails, the task fails rather than running unprotected.

The two methods work together. `on_one_runner` picks one invocation per minute, and `without_overlapping` makes sure that run doesn't overlap a previous one:

```rust
schedule.command("reports:generate")
    .every_minute()
    .on_one_runner()
    .without_overlapping();
```

<a name="clearing-stale-locks"></a>
### Clearing stale locks

If a crash leaves a task's overlap lock behind, the `schedule:clear-cache` command releases the locks of every task that uses `without_overlapping`, in the schedule's cache store. It leaves other cached values, other locks, and `on_one_runner` claims alone:

```sh
cargo run -- schedule:clear-cache
```

> [!WARNING]
> Use this command for recovery, not as a routine deployment step. It can release a lock that a running task still holds, which allows overlap, and it doesn't stop running tasks.

<a name="sub-minute-tasks"></a>
## Sub-minute tasks

Cron's smallest unit is a minute, but you can run a task as often as every second:

```rust
schedule.call(check_status).name("check-status").every_ten_seconds().weekdays();
```

The cron expression still chooses the eligible minutes, and the interval repeats the task within them. Calendar methods can narrow those minutes further, so `every_ten_seconds().hourly()` repeats during the first minute of every hour.

When any due task repeats, `schedule:run` stays alive until the end of the minute. Intervals count from when the command started, so starting at `12:00:23` runs an `every_ten_seconds` task right away, then around `:33`, `:43`, and `:53`. Each repeat checks the task's `when` and `skip` constraints again.

Repeats are best-effort. The scheduler skips a repeat that comes due while the previous run is still going, and never catches up on missed repeats. No new repeats start after the minute ends, though running ones finish normally. On SIGINT or SIGTERM, the scheduler stops starting repeats right away.

Keep sub-minute tasks short, and use [`on_one_runner`](#running-on-one-runner) when several servers run the scheduler.

For work that repeats inside each server process, such as flushing view counts buffered in memory, use a [tick](tasks.md#ticks) instead. Ticks run inside `serve` and need no cron entry.

> [!NOTE]
> Laravel Omega has no `schedule:interrupt` command yet. When you deploy, signal old scheduler processes directly, or let their minute run out.

<a name="output-and-hooks"></a>
## Output and hooks

The scheduler discards a process's output by default. `send_output_to` writes its stdout and stderr to a file, and `append_output_to` appends them to one. Create the file's directory first, and give concurrent tasks separate files so their output doesn't interleave. The scheduler doesn't capture callback output, so use logging in callbacks instead.

You can run code before a task with `before`, and after it with `after`, `on_success`, and `on_failure`:

```rust
use laravel::{event::Event, schedule::TaskResult};

schedule.command("reports:generate")
    .daily()
    .send_output_to("storage/logs/reports.log")
    .before(|| async { tracing::info!("generating report"); })
    .after(|result: Event<TaskResult>| async move {
        tracing::info!(duration = ?result.duration, "report execution complete");
    })
    .on_failure(|result: Event<TaskResult>| async move {
        tracing::error!(error = ?result.error, output = ?result.output, "report failed");
    });
```

`before` hooks take the same arguments as callbacks. The other hooks take an `Event<TaskResult>` and can inject services too. The `TaskResult` holds the `task`, its `exit_code`, `error`, `duration`, and `output` path. The `exit_code` is absent for errors and signals. The scheduler doesn't keep output in memory, so read the output file if you need it.

A failing `before` hook stops the task from running and counts as a failure. Completion hooks run in order even after failures, and the scheduler reports one hook's error without stopping the next hook. Skipped tasks don't run hooks.

<a name="testing"></a>
## Testing

You can test your schedule with [time travel](testing.md#time-travel) and the console test client:

```rust
use laravel::{testing::MakesConsoleRequests, time::Timestamp};

app.travel_to("2026-10-05T08:00:47Z".parse::<Timestamp>().unwrap());
app.command("schedule:run").await.assert_successful();
app.command("schedule:list --json").await.assert_successful();
```

Callbacks and external programs run normally. Scheduled application commands run in the test's own process rather than launching a new one, and their output is still written to any output file.

Time travel picks the minute `schedule:run` starts in, but doesn't advance sub-minute repeats. To test repeats without waiting, enable Tokio's `test-util` feature in your dev dependencies and use `#[tokio::test(start_paused = true)]`, which skips idle timers.

<a name="current-scope"></a>
## Current scope

The scheduler doesn't support `run_in_background`, URL pinging, or emailing output yet. It also has no pause command, no interrupt command, and no maintenance mode integration. For long-running work, dispatch a queued job from a scheduled callback once a queue integration is available.

`task::background` and `event::dispatch_background` are best-effort, in-process work rather than durable queues. `schedule:run` [waits for them](console.md#background-work) after its tasks finish, for up to `SERVER_SHUTDOWN_TIMEOUT`, then cuts them off.

<a name="lifecycle-events"></a>
<a name="events"></a>
## Events

The scheduler dispatches [events](events.md) from `laravel::schedule::events` as tasks run:

| Event | Dispatched when |
| --- | --- |
| `ScheduledTaskStarting` | A task starts, with its `task: TaskInfo` |
| `ScheduledTaskFinished` | A task and its hooks finish, with its `result: TaskResult` |
| `ScheduledTaskSkipped` | A due task is skipped by a constraint, a lost election, or an overlap lock |
| `ScheduledTaskFailed` | A task, constraint, cache lock, or hook fails, with its `result: TaskResult` |

Register listeners through `with_events`:

```rust
use laravel::Application;
use laravel::event::Event;
use laravel::schedule::events::ScheduledTaskFailed;

let app = Application::configure().with_events(|events, _| {
	events.listen(|event: Event<ScheduledTaskFailed>| async move {
		tracing::error!(task = %event.result.task.name, error = ?event.result.error, "Scheduled task failed");
	});
}).create();
```

A failed task dispatches `ScheduledTaskFinished` and then `ScheduledTaskFailed`. A constraint or election failure dispatches only `ScheduledTaskFailed`. Tasks excluded by their environment or calendar dispatch nothing.

Listeners are awaited in registration order. Laravel Omega reports each listener error or unwinding panic and continues with later listeners, without changing task results or the exit status of `schedule:run`. Listener latency delays the caller, and cancellation can interrupt delivery. While a task runs, its description is available to logs as the `scheduled_task` [context](context.md) value.

These notifications follow the [built-in event contract](events.md#built-in-events). They ignore event-level and listener-level after-commit deferral, even when the surrounding transaction later rolls back. Use task hooks, rather than event listeners, to control execution.
