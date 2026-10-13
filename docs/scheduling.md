# Task Scheduling

- [Defining Schedules](#defining-schedules)
- [Frequencies and Constraints](#frequencies-and-constraints)
- [Running the Scheduler](#running-the-scheduler)
- [Concurrent Tasks](#concurrent-tasks)
- [Running on One Runner](#running-on-one-runner)
- [Preventing Overlap](#preventing-overlap)
- [Sub-Minute Tasks](#sub-minute-tasks)
- [Output and Hooks](#output-and-hooks)
- [Lifecycle Events](#lifecycle-events)
- [Testing](#testing)
- [Current Scope](#current-scope)

Laravel Omega keeps your schedule in application code. One cron entry invokes the application's `schedule:run` command every minute, which executes the tasks due in that minute.

## Defining Schedules

The skeleton connects `src/console/mod.rs` to `src/app.rs` with:

```rust
Application::configure()
    .with_commands(console::commands)
    .with_schedule(console::schedule)
```

Define tasks in the `schedule` function:

```rust
use laravel::{config::Config, schedule::Schedule};

pub(crate) fn schedule(schedule: &mut Schedule, _: &Config) {
    schedule.command("emails:send").args(["Taylor", "--force"]).daily_at("08:00");
    schedule.call(prune_recent_users).name("prune-recent-users").daily();
    schedule.exec("node").args(["scripts/report.js"]).hourly();
}
```

Callbacks are reusable async functions or closures returning `()` or `laravel::Result<()>`. They can receive `Inject<T>` services, resolved when the callback executes:

```rust
async fn prune_recent_users(users: Inject<UserRepository>) -> laravel::Result<()> {
    users.prune_recent().await
}
```

Each task receives a fresh application context, with fresh `once` memos and context values. Configuration, services, URLs and reporting work normally. There is no HTTP request or session. The application boots before any task runs.

`command("name")` launches the current application executable in a fresh process, with noninteractive input. Register the command normally; unknown command names fail application creation. Arguments are exact OS strings, separate from the name: spaces, quotes and `$` are not interpreted. `exec("program")` likewise invokes a program directly, without a shell. For trusted shell scripts, use `shell("node scripts/report.js | gzip > storage/report.gz")`; shell commands do not accept `args`.

Processes run in `config.app.base_path`. Relative program and output paths use that base path. Do not rely on the scheduler process's working directory in callbacks; resolve application paths through configuration.

Packages define tasks through the existing registration lifecycle:

```rust
impl ServiceProvider for ReportsProvider {
    fn register(&self, app: &mut Registrar) {
        app.commands().add::<GenerateReport>();
        app.schedule().command("reports:generate").daily_at("06:00");
    }
}
```

Provider tasks register first, followed by application registrations and `with_schedule` callbacks. Every callback receives final configuration. Tasks append in registration order; scheduling the same command more than once does not replace an earlier task. Definition hooks register work; they must not perform the work themselves.

## Frequencies and Constraints

Every task defaults to every minute. All cron expressions, frequency helpers, time windows and next-run dates use UTC. There is no application or per-task timezone option.

| Methods | Schedule |
| --- | --- |
| `cron("*/5 8-17 * * MON-FRI")` | Custom five-field minute cron |
| `every_second()`, `every_two_seconds()`, `every_five_seconds()` | Repeat within each eligible minute |
| `every_ten_seconds()`, `every_fifteen_seconds()`, `every_twenty_seconds()`, `every_thirty_seconds()` | Repeat within each eligible minute |
| `every_minute()` | Every minute |
| `every_two_minutes()`, `every_three_minutes()`, `every_four_minutes()` | Minute steps from zero |
| `every_five_minutes()`, `every_ten_minutes()`, `every_fifteen_minutes()`, `every_thirty_minutes()` | Minute steps from zero |
| `hourly()`, `hourly_at(17)` | Every hour, at minute zero or the given minute |
| `every_two_hours()`, `every_three_hours()`, `every_four_hours()`, `every_six_hours()` | Hour steps from midnight, at minute zero |
| `daily()`, `daily_at("13:00")` | Every day, at midnight or the given time |
| `twice_daily(1, 13)`, `twice_daily_at(1, 13, 15)` | Two hours, at minute zero or the given minute |
| `weekly()`, `weekly_on(1, "08:00")` | Sunday midnight, or the given weekday and time |
| `monthly()`, `monthly_on(4, "15:00")` | First day at midnight, or the given day and time |
| `days_of_month([1, 10, 20])` | Given month days at midnight |
| `twice_monthly(1, 16, "13:00")` | Two month days at the given time |
| `last_day_of_month("15:00")` | Calendar month's final day, including leap years |
| `quarterly()`, `quarterly_on(4, "14:00")` | January, April, July and October |
| `yearly()`, `yearly_on(6, 1, "17:00")` | January 1st midnight, or given month, day and time |

`at("13:00")` replaces the hour and minute without changing the day or month fields. `days([0, 3])` replaces the day-of-week field; Sunday is 0 (or 7). `weekdays`, `weekends`, and `sundays` through `saturdays` are shortcuts. Frequencies modify cron fields, so later methods replacing the same field win:

```rust
schedule.command("reports:generate").weekly().mondays().at("13:00");
```

Cron supports lists, ranges, steps, named months/weekdays and `L`, `W`, and `#` calendar expressions. It accepts exactly five fields, not seconds, years, aliases or a timezone appended to the expression. When both day-of-month and day-of-week are restricted, either may match: `0 0 1 * MON` runs on the first of the month **or** Mondays. That also applies to wildcard steps such as `*/2` in the day-of-month field.

UTC schedules have no daylight saving gaps or repeated hours. A local business time such as midnight Chicago is not one fixed UTC hour year-round. If needed, register the possible UTC execution times and use a callback or predicate with explicit local-time conversion to choose the correct occurrence. The listing keeps the original UTC expression; there is no display-timezone override or expression conversion.

Additional restrictions:

```rust
schedule.command("reports:generate")
    .hourly()
    .weekdays()
    .between("08:00", "17:00")
    .environments(["staging", "production"])
    .when(|| async { true })
    .skip(|| async { false });
```

`between` and `unless_between` use inclusive UTC boundaries and support overnight windows such as `23:00` to `04:00`. They compare whole minutes, using the minute the invocation started: a window ending at `04:00` includes the `04:00` run and its sub-minute repeats, though `schedule:run` starts a moment into that minute, and excludes `04:01`. Admissions delayed by a sequential task keep that minute. `when` and `skip` are async predicates returning `bool` or `laravel::Result<bool>`, with optional injected services. All `when` predicates must pass, then all `skip` predicates must be false; evaluation short-circuits.

Malformed expressions, times and unsupported option combinations fail application creation with a task-specific error.

## Running the Scheduler

```shell
cargo run -- schedule:list
cargo run -- schedule:list --json
cargo run -- schedule:run
cargo run -- schedule:work
```

`schedule:list` includes all definitions and the next calendar occurrence, regardless of runtime predicates or environment restrictions. Listing never evaluates callbacks or filters. `--json` emits a compact array using Laravel Classic 13.x's field names and types:

```json
[{"expression":"* * * * *","command":"probe","description":"probe","next_due_date":"2026-10-05 08:01:00 +00:00","next_due_date_human":"1 minute from now","timezone":"UTC","has_mutex":false,"repeat_seconds":null,"environments":[],"on_one_server":false}]
```

`description` is the explicit `name(...)`, or `null` for unnamed tasks. Application commands use a portable `app` prefix, such as `app emails:send 'Taylor' '--force'`; arguments are quoted for display only. External programs and shell scripts retain their command text. Callbacks show a function's path, such as `app::console::prune`, or for a closure where it was scheduled, such as `Closure at: src/console/mod.rs:12`.

`next_due_date` uses `YYYY-MM-DD HH:MM:SS +00:00`, and `next_due_date_human` uses English calendar-relative text like Classic's default Carbon output. For minute-only definitions, the next occurrence is strictly after the current minute; [sub-minute definitions](#sub-minute-tasks) also predict repeat boundaries. Every row uses the original UTC expression. `on_one_server` reflects the definition's election setting. `has_mutex` reports whether its overlap lock currently exists, not whether overlap prevention is configured. Listing reads the cache only for overlap-protected definitions, never acquires a lock or election, and fails if those lock reads fail. The human table's Mutex column shows `Locked` for occupied locks. `repeat_seconds` is an integer for repeating definitions, otherwise `null`. `environments` contains the configured environment names, with an empty array meaning unrestricted. Execution concurrency does not add fields to the compatible JSON format.

An empty schedule emits `[]`. If any definition has no occurrence within the next four years, JSON listing fails with a nonzero exit code instead of emitting a nullable next-due date. The human-readable table still describes that definition as having no occurrence.

In production, invoke the deployed application's binary every minute:

```cron
* * * * * cd /path/to/app && ./app schedule:run >> /dev/null 2>&1
```

`schedule:run` captures one current timestamp, selects tasks due in that minute, and admits them in definition order. Tasks run concurrently by default. Seconds do not affect cron matching: invoking at `12:00:47` still runs a task due at `12:00`. Missed minutes are not replayed, and repeated invocations in the same minute are not deduplicated unless the definition uses `on_one_runner`.

An error, nonzero process exit, or unwind panic is reported without preventing later tasks from running. Task, filter, hook or lifecycle-listener failures produce scheduler exit status `1`; otherwise it returns `0`. `--quiet` suppresses ordinary progress, not errors. SIGINT/SIGTERM stop admitting new tasks and drain every active attempt and its hooks; they do not impose an execution timeout.

`schedule:work` waits for the next minute boundary, launches a fresh `schedule:run` process each minute and forwards its output. It does not wait for one invocation before starting the next. On SIGINT/SIGTERM it stops launching and waits for existing runs. Use it locally instead of configuring cron. It requires the application's binary and cannot run through the in-process console test client.

## Concurrent Tasks

Callbacks, application commands and external processes run concurrently by default. The scheduler owns each execution and waits for its filters, action, lifecycle listeners and completion hooks before exiting. Concurrency does not detach work or require a `schedule:finish` command. Admission follows definition order; actual execution, console messages and completion order can differ.

To make subsequent definitions wait, mark a task `sequential`:

```rust
schedule.command("reports:generate").hourly();
schedule.command("accounts:reconcile").hourly().sequential();
schedule.call(check_status).hourly();
```

Here, `check_status` waits for reconciliation and its hooks, but reconciliation does not wait for the earlier report. `sequential` is not a barrier for previous concurrent tasks. Put dependent operations together in one callback or command if they must execute as a unit.

Each definition has at most one active execution per scheduler invocation, including its filters and hooks. Sub-minute ticks occurring while it is active are skipped, not queued; other definitions continue normally. This does not prevent overlap with another invocation or server. Separate definitions of the same callback or command remain independent.

Tasks spawn through `laravel::task::spawn`, inside fresh application scopes. Application singleton services remain shared. There is no global concurrency limit: Tokio handles async waiting efficiently, but does not manage database capacity, command-process memory or external rate limits. Move blocking or CPU-heavy callback work off the async runtime using the task APIs, and dispatch durable queued jobs for substantial work when queues are available.

## Running on One Runner

When multiple hosts invoke `schedule:run`, elect one invocation to execute a definition for each UTC minute:

```rust
pub(crate) fn schedule(schedule: &mut Schedule, _: &Config) {
    schedule.use_cache("database");

    schedule.command("reports:generate").daily_at("02:00").on_one_runner();
    schedule.call(check_status).name("check-status").every_ten_seconds().on_one_runner();
}
```

`on_one_runner` works with callbacks, application commands, external programs and shell scripts. A runner is one `schedule:run` invocation, whether competing invocations run on the same host or different hosts. The first eligible invocation acquires an atomic cache lock for that definition and starting minute. Its sub-minute repeats reuse the winning decision; losing invocations reuse their losing decision. Runtime predicates are checked before attempting election and again on each repeat. A skipped predicate does not claim the minute. Losing an election emits `ScheduledTaskSkipped` without running before or completion hooks. The Classic-compatible JSON field remains `on_one_server`.

The claim expires one hour after acquisition and is deliberately not released when the task completes, fails or is interrupted. This prevents a late invocation from executing the same definition again for that minute. If the winner crashes, another host does not take over its remaining repeats. A subsequent minute has a different claim and can elect another host. **This is not overlap prevention:** use `without_overlapping` to prevent a previous minute's task from overlapping the next minute's winner. Cache loss, manual lock removal or expiration can permit another election; this is not an exactly-once delivery guarantee.

### Shared cache requirements

By default, elections use `config.cache.default`. `schedule.use_cache("name")` selects a named store for the whole schedule, including provider definitions, without changing the application's default cache.

Every scheduler host must use the same shared backend, lock table and cache prefix, with synchronized UTC clocks and matching definitions. Configure the [database cache lock table](cache.md#atomic-locks), or use a custom shared driver implementing atomic locks. The default `memory` store coordinates only invocations within one application instance; `null` does not coordinate at all. Neither is suitable for production elections. Do not use failover between independent backends: hosts choosing different backends can both win.

A missing store, unsupported lock operation or backend error fails the attempt closed: it emits `ScheduledTaskFailed`, runs no execution hooks, and makes `schedule:run` exit with status `1`. Other definitions still run. Errors are not cached as winning or losing decisions, so a later repeat can retry. Unprotected definitions do not access the coordination store; discovery only reads existing overlap locks.

### Stable definition identities

Callbacks require a nonempty explicit `name`, validated at application creation. Do not rely on a Rust function or closure type name as a cross-build identity. Give differently parameterized callbacks different names:

```rust
for account in [42, 84] {
    schedule.call(move || async move {
        tracing::info!(account, "Checking account");
    }).name(format!("check-account-{account}")).hourly().on_one_runner();
}
```

Election identity includes the explicit name (if any), cron expression, repeat interval, action kind, and exact process command/arguments. Callback implementation type, executable location, definition order, filters, hooks and output paths are not included. Names can also distinguish otherwise identical process definitions. Identical definitions share a claim; changing identity during deployment permits a separate election. Keep names and schedules consistent between hosts. These internal keys are not shared with a Classic scheduler.

## Preventing Overlap

Use `without_overlapping()` to skip an occurrence while an earlier execution of the same definition is still running, including across minutes and scheduler hosts:

```rust
schedule.command("reports:generate").every_minute().without_overlapping();

use laravel::time::ToSpan;
schedule.call(sync_accounts)
    .name("sync-accounts")
    .every_minute()
    .without_overlapping_for(10.minutes());
```

The default lock lease is **24 hours**, matching Classic. `without_overlapping_for` accepts a duration or fixed span instead of Classic's integer minutes; zero or negative durations fail application creation. Callbacks require a nonempty explicit name. Locks use the same definition identity and selected cache store as runner elections, but a separate overlap key without a minute suffix. Expiration is not part of the identity, so changing the lease does not bypass an existing lock.

Runtime filters run first. An occupied overlap lock skips the attempt before election and emits `ScheduledTaskSkipped`, without running execution hooks. After election, atomic acquisition closes the race with other invocations. The acquired lock covers before hooks, execution and completion hooks. It is released before finished/failed lifecycle events, including after ordinary errors and caught panics. SIGINT/SIGTERM drain admitted work and hooks before release. Cache errors fail closed; a release error is reported and makes the invocation unsuccessful. Release checks the owner token, so an expired or manually cleared execution cannot remove another execution's replacement lock.

Combine the policies when needed:

```rust
schedule.command("reports:generate")
    .every_minute()
    .on_one_runner()
    .without_overlapping();
```

`on_one_runner` elects an invocation for the minute; `without_overlapping` guards each actual execution. Sub-minute attempts reacquire and release the overlap lock independently. Occupied attempts are skipped, not queued, and do not claim an election. Identical definitions share an overlap key; use different names for independent work. All processes must use the same shared backend and cache prefix. Memory coordinates only one application instance; null and failover across independent backends cannot provide cross-process exclusion.

There is **no automatic renewal**. Choose a lease longer than the longest expected execution including hooks. If it expires while the task is still running, another invocation can run concurrently. Crashes, process aborts and hard cancellation can leave a lock until its lease expires. This is coordination, not an exactly-once guarantee.

### Clearing stale locks

```sh
cargo run -- schedule:clear-cache
```

This command force-releases overlap keys for the **currently registered overlap-protected definitions**, using the schedule's configured cache store. It neither scans nor flushes the cache. Ordinary cached values, unrelated locks and per-minute runner-election claims remain untouched. Environment restrictions, cron due times and callbacks are not evaluated. Locks for removed or renamed definitions expire naturally.

**Use this for recovery, not routine deployment cleanup.** It can clear a lock belonging to a live execution and permit overlap. It does not stop running tasks. Backend errors return a nonzero exit status; any locks already cleared stay cleared.

## Sub-Minute Tasks

```rust
schedule.call(check_status).name("check-status").every_ten_seconds().weekdays();
```

Sub-minute methods set the cron minute field to `*`, preserving other fields. Cron still has five fields: it chooses eligible minutes, while the repeat interval controls attempts within them. Later calendar methods can further restrict those minutes, such as `every_ten_seconds().hourly()` to repeat during minute zero of each hour. Calendar methods do not clear the repeat interval.

`schedule:run` first admits all due tasks in definition order, including sub-minute tasks. If any due task repeats, the invocation then stays alive until the next minute boundary. Starting at `12:00:23` admits an `every_ten_seconds` task immediately, then roughly at `:33`, `:43` and `:53` if it has finished; it does not align execution to `:30` or replay earlier ticks.

Intervals are measured from admission of each eligibility check, not task completion. Every admitted repeat rechecks `when` and `skip` with injected services and a fresh application context; time windows keep comparing the invocation's minute. Skipped and failed checks advance the interval too, as do ticks skipped because the definition is active. Failures remain reported and contribute to exit status `1`, but later attempts continue.

Execution is best-effort. A slow concurrent attempt skips its own occupied ticks without delaying other definitions. A `sequential` attempt delays later admissions until its hooks finish. Missed ticks are skipped, never replayed in a catch-up burst. No new repeat is admitted at or after the minute cutoff; all admitted attempts and their hooks finish normally, even beyond the cutoff. The initial pass still admits every due task unless shutdown is requested.

UTC selects the minute; monotonic timers measure intervals and the captured remaining duration of that minute. Changing the system clock during an invocation does not change its repeat cadence or extend its lifetime. SIGINT/SIGTERM wake an idle runner immediately and stop admitting work; an active attempt drains normally.

Keep sub-minute work short. Dispatch durable queued jobs for substantial work once a queue integration is available; there is no background-execution option. Use `on_one_runner` with a shared cache for elections across hosts and `without_overlapping` to guard execution across minutes.

`schedule:list --json` retains Laravel Classic's format and reports `repeat_seconds` as an integer. Within an eligible minute, `next_due_date` predicts the next whole repeat boundary, including rollover into the next minute; outside it, the next cron occurrence is reported. This prediction matches Classic's discovery output, not the invocation's elapsed-time execution history. The human table also shows each repeat interval.

There is no shared `schedule:interrupt` command yet. During deployment, signal old scheduler processes directly or allow their remaining minute to expire. `schedule:work` stops launching on shutdown and waits for its existing children to finish.

## Output and Hooks

Process stdout and stderr are discarded by default. Save them with `send_output_to("storage/logs/reports.log")` or append with `append_output_to(...)`. Both streams use the same file. Create parent directories first. Callback output is not captured; use application logging.

The scheduler writes progress and failure messages through one console owner, receiving bounded notifications from concurrent executions. Command output still writes directly to its configured file, not through that channel. Concurrent definitions writing the same file can interleave or truncate one another's output; use separate files or explicitly sequence dependent writes.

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

Before hooks use the callback signature. Completion hooks take `Event<TaskResult>` and may inject services. They receive the task definition, numeric exit code (absent for errors/signals), execution error, duration and resolved output path. Read output asynchronously from that path if needed; output is not accumulated in memory.

A before-hook failure prevents execution. Completion hooks still run after that failed attempt, as they do after task errors or panics. `on_success` and `on_failure` select according to execution, including before hooks, not according to earlier completion-hook failures. Completion hooks run in their registration order; an error or panic is reported and later hooks still run. Their inputs are an immutable execution result. Finished/failed events additionally reflect completion-hook failures. Skipped tasks and failed eligibility checks do not run execution hooks.

## Lifecycle Events

Listen with the existing event APIs to types in `laravel::schedule::events`:

- `ScheduledTaskStarting`, with `task: TaskInfo`.
- `ScheduledTaskFinished`, with `result: TaskResult`, after completion hooks.
- `ScheduledTaskSkipped`, for due tasks excluded by runtime filters, a lost election or an occupied overlap lock.
- `ScheduledTaskFailed`, for execution, filter, cache lock or hook failures.

`TaskInfo` and `TaskResult` remain in `laravel::schedule`.

Execution failures emit finished and then failed; filter and election failures emit failed without starting or finished. Environment or calendar exclusions are not selected and emit no events. Listener errors are reported, make the invocation unsuccessful and do not prevent task execution or later tasks. Scheduled scopes include a `scheduled_task` logging context value.

## Testing

Use the application's existing time travel and console client:

```rust
use laravel::{testing::MakesConsoleRequests, time::Timestamp};

app.travel_to("2026-10-05T08:00:47Z".parse::<Timestamp>().unwrap());
app.command("schedule:run").await.assert_successful();
app.command("schedule:list --json").await.assert_successful();
```

Time travel selects the starting calendar minute; it does not advance monotonic repeat timers. To test a repeating schedule without waiting in real time, enable Tokio's `test-util` dev feature and use `#[tokio::test(start_paused = true)]`. Tokio advances idle timers automatically. Travel the application's clock explicitly when testing predicates that depend on changing calendar time.

Callbacks and external programs execute normally. In captured console tests, scheduled application commands dispatch in-process through the same command registry, with fresh context and noninteractive input, rather than launching the test executable. Their output is captured for file writing; stdout precedes stderr in this test-only mode. Test production process isolation and worker behavior against the actual binary.

## Current Scope

The scheduler provides single-runner elections and overlap prevention. Shared pause/interrupt controls, maintenance integration and a queue API remain deferred.

There is deliberately no `run_in_background`, URL-ping or email-output API. For long-running work, dispatch a durable queued job from a scheduled callback once a queue integration is available. `task::background` and `event::dispatch_background` are best-effort in-process work, not durable queues: `schedule:run` [waits for them](console.md#background-work) after its tasks finish, up to `SERVER_SHUTDOWN_TIMEOUT`, then cuts them off.
