# Task Scheduling

- [Introduction](#introduction)
- [Defining Schedules](#defining-schedules)
- [Frequencies and Constraints](#frequencies-and-constraints)
- [Running the Scheduler](#running-the-scheduler)
- [Concurrent Tasks](#concurrent-tasks)
- [Running on One Runner](#running-on-one-runner)
    - [Shared Cache Requirements](#shared-cache-requirements)
    - [Stable Task Identities](#stable-definition-identities)
- [Preventing Overlap](#preventing-overlap)
    - [Clearing Stale Locks](#clearing-stale-locks)
- [Sub-Minute Tasks](#sub-minute-tasks)
- [Output and Hooks](#output-and-hooks)
- [Lifecycle Events](#lifecycle-events)
- [Testing](#testing)
- [Current Scope](#current-scope)

<a name="introduction"></a>
## Introduction

In the past, you may have written a cron entry for every task you needed to run on your server. That quickly becomes a pain, since your schedule is no longer in source control and you have to SSH in to change it.

Laravel Omega's scheduler lets you define your schedule fluently in your application's code. You only need a single cron entry on your server, which runs the `schedule:run` command every minute and executes whichever tasks are due.

<a name="defining-schedules"></a>
## Defining Schedules

The skeleton defines its schedule in the `schedule` function of `src/console/mod.rs`, which `src/app.rs` registers alongside your commands:

```rust
Application::configure()
    .with_commands(console::commands)
    .with_schedule(console::schedule)
```

You may schedule application commands, async callbacks, and external programs:

```rust
use laravel::{config::Config, schedule::Schedule};

pub(crate) fn schedule(schedule: &mut Schedule, _: &Config) {
    schedule.command("emails:send").args(["Taylor", "--force"]).daily_at("08:00");
    schedule.call(prune_recent_users).name("prune-recent-users").daily();
    schedule.exec("node").args(["scripts/report.js"]).hourly();
}
```

Callbacks are async functions or closures returning `()` or `laravel::Result<()>`. They may receive `Inject<T>` services, resolved when the task runs:

```rust
async fn prune_recent_users(users: Inject<UserRepository>) -> laravel::Result<()> {
    users.prune_recent().await
}
```

Each task runs in its own fresh application context, so configuration, services, URLs and error reporting all work as usual. There's no HTTP request or session, of course.

`command` runs one of your registered commands in a new process of your application, with noninteractive input. Scheduling a command that isn't registered stops the application from starting. `exec` runs another program directly. In both cases, `args` are passed exactly as given, without a shell interpreting spaces, quotes or `$`. For trusted shell scripts, use `shell`, which doesn't accept `args`:

```rust
schedule.shell("node scripts/report.js | gzip > storage/report.gz").daily();
```

Processes run in `config.app.base_path`, and relative program and output paths resolve against it. Callbacks shouldn't rely on the scheduler's working directory, so resolve application paths through configuration.

<a name="scheduling-from-packages"></a>
#### Scheduling From Packages

Packages may schedule tasks from a service provider's `register` method:

```rust
impl ServiceProvider for ReportsProvider {
    fn register(&self, app: &mut Registrar) {
        app.commands().add::<GenerateReport>();
        app.schedule().command("reports:generate").daily_at("06:00");
    }
}
```

Provider tasks are registered before the application's, and every schedule callback receives the final configuration. Scheduling the same command twice adds a second task rather than replacing the first.

<a name="frequencies-and-constraints"></a>
## Frequencies and Constraints

Tasks run every minute unless you say otherwise. There are plenty of frequencies to choose from:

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
| `quarterly()`, `quarterly_on(4, "14:00")` | January, April, July and October |
| `yearly()`, `yearly_on(6, 1, "17:00")` | January 1st at midnight, or the given month, day and time |

You may refine a frequency with `at("13:00")`, which sets the hour and minute, and `days([0, 3])`, which sets the days of the week, counting Sunday as 0. `weekdays`, `weekends`, and `sundays` through `saturdays` are handy shortcuts. Each method sets cron fields, so a later method setting the same field wins:

```rust
schedule.command("reports:generate").weekly().mondays().at("13:00");
```

Cron expressions support lists, ranges, steps, month and weekday names, and the `L`, `W` and `#` calendar expressions. They have exactly five fields, without seconds, years, aliases like `@daily`, or a timezone. As in standard cron, when both the day of the month and the day of the week are restricted, either may match: `0 0 1 * MON` runs on the first of the month **and** every Monday.

<a name="timezones"></a>
#### Timezones

Every schedule runs in UTC, and there's no application or per-task timezone option. That spares you daylight saving gaps and repeated hours, but a local time like midnight in Chicago isn't one fixed UTC hour all year. If you need one, schedule each possible UTC time and use a [`when` constraint](#additional-constraints) that converts to local time to pick the right one.

<a name="additional-constraints"></a>
#### Additional Constraints

You may further limit when a task runs:

```rust
schedule.command("reports:generate")
    .hourly()
    .weekdays()
    .between("08:00", "17:00")
    .environments(["staging", "production"])
    .when(|| async { true })
    .skip(|| async { false });
```

`between` and `unless_between` take inclusive UTC times, and may span midnight, such as `23:00` to `04:00`. They compare the minute the scheduler started in, so a window ending at `04:00` includes the `04:00` run.

`when` and `skip` take async predicates returning `bool` or `laravel::Result<bool>`, which may inject services. The task runs only if every `when` predicate passes and no `skip` predicate does.

Malformed expressions, times and unsupported option combinations stop the application from starting, with an error naming the task.

<a name="running-the-scheduler"></a>
## Running the Scheduler

The scheduler comes with a few commands:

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

`schedule:run` starts every task due in the current minute, in the order you defined them. Seconds don't matter, so running it at `12:00:47` still runs a task due at `12:00`. Missed minutes aren't caught up, and running the command twice in one minute runs its tasks twice, unless they use [`on_one_runner`](#running-on-one-runner).

A failing task, whether it returns an error, exits with a nonzero status or panics, is reported without stopping the others. If any task, constraint, hook or event listener fails, `schedule:run` exits with status `1`. On SIGINT or SIGTERM, it stops starting new tasks and waits for running ones to finish. `--quiet` hides progress messages but not errors.

<a name="running-the-scheduler-locally"></a>
#### Running the Scheduler Locally

You typically won't add a cron entry on your local machine. Instead, run `schedule:work`, which starts a fresh `schedule:run` process at the top of every minute and shows its output until you stop it.

<a name="listing-tasks"></a>
#### Listing Tasks

`schedule:list` shows every task with its next run time, without evaluating constraints or environment restrictions. `--json` emits the same format as Laravel Classic's `schedule:list --json`:

```json
[{"expression":"* * * * *","command":"probe","description":"probe","next_due_date":"2026-10-05 08:01:00 +00:00","next_due_date_human":"1 minute from now","timezone":"UTC","has_mutex":false,"repeat_seconds":null,"environments":[],"on_one_server":false}]
```

A few fields to know:

- `command` shows application commands with an `app` prefix, like `app emails:send 'Taylor' '--force'`, and callbacks by their function path, such as `app::console::prune`, or by where a closure was scheduled.
- `description` is the task's `name`, or `null`.
- `has_mutex` says whether the task's [overlap lock](#preventing-overlap) is currently held, and `on_one_server` whether it uses [`on_one_runner`](#running-on-one-runner).
- `repeat_seconds` is the interval of a [sub-minute task](#sub-minute-tasks), or `null`.

A task with no occurrence in the next four years makes `--json` fail rather than emit an empty date.

<a name="concurrent-tasks"></a>
## Concurrent Tasks

Due tasks start in the order you defined them, but run concurrently, so they may finish in any order. `schedule:run` waits for every task and its hooks before it exits.

When the tasks after one should wait for it to finish, mark it `sequential`:

```rust
schedule.command("reports:generate").hourly();
schedule.command("accounts:reconcile").hourly().sequential();
schedule.call(check_status).hourly();
```

Here, `check_status` waits for reconciliation to finish, but reconciliation doesn't wait for the report that started before it. If several steps must always run together, put them in one callback or command.

A task never runs twice at once within one `schedule:run`. A sub-minute repeat that comes due while the previous one is still running is skipped rather than queued. To prevent overlap across invocations and servers, use [`without_overlapping`](#preventing-overlap).

There's no limit on how many tasks run at once, so keep your database connections, memory and external rate limits in mind. Move blocking or CPU-heavy callback work off the async runtime with the [task](tasks.md) APIs.

<a name="running-on-one-runner"></a>
## Running on One Runner

When `schedule:run` runs on several servers, every server would normally run every task. `on_one_runner` makes sure only one of them runs a task in each minute:

```rust
pub(crate) fn schedule(schedule: &mut Schedule, _: &Config) {
    schedule.use_cache("database");

    schedule.command("reports:generate").daily_at("02:00").on_one_runner();
    schedule.call(check_status).name("check-status").every_ten_seconds().on_one_runner();
}
```

A runner is one `schedule:run` invocation, whether competing invocations run on one server or several. The first to reach a task takes an atomic [cache lock](cache.md#atomic-locks) for that task and minute, and runs it. The others skip it, dispatching `ScheduledTaskSkipped`. A sub-minute task's repeats stay with the invocation that won the minute. A task skipped by its constraints doesn't claim the minute.

The claim lasts an hour and isn't released when the task finishes, so a late invocation can't run the task again for that minute. If the winner crashes, no one takes over its remaining repeats, but the next minute is a fresh election.

> [!WARNING]
> `on_one_runner` doesn't stop a long task from overlapping the next minute's run. Use [`without_overlapping`](#preventing-overlap) for that. Neither is an exactly-once guarantee: losing the cache, or a lock expiring, can allow another run.

<a name="shared-cache-requirements"></a>
### Shared Cache Requirements

Elections use the default cache store, or the store you select with `schedule.use_cache`, which applies to the whole schedule, including packages' tasks.

Every server must use the same shared store and cache prefix, with synchronized clocks and the same schedule. The `database` store works well once you've created its [lock table](cache.md#the-database-lock-table). The `memory` store only coordinates within one application, and `null` doesn't coordinate at all. Avoid a `failover` store over independent backends too, since servers that fail over differently can both win.

If the store is missing, doesn't support locks, or fails, the task fails safely: it doesn't run, `ScheduledTaskFailed` is dispatched, and `schedule:run` exits with status `1`. Other tasks still run, and a later repeat may try again.

<a name="stable-definition-identities"></a>
### Stable Task Identities

Servers recognize a task by its name, cron expression, repeat interval, kind, and the exact command and arguments it runs. Callbacks using `on_one_runner` or `without_overlapping` must have a `name`, since a Rust function's type name isn't stable across builds. Give differently parameterized callbacks different names:

```rust
for account in [42, 84] {
    schedule.call(move || async move {
        tracing::info!(account, "Checking account");
    }).name(format!("check-account-{account}")).hourly().on_one_runner();
}
```

Identical tasks share their claims, so a `name` also tells otherwise identical commands apart. Keep names and schedules consistent across servers. Changing a task's identity during a deployment lets it be elected separately.

<a name="preventing-overlap"></a>
## Preventing Overlap

By default, a task runs even if its previous run is still going. `without_overlapping` skips a run while an earlier one is still in progress, across minutes and servers:

```rust
schedule.command("reports:generate").every_minute().without_overlapping();

use laravel::time::ToSpan;
schedule.call(sync_accounts)
    .name("sync-accounts")
    .every_minute()
    .without_overlapping_for(10.minutes());
```

The lock expires after **24 hours** unless you choose another duration with `without_overlapping_for`, and it's never renewed automatically. Choose a duration longer than the task's longest run, including its hooks. If it expires mid-run, another run may start, and a crash leaves the lock in place until it expires.

The lock uses the same store and [task identity](#stable-definition-identities) as `on_one_runner`, and is held through the task's hooks. A run skipped because of it dispatches `ScheduledTaskSkipped` and runs no hooks. If the cache fails, the task fails rather than running unprotected.

The two work well together. `on_one_runner` picks one invocation per minute, and `without_overlapping` makes sure that run doesn't overlap a previous one:

```rust
schedule.command("reports:generate")
    .every_minute()
    .on_one_runner()
    .without_overlapping();
```

<a name="clearing-stale-locks"></a>
### Clearing Stale Locks

If a crash leaves a task's overlap lock behind, the `schedule:clear-cache` command releases the locks of every task using `without_overlapping`, in the schedule's cache store. It leaves other cached values, other locks and `on_one_runner` claims alone:

```sh
cargo run -- schedule:clear-cache
```

> [!WARNING]
> Use this for recovery, not as a routine deployment step. It may release a lock that a running task still holds, allowing overlap, and it doesn't stop running tasks.

<a name="sub-minute-tasks"></a>
## Sub-Minute Tasks

Cron's smallest unit is a minute, but you may run a task as often as every second:

```rust
schedule.call(check_status).name("check-status").every_ten_seconds().weekdays();
```

The cron expression still chooses the eligible minutes, and the interval repeats the task within them. Calendar methods may narrow those minutes further, so `every_ten_seconds().hourly()` repeats during the first minute of every hour.

When any due task repeats, `schedule:run` stays alive until the end of the minute. Intervals count from when it started, so starting at `12:00:23` runs an `every_ten_seconds` task right away, then around `:33`, `:43` and `:53`. Each repeat checks the task's `when` and `skip` constraints again.

Repeats are best-effort. A repeat that comes due while the previous run is still going is skipped, and missed repeats are never caught up. No new repeats start after the minute ends, though running ones finish normally. On SIGINT or SIGTERM, the scheduler stops starting repeats right away.

Keep sub-minute tasks short, and use [`on_one_runner`](#running-on-one-runner) when several servers run the scheduler.

> [!NOTE]
> There's no `schedule:interrupt` command yet. When you deploy, signal old scheduler processes directly, or let their minute run out.

<a name="output-and-hooks"></a>
## Output and Hooks

A process's output is discarded by default. `send_output_to` writes its stdout and stderr to a file, and `append_output_to` appends to one. Create the file's directory first, and give concurrent tasks separate files so their output doesn't interleave. Callback output isn't captured, so use logging in callbacks instead.

You may run code before a task with `before`, and after it with `after`, `on_success` and `on_failure`:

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

`before` hooks take the same arguments as callbacks. The others take an `Event<TaskResult>`, with the `task`, its `exit_code` (absent for errors and signals), `error`, `duration` and `output` path, and may inject services too. Read the output file if you need it; it isn't kept in memory.

A failing `before` hook stops the task from running, and counts as a failure. Completion hooks run in order even after failures, and one hook's error is reported without stopping the next. Skipped tasks don't run hooks.

<a name="lifecycle-events"></a>
## Lifecycle Events

The scheduler dispatches [events](events.md) from `laravel::schedule::events` as tasks run:

| Event | Dispatched when |
| --- | --- |
| `ScheduledTaskStarting` | A task starts, with its `task: TaskInfo` |
| `ScheduledTaskFinished` | A task and its hooks finish, with its `result: TaskResult` |
| `ScheduledTaskSkipped` | A due task is skipped by a constraint, a lost election or an overlap lock |
| `ScheduledTaskFailed` | A task, constraint, cache lock or hook fails |

A failed task dispatches `ScheduledTaskFinished` and then `ScheduledTaskFailed`. A constraint or election failure dispatches only `ScheduledTaskFailed`. Tasks excluded by their environment or calendar dispatch nothing. A listener's error is reported and makes `schedule:run` fail, but doesn't stop any task.

While a task runs, its description is available to your logs as the `scheduled_task` [context](context.md) value.

<a name="testing"></a>
## Testing

You may test your schedule with [time travel](testing.md#time-travel) and the console test client:

```rust
use laravel::{testing::MakesConsoleRequests, time::Timestamp};

app.travel_to("2026-10-05T08:00:47Z".parse::<Timestamp>().unwrap());
app.command("schedule:run").await.assert_successful();
app.command("schedule:list --json").await.assert_successful();
```

Callbacks and external programs run normally. Scheduled application commands run in the test's own process rather than launching a new one, and their output is still written to any output file.

Time travel picks the minute `schedule:run` starts in, but doesn't move sub-minute repeats along. To test those without waiting, enable Tokio's `test-util` feature in your dev dependencies and use `#[tokio::test(start_paused = true)]`, which skips idle timers automatically.

<a name="current-scope"></a>
## Current Scope

There's no `run_in_background`, URL pinging or emailing output yet, nor a pause or interrupt command or maintenance mode integration. For long-running work, dispatch a queued job from a scheduled callback once a queue integration is available.

`task::background` and `event::dispatch_background` are best-effort, in-process work rather than durable queues. `schedule:run` [waits for them](console.md#background-work) after its tasks finish, for up to `SERVER_SHUTDOWN_TIMEOUT`, then cuts them off.
