use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use jiff::civil::{self, Time};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime, ZonedDateTimeArithmetic};
use sha2::{Digest, Sha256};
use tokio::process::Command;
use tokio::time::Instant;

use super::expression::Expression;
use super::{Action, Call, Filter, FilterResult, Hook, TaskInfo, TaskResult, callback};
use crate::config::Config;
use crate::console::{Commands, Console};
use crate::container::{Callback, CallbackResult, Requirement};
use crate::context::Context;
use crate::event::{Event, Listener};
use crate::exceptions::panic;
use crate::{Application, Result};

/// One scheduled callback, application command, program, or shell command.
///
/// [`Schedule`](super::Schedule)'s methods return a `&mut Task`, which you chain to set the
/// task's frequency, constraints, locks, output, and hooks. An invalid task stops the application
/// from starting. Tasks run alongside each other unless marked [`sequential`](Self::sequential),
/// and `schedule:run` waits for every task it starts, and its hooks, before it exits.
pub struct Task {
    pub(super) description: String,
    pub(super) name: Option<String>,
    pub(super) fields: [String; 5],
    pub(super) invalid: Option<String>,
    pub(super) repeat_seconds: Option<u8>,
    pub(super) sequential: bool,
    pub(super) on_one_runner: bool,
    pub(super) overlap_expiration: Option<Duration>,
    action: Action,
    arguments: Vec<OsString>,
    pub(super) environments: Vec<String>,
    windows: Vec<Window>,
    filters: Vec<Filter>,
    skips: Vec<Filter>,
    before: Vec<Call>,
    after: Vec<(HookOn, Hook)>,
    output: Option<(PathBuf, OutputMode)>,
    pub(super) dependencies: Vec<Requirement>,
}

/// The executions a completion hook runs after.
#[derive(Clone, Copy)]
enum HookOn {
    Completion,
    Success,
    Failure,
}

impl HookOn {
    const fn admits(self, succeeded: bool) -> bool {
        match self {
            Self::Completion => true,
            Self::Success => succeeded,
            Self::Failure => !succeeded,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum OutputMode {
    Overwrite,
    Append,
}

impl fmt::Debug for Task {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Task")
            .field("description", &self.description)
            .field("name", &self.name)
            .field("fields", &self.fields)
            .field("arguments", &self.arguments)
            .field("environments", &self.environments)
            .field("sequential", &self.sequential)
            .field("on_one_runner", &self.on_one_runner)
            .field("overlap_expiration", &self.overlap_expiration)
            .field("output", &self.output)
            .finish_non_exhaustive()
    }
}

impl Task {
    pub(super) fn new(description: String, action: Action) -> Self {
        Self {
            description,
            name: None,
            action,
            fields: std::array::from_fn(|_| "*".to_owned()),
            invalid: None,
            repeat_seconds: None,
            sequential: false,
            on_one_runner: false,
            overlap_expiration: None,
            arguments: Vec::new(),
            environments: Vec::new(),
            windows: Vec::new(),
            filters: Vec::new(),
            skips: Vec::new(),
            before: Vec::new(),
            after: Vec::new(),
            output: None,
            dependencies: Vec::new(),
        }
    }

    /// Name the task for `schedule:list`, events, and error messages.
    ///
    /// [`on_one_runner`](Self::on_one_runner) and
    /// [`without_overlapping`](Self::without_overlapping) need a name on a callback.
    pub fn name(&mut self, name: impl Into<String>) -> &mut Self {
        let name = name.into();
        self.description.clone_from(&name);
        self.name = Some(name);
        self
    }

    /// Finish this task and its hooks before starting the tasks scheduled after it.
    ///
    /// It doesn't wait for tasks scheduled before it that are still running.
    ///
    /// ```
    /// laravel::Application::configure().with_schedule(|schedule, _| {
    ///     schedule.call(|| async {}).hourly().sequential();
    /// });
    /// ```
    pub const fn sequential(&mut self) -> &mut Self {
        self.sequential = true;
        self
    }

    /// Run the task, and its sub-minute repeats, on only one server each minute.
    ///
    /// Needs a shared [cache store](super::Schedule::use_cache) that supports atomic locks. A
    /// callback needs a [name](Self::name). This doesn't stop a run from overlapping the next
    /// minute's run. Use [`without_overlapping`](Self::without_overlapping) for that.
    ///
    /// The first invocation to reach the task claims the minute with a cache lock that lasts an
    /// hour and isn't released when the task finishes. The others skip the task and dispatch
    /// `ScheduledTaskSkipped`. A task that its constraints skip doesn't claim the minute. If the
    /// store is missing, doesn't support locks, or fails, the task doesn't run and dispatches
    /// `ScheduledTaskFailed`.
    ///
    /// Invocations recognize a task by its name, cron expression, repeat interval, kind, and exact
    /// command and arguments, so give differently parameterized callbacks different names. Every
    /// server needs the same store, cache prefix, and schedule, with synchronized clocks. The
    /// `memory` store coordinates only within one process, and a `failover` store over
    /// independent backends can elect two winners.
    ///
    /// ```
    /// laravel::Application::configure().with_schedule(|schedule, _| {
    ///     schedule.use_cache("database");
    ///     schedule.call(|| async {}).name("heartbeat").every_ten_seconds().on_one_runner();
    /// });
    /// ```
    pub const fn on_one_runner(&mut self) -> &mut Self {
        self.on_one_runner = true;
        self
    }

    /// Skip a run while an earlier run of the task still holds its overlap lock.
    ///
    /// The lock expires after 24 hours if it's never released. A callback needs a
    /// [name](Self::name).
    ///
    /// The lock uses the same store and task identity as [`on_one_runner`](Self::on_one_runner).
    /// A crash leaves it in place until it expires, or until `schedule:clear-cache` releases it.
    /// A run that the lock skips dispatches `ScheduledTaskSkipped` and runs no hooks. If the cache
    /// fails, the task fails rather than run unprotected.
    ///
    /// ```
    /// laravel::Application::configure().with_schedule(|schedule, _| {
    ///     schedule.call(|| async {}).name("sync").without_overlapping();
    /// });
    /// ```
    pub fn without_overlapping(&mut self) -> &mut Self {
        self.without_overlapping_for(Duration::from_hours(24))
    }

    /// Skip a run while an earlier run holds the overlap lock, with a lock that expires after
    /// `duration`.
    ///
    /// Takes a span such as `10.minutes()` or a `std::time::Duration`. The task holds the lock
    /// through its hooks, then releases it. The lock isn't renewed, so if it expires while the
    /// task still runs, another run can start.
    ///
    /// ```
    /// use laravel::time::ToSpan;
    /// laravel::Application::configure().with_schedule(|schedule, _| {
    ///     schedule.call(|| async {}).name("sync").without_overlapping_for(10.minutes());
    /// });
    /// ```
    pub fn without_overlapping_for(&mut self, duration: impl Into<ZonedDateTimeArithmetic>) -> &mut Self {
        self.overlap_expiration = Some(crate::clock::exact_duration(duration));
        self
    }

    /// Add arguments to an application command or a program, passed exactly as given.
    ///
    /// Nothing quotes, expands, or splits them, so they suit values the application computes.
    /// Arguments on a callback or a shell command stop the application from starting.
    ///
    /// ```
    /// laravel::Application::configure().with_schedule(|schedule, config| {
    ///     let team = format!("--team={}", config.app.name);
    ///     schedule.command("reports:send").args([team]).weekly();
    /// });
    /// ```
    pub fn args<I, S>(&mut self, arguments: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.arguments.extend(arguments.into_iter().map(Into::into));
        self
    }

    /// Run only in these application environments, such as `["production"]`.
    ///
    /// An empty list runs the task in every environment, the default.
    pub fn environments<I, S>(&mut self, environments: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.environments = environments.into_iter().map(Into::into).collect();
        self
    }

    /// Run only between two UTC `HH:MM` times, inclusive.
    ///
    /// A window may cross midnight, such as `between("22:00", "02:00")`. The window compares the
    /// minute `schedule:run` started in, so `between("08:00", "17:00")` includes the `17:00` run
    /// and its sub-minute repeats. An invalid time stops the application from starting.
    ///
    /// ```
    /// laravel::Application::configure().with_schedule(|schedule, _| {
    ///     schedule.command("inspire").hourly().between("08:00", "17:00");
    /// });
    /// ```
    pub fn between(&mut self, start: impl AsRef<str>, end: impl AsRef<str>) -> &mut Self {
        self.window(start.as_ref(), end.as_ref(), true)
    }

    /// Skip runs between two UTC `HH:MM` times, inclusive, as [`between`](Self::between) reads
    /// them.
    pub fn unless_between(&mut self, start: impl AsRef<str>, end: impl AsRef<str>) -> &mut Self {
        self.window(start.as_ref(), end.as_ref(), false)
    }

    fn window(&mut self, start: &str, end: &str, inside: bool) -> &mut Self {
        match (parse_time(start), parse_time(end)) {
            (Ok(start), Ok(end)) => self.windows.push(Window { start, end, inside }),
            (Err(error), _) | (_, Err(error)) => self.invalid = Some(error),
        }
        self
    }

    /// Run the task only when an async predicate returns `true`.
    ///
    /// The predicate returns `bool` or `laravel::Result<bool>`, and may take `Inject<T>` services
    /// and `Section<T>` config sections, resolved when the scheduler checks the task. Every
    /// `when` predicate must pass. A predicate's error fails the task.
    ///
    /// ```
    /// laravel::Application::configure().with_schedule(|schedule, _| {
    ///     schedule.call(|| async {}).when(|| async { true }).daily();
    /// });
    /// ```
    pub fn when<H, Args>(&mut self, filter: H) -> &mut Self
    where
        H: Callback<Args>,
        H::Output: FilterResult,
    {
        self.dependencies.extend(H::dependencies());
        self.filters.push(callback::boxed_filter(filter));
        self
    }

    /// Skip the task when an async predicate returns `true`.
    ///
    /// Takes the same predicates as [`when`](Self::when). Every `when` predicate runs before any
    /// `skip` predicate.
    pub fn skip<H, Args>(&mut self, filter: H) -> &mut Self
    where
        H: Callback<Args>,
        H::Output: FilterResult,
    {
        self.dependencies.extend(H::dependencies());
        self.skips.push(callback::boxed_filter(filter));
        self
    }

    /// Run an async callback before the task. Its error stops the task from running and fails it.
    pub fn before<H, Args>(&mut self, callback: H) -> &mut Self
    where
        H: Callback<Args>,
        H::Output: CallbackResult,
    {
        self.dependencies.extend(H::dependencies());
        self.before.push(crate::container::boxed(callback));
        self
    }

    /// Run a hook after the task runs, whether it succeeds or fails, including when a `before`
    /// callback fails.
    ///
    /// The hook takes `Event<TaskResult>`, then any `Inject<T>` services and `Section<T>` config
    /// sections. Hooks run in the order you add them, and one hook's error doesn't stop the next.
    ///
    /// ```
    /// use laravel::{event::Event, schedule::TaskResult};
    /// laravel::Application::configure().with_schedule(|schedule, _| {
    ///     schedule.call(|| async {}).after(|result: Event<TaskResult>| async move {
    ///         tracing::info!(success = result.succeeded(), "task complete");
    ///     });
    /// });
    /// ```
    pub fn after<H, Args>(&mut self, hook: H) -> &mut Self
    where
        H: Listener<TaskResult, Args>,
    {
        self.hook(HookOn::Completion, hook)
    }

    /// Run a hook after the task succeeds, as [`after`](Self::after) does.
    ///
    /// Another hook's error doesn't stop it.
    pub fn on_success<H, Args>(&mut self, hook: H) -> &mut Self
    where
        H: Listener<TaskResult, Args>,
    {
        self.hook(HookOn::Success, hook)
    }

    /// Run a hook after the task fails, as [`after`](Self::after) does.
    ///
    /// Only the task's own outcome decides it. Another hook's error doesn't trigger it.
    pub fn on_failure<H, Args>(&mut self, hook: H) -> &mut Self
    where
        H: Listener<TaskResult, Args>,
    {
        self.hook(HookOn::Failure, hook)
    }

    fn hook<H, Args>(&mut self, on: HookOn, hook: H) -> &mut Self
    where
        H: Listener<TaskResult, Args>,
    {
        let hook = Arc::new(hook);
        self.after.push((
            on,
            Box::new(move |result| {
                let hook = Arc::clone(&hook);
                Box::pin(async move { hook.call(result).await })
            }),
        ));
        self
    }

    /// Write a process's standard output and standard error to a file, replacing its contents.
    ///
    /// A relative path resolves against the application's base path. Without it, the output is
    /// discarded. A callback has no output to send, so an output file on one stops the application
    /// from starting. Log from the callback instead.
    pub fn send_output_to(&mut self, path: impl Into<PathBuf>) -> &mut Self {
        self.output = Some((path.into(), OutputMode::Overwrite));
        self
    }

    /// Append a process's standard output and standard error to a file, as
    /// [`send_output_to`](Self::send_output_to) does without replacing the contents.
    pub fn append_output_to(&mut self, path: impl Into<PathBuf>) -> &mut Self {
        self.output = Some((path.into(), OutputMode::Append));
        self
    }

    pub(super) fn validate(&self, commands: &Commands) -> Result<(), String> {
        if let Some(error) = &self.invalid {
            return Err(error.clone());
        }
        if (self.on_one_runner || self.overlap_expiration.is_some())
            && matches!(self.action, Action::Call(_))
            && self.name.as_deref().is_none_or(str::is_empty)
        {
            return Err("coordinated callbacks require a nonempty explicit name".to_owned());
        }
        if self.overlap_expiration.is_some_and(|duration| duration.is_zero()) {
            return Err("the overlap lock duration must be longer than zero".to_owned());
        }
        if matches!(self.action, Action::Call(_) | Action::Shell(_)) && !self.arguments.is_empty() {
            return Err("`args` is only supported for application commands and external programs".to_owned());
        }
        if matches!(self.action, Action::Call(_)) && self.output.is_some() {
            return Err("output files are only supported for processes; callbacks use application logging".to_owned());
        }
        if let Action::Command(name) = &self.action {
            let definition = commands.definition();
            let command = definition
                .find_subcommand(name)
                .ok_or_else(|| format!("application command `{name}` isn't registered"))?;
            if matches!(
                command.get_name(),
                "schedule:run" | "schedule:work" | "schedule:list" | "schedule:clear-cache"
            ) {
                return Err("scheduler commands can't schedule themselves".to_owned());
            }
        }
        Expression::parse(&self.fields).map(drop)
    }

    pub(super) fn info(&self) -> TaskInfo {
        TaskInfo {
            name: self.description.clone(),
            command: match &self.action {
                Action::Call(_) => None,
                Action::Command(command) | Action::Shell(command) => Some(command.clone()),
                Action::Exec(program) => Some(program.to_string_lossy().into_owned()),
            },
            arguments: self
                .arguments
                .iter()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect(),
            expression: self.fields.join(" "),
        }
    }

    pub(super) fn command_line(&self) -> Option<String> {
        let mut command = match &self.action {
            Action::Call(_) => return None,
            Action::Command(command) => format!("app {command}"),
            Action::Exec(program) => program.to_string_lossy().into_owned(),
            Action::Shell(command) => return Some(command.clone()),
        };
        for argument in &self.arguments {
            command.push_str(" '");
            command.push_str(&argument.to_string_lossy().replace('\'', "'\\''"));
            command.push('\'');
        }
        Some(command)
    }

    pub(super) fn is_due(&self, timestamp: Timestamp, config: &Config) -> bool {
        (self.environments.is_empty() || self.environments.iter().any(|env| env == config.app.env.as_str()))
            && self.expression().matches(timestamp)
    }

    pub(super) fn next_run(&self, timestamp: Timestamp) -> Option<ZonedDateTime> {
        let expression = self.expression();
        if let Some(seconds) = self.repeat_seconds
            && expression.matches(timestamp)
        {
            let seconds = i64::from(seconds);
            let next = (timestamp.as_second().div_euclid(seconds) + 1) * seconds;
            return Timestamp::from_second(next)
                .ok()
                .map(|time| time.to_zoned_datetime(TimeZone::UTC));
        }
        expression.next(timestamp)
    }

    fn expression(&self) -> Expression {
        Expression::parse(&self.fields).expect("task expression was validated")
    }

    pub(super) async fn runner_should_run(&self, minute: Timestamp, store: Option<&str>) -> Result<bool> {
        let key = format!("{}:{}", self.mutex_name(), minute.as_second().div_euclid(60));

        // Keep the claim after completion so late invocations cannot win the same minute...
        cache_store(store)?
            .lock(&key, Duration::from_secs(3_600))
            .acquire()
            .await
    }

    pub(super) fn overlap_lock(&self, store: Option<&str>) -> Result<Option<crate::cache::Lock>> {
        self.overlap_expiration
            .map(|duration| Ok(cache_store(store)?.lock(&format!("{}:overlap", self.mutex_name()), duration)))
            .transpose()
    }

    fn mutex_name(&self) -> String {
        let mut hash = Sha256::new();
        let mut field = |value: &[u8]| {
            hash.update((value.len() as u64).to_be_bytes());
            hash.update(value);
        };
        field(self.fields.join(" ").as_bytes());
        field(&[self.repeat_seconds.unwrap_or(0)]);
        field(self.name.as_deref().unwrap_or_default().as_bytes());
        match &self.action {
            Action::Call(_) => field(b"callback"),
            Action::Command(command) => {
                field(b"command");
                field(command.as_bytes());
            }
            Action::Exec(program) => {
                field(b"exec");
                field(program.as_encoded_bytes());
            }
            Action::Shell(script) => {
                field(b"shell");
                field(script.as_bytes());
            }
        }
        for argument in &self.arguments {
            field(argument.as_encoded_bytes());
        }
        format!("framework/schedule-{}", hex::encode(hash.finalize()))
    }

    pub(super) async fn filters_pass(&self, minute: Timestamp) -> Result<bool> {
        if !self.windows.iter().all(|window| window.admits(minute)) {
            return Ok(false);
        }
        for filter in &self.filters {
            if !filter().await? {
                return Ok(false);
            }
        }
        for skip in &self.skips {
            if skip().await? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) async fn execute(&self, app: &Application, captured: bool) -> TaskResult {
        let started = Instant::now();
        let outcome = panic::catch(async {
            for before in &self.before {
                before().await?;
            }
            self.run_action(app, captured).await
        })
        .await;

        let mut result = TaskResult {
            task: self.info(),
            exit_code: None,
            error: None,
            duration: started.elapsed().into(),
            output: self
                .output
                .as_ref()
                .map(|(path, _)| app.config().app.base_path.join(path)),
        };
        match outcome {
            Ok(code) => {
                result.exit_code = code;
                if code != Some(0) {
                    let message = code.map_or_else(
                        || "the process exited with a signal".to_owned(),
                        |code| format!("the process exited with status {code}"),
                    );
                    let error = crate::error::fail(message);
                    Context::expect("scheduled process failure").report_rendered(&error);
                    result.error = Some(error);
                }
            }
            Err(error) => {
                result.error = Some(error.clone());
                Context::expect("scheduled task failure").report_rendered(&error);
            }
        }

        let succeeded = result.succeeded();
        let completion = Event(Arc::new(result.clone()));
        for (on, hook) in &self.after {
            if on.admits(succeeded)
                && let Err(error) = panic::catch(hook(completion.clone())).await
            {
                result.error.get_or_insert_with(|| error.clone());
                Context::expect("scheduled hook failure").report(error);
            }
        }

        result
    }

    async fn run_action(&self, app: &Application, captured: bool) -> Result<Option<i32>> {
        let mut command = match &self.action {
            Action::Call(callback) => {
                callback().await?;
                return Ok(Some(0));
            }
            Action::Command(name) if captured => {
                let file = match &self.output {
                    Some((path, mode)) => Some(output_file(&app.config().app.base_path.join(path), *mode).await?),
                    None => None,
                };
                let mut captured = Console::captured();
                let arguments = [OsString::from("--no-interaction"), OsString::from(name)]
                    .into_iter()
                    .chain(self.arguments.iter().cloned())
                    .collect();
                let code = app.run_command(OsString::from("app"), arguments, &mut captured).await;
                if let Some(mut file) = file {
                    use tokio::io::AsyncWriteExt;

                    let (stdout, stderr) = captured.into_output();
                    file.write_all(stdout.as_bytes()).await?;
                    file.write_all(stderr.as_bytes()).await?;
                    file.flush().await?;
                }
                return Ok(Some(i32::from(code)));
            }
            Action::Command(name) => {
                let mut command = Command::new(std::env::current_exe()?);
                command.arg("--no-interaction").arg(name).args(&self.arguments);
                command
            }
            Action::Exec(program) => {
                let mut command = Command::new(program);
                command.args(&self.arguments);
                command
            }
            Action::Shell(script) => crate::process::shell(script),
        };

        command
            .current_dir(&app.config().app.base_path)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        if let Some((path, mode)) = &self.output {
            let file = output_file(&app.config().app.base_path.join(path), *mode)
                .await?
                .into_std()
                .await;
            command.stderr(file.try_clone()?).stdout(file);
        } else {
            command.stdout(Stdio::null()).stderr(Stdio::null());
        }

        let status = command.status().await.map_err(|error| {
            crate::Error::from(error).context(format!("failed to start `{}`", self.command_line().unwrap_or_default()))
        })?;
        Ok(status.code())
    }
}

struct Window {
    start: Time,
    end: Time,
    inside: bool,
}

impl Window {
    fn admits(&self, minute: Timestamp) -> bool {
        let time = minute.to_zoned_datetime(TimeZone::UTC).time();
        let time = civil::time(time.hour(), time.minute(), 0, 0);
        let within = if self.start <= self.end {
            self.start <= time && time <= self.end
        } else {
            time >= self.start || time <= self.end
        };
        within == self.inside
    }
}

fn cache_store(store: Option<&str>) -> Result<crate::cache::Repository> {
    match store {
        Some(store) => crate::cache::store(store),
        None => crate::cache::manager().default_store(),
    }
}

pub(super) fn parse_time(value: &str) -> Result<Time, String> {
    let (hour, minute) = value
        .split_once(':')
        .ok_or_else(|| format!("invalid time `{value}`; expected `HH:MM`"))?;
    let hour = hour.parse::<i8>().map_err(|_| format!("invalid hour in `{value}`"))?;
    let minute = minute
        .parse::<i8>()
        .map_err(|_| format!("invalid minute in `{value}`"))?;
    Time::new(hour, minute, 0, 0).map_err(|error| error.to_string())
}

async fn output_file(path: &Path, mode: OutputMode) -> Result<tokio::fs::File> {
    let append = matches!(mode, OutputMode::Append);
    tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(append)
        .truncate(!append)
        .open(path)
        .await
        .map_err(|error| crate::Error::from(error).context(format!("can't open the output file `{}`", path.display())))
}
