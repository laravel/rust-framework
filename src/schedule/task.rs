use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use jiff::civil::{self, Time};
use jiff::tz::TimeZone;
use jiff::{Timestamp, Zoned, ZonedArithmetic};
use sha2::{Digest, Sha256};
use tokio::process::Command;

use super::expression::Expression;
use super::{Action, Call, Callback, CallbackResult, Filter, FilterResult, Hook, TaskInfo, TaskResult};
use crate::config::Config;
use crate::console::{Commands, Console};
use crate::context::Context;
use crate::event::{Event, Listener};
use crate::{Application, Result};

/// One scheduled callback, application command, or external process.
///
/// Configure through [`Schedule`](super::Schedule). Invalid definitions fail
/// application creation. Tasks run concurrently unless marked [`sequential`](Self::sequential).
/// The scheduler waits for all admitted tasks and their hooks before exiting.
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
    expression: Option<Expression>,
    pub(super) environments: Vec<String>,
    windows: Vec<Window>,
    filters: Vec<Filter>,
    skips: Vec<Filter>,
    before: Vec<Call>,
    after: Vec<(Option<bool>, Hook)>,
    output: Option<(PathBuf, bool)>,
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
            expression: None,
            environments: Vec::new(),
            windows: Vec::new(),
            filters: Vec::new(),
            skips: Vec::new(),
            before: Vec::new(),
            after: Vec::new(),
            output: None,
        }
    }

    /// Give this task a readable name for listings, events and diagnostics.
    pub fn name(&mut self, name: impl Into<String>) -> &mut Self {
        let name = name.into();
        self.description = name.clone();
        self.name = Some(name);
        self
    }

    /// Wait for this task and its hooks before admitting subsequent tasks.
    /// Does not wait for previously admitted concurrent tasks.
    ///
    /// ```
    /// laravel::Application::configure().with_schedule(|schedule, _| {
    ///     schedule.call(|| async {}).hourly().sequential();
    /// });
    /// ```
    pub fn sequential(&mut self) -> &mut Self {
        self.sequential = true;
        self
    }

    /// Elect one scheduler invocation to run this definition and its repeats for a UTC minute.
    /// Requires a shared cache store supporting atomic locks. Callbacks must have an explicit name.
    /// Does not prevent overlap with the next minute's execution.
    ///
    /// ```
    /// laravel::Application::configure().with_schedule(|schedule, _| {
    ///     schedule.use_cache("database");
    ///     schedule.call(|| async {}).name("heartbeat").every_ten_seconds().on_one_runner();
    /// });
    /// ```
    pub fn on_one_runner(&mut self) -> &mut Self {
        self.on_one_runner = true;
        self
    }

    /// Skip execution while another invocation holds this definition's overlap lock.
    /// The lock expires after 24 hours if it cannot be released. Callbacks require an explicit name.
    ///
    /// ```
    /// laravel::Application::configure().with_schedule(|schedule, _| {
    ///     schedule.call(|| async {}).name("sync").without_overlapping();
    /// });
    /// ```
    pub fn without_overlapping(&mut self) -> &mut Self {
        self.without_overlapping_for(Duration::from_secs(86_400))
    }

    /// Prevent overlapping executions with an explicit positive lock duration.
    /// Holds the lock through completion hooks, then releases it. There is no automatic renewal;
    /// expiration while work is still running allows another invocation to execute.
    ///
    /// ```
    /// use laravel::time::ToSpan;
    /// laravel::Application::configure().with_schedule(|schedule, _| {
    ///     schedule.call(|| async {}).name("sync").without_overlapping_for(10.minutes());
    /// });
    /// ```
    pub fn without_overlapping_for(&mut self, duration: impl Into<ZonedArithmetic>) -> &mut Self {
        self.overlap_expiration = Some(crate::cache::exact_duration(duration));
        self
    }

    /// Append exact process arguments, without quoting, expansion or shell parsing.
    /// Not supported for callbacks or shell commands.
    pub fn args<I, S>(&mut self, arguments: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.arguments.extend(arguments.into_iter().map(Into::into));
        self
    }

    /// Run only in the named application environments. An empty list allows all environments.
    pub fn environments<I, S>(&mut self, environments: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.environments = environments.into_iter().map(Into::into).collect();
        self
    }

    /// Run only within an inclusive UTC `HH:MM` window, including overnight windows.
    /// Windows compare the invocation's minute, so `between("08:00", "17:00")` includes
    /// the `17:00` run and its sub-minute repeats.
    ///
    /// ```
    /// laravel::Application::configure().with_schedule(|schedule, _| {
    ///     schedule.command("inspire").hourly().between("08:00", "17:00");
    /// });
    /// ```
    pub fn between(&mut self, start: impl AsRef<str>, end: impl AsRef<str>) -> &mut Self {
        self.window(start.as_ref(), end.as_ref(), true)
    }

    /// Skip an inclusive UTC `HH:MM` window, including overnight windows.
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

    /// Add an async predicate returning `bool` or `laravel::Result<bool>`.
    /// Every `when` must pass; service dependencies resolve when the task is checked.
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
        let filter = Arc::new(filter);
        self.filters.push(Box::new(move || {
            let filter = Arc::clone(&filter);
            Box::pin(async move { filter.call().await?.into_result() })
        }));
        self
    }

    /// Skip when this async predicate is true. All `when` predicates run before `skip` predicates.
    pub fn skip<H, Args>(&mut self, filter: H) -> &mut Self
    where
        H: Callback<Args>,
        H::Output: FilterResult,
    {
        let filter = Arc::new(filter);
        self.skips.push(Box::new(move || {
            let filter = Arc::clone(&filter);
            Box::pin(async move { filter.call().await?.into_result() })
        }));
        self
    }

    /// Run an async callback before execution. A failure prevents the task from starting.
    pub fn before<H, Args>(&mut self, callback: H) -> &mut Self
    where
        H: Callback<Args>,
        H::Output: CallbackResult,
    {
        let callback = Arc::new(callback);
        self.before.push(Box::new(move || {
            let callback = Arc::clone(&callback);
            Box::pin(async move { callback.call().await?.into_result() })
        }));
        self
    }

    /// Run after an execution attempt, including failed before hooks and task errors.
    /// Handlers take `Event<TaskResult>` and optional `Inject<T>` services.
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
        self.hook(None, hook)
    }

    /// Run when execution succeeds, regardless of failures in other completion hooks.
    pub fn on_success<H, Args>(&mut self, hook: H) -> &mut Self
    where
        H: Listener<TaskResult, Args>,
    {
        self.hook(Some(true), hook)
    }

    /// Run when execution fails. Completion-hook failures do not change which hooks are selected.
    pub fn on_failure<H, Args>(&mut self, hook: H) -> &mut Self
    where
        H: Listener<TaskResult, Args>,
    {
        self.hook(Some(false), hook)
    }

    fn hook<H, Args>(&mut self, success: Option<bool>, hook: H) -> &mut Self
    where
        H: Listener<TaskResult, Args>,
    {
        let hook = Arc::new(hook);
        self.after.push((
            success,
            Box::new(move |result| {
                let hook = Arc::clone(&hook);
                Box::pin(async move { hook.call(result).await })
            }),
        ));
        self
    }

    /// Overwrite a process output file, merging stdout and stderr. Relative paths use the app base path.
    /// Callback output is not captured; callbacks should use application logging.
    pub fn send_output_to(&mut self, path: impl Into<PathBuf>) -> &mut Self {
        self.output = Some((path.into(), false));
        self
    }

    /// Append process stdout and stderr to a file rather than overwriting it.
    pub fn append_output_to(&mut self, path: impl Into<PathBuf>) -> &mut Self {
        self.output = Some((path.into(), true));
        self
    }

    pub(super) fn validate(&mut self, commands: &Commands) -> Result<(), String> {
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
            return Err("overlap lock duration must be longer than zero".to_owned());
        }
        if matches!(self.action, Action::Call(_) | Action::Shell(_)) && !self.arguments.is_empty() {
            return Err("args are only supported for application commands and external programs".to_owned());
        }
        if matches!(self.action, Action::Call(_)) && self.output.is_some() {
            return Err("output files are only supported for processes; callbacks use application logging".to_owned());
        }
        if let Action::Command(name) = &self.action {
            let definition = commands.definition();
            let command = definition
                .find_subcommand(name)
                .ok_or_else(|| format!("application command `{name}` is not registered"))?;
            if matches!(
                command.get_name(),
                "schedule:run" | "schedule:work" | "schedule:list" | "schedule:clear-cache"
            ) {
                return Err("scheduler commands cannot schedule themselves".to_owned());
            }
        }
        self.expression = Some(Expression::parse(&self.fields)?);
        Ok(())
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
            timezone: "UTC".to_owned(),
        }
    }

    pub(super) fn command_for_display(&self) -> String {
        let mut command = match &self.action {
            Action::Call(_) => return self.description.clone(),
            Action::Command(command) => format!("app {command}"),
            Action::Exec(program) => program.to_string_lossy().into_owned(),
            Action::Shell(command) => return command.clone(),
        };
        for argument in &self.arguments {
            command.push_str(" '");
            command.push_str(&argument.to_string_lossy().replace('\'', "'\\''"));
            command.push('\'');
        }
        command
    }

    pub(super) fn is_due(&self, timestamp: Timestamp, config: &Config) -> bool {
        (self.environments.is_empty() || self.environments.iter().any(|env| env == config.app.env.as_str()))
            && self
                .expression
                .as_ref()
                .expect("task expression was validated")
                .matches(timestamp)
    }

    pub(super) fn next_run(&self, timestamp: Timestamp) -> Option<Zoned> {
        if let Some(seconds) = self.repeat_seconds
            && self
                .expression
                .as_ref()
                .expect("task expression was validated")
                .matches(timestamp)
        {
            // Listings predict the next whole interval boundary, independently of execution history...
            let seconds = i64::from(seconds);
            let next = (timestamp.as_second().div_euclid(seconds) + 1) * seconds;
            return Timestamp::from_second(next)
                .ok()
                .map(|time| time.to_zoned(TimeZone::UTC));
        }
        self.expression
            .as_ref()
            .expect("task expression was validated")
            .next(timestamp)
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
        let outcome = super::commands::catch(async {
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
            duration: started.elapsed(),
            output: self
                .output
                .as_ref()
                .map(|(path, _)| app.config().app.base_path.join(path)),
        };
        match outcome {
            Ok(code) => {
                result.exit_code = code;
                if code != Some(0) {
                    result.error = Some(format!(
                        "Process exited with {}",
                        code.map_or("a signal".to_owned(), |code| format!("status {code}"))
                    ));
                    Context::expect("scheduled process failure").report(crate::Error::msg(
                        500,
                        result.error.as_deref().expect("process failure message"),
                    ));
                }
            }
            Err(error) => {
                result.error = Some(error.to_string());
                Context::expect("scheduled task failure").report(error);
            }
        }
        let succeeded = result.succeeded();
        let completion = Event(Arc::new(result.clone()));
        for (success, hook) in &self.after {
            if success.is_none_or(|success| success == succeeded)
                && let Err(error) = super::commands::catch(hook(completion.clone())).await
            {
                result.error.get_or_insert_with(|| error.to_string());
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
                // Captured command tests dispatch the registered command without launching the test binary...
                let file = match &self.output {
                    Some((path, append)) => Some(output_file(&app.config().app.base_path.join(path), *append).await?),
                    None => None,
                };
                let mut captured = Console::captured();
                let arguments = [OsString::from("--no-interaction"), OsString::from(name)]
                    .into_iter()
                    .chain(self.arguments.iter().cloned())
                    .collect();
                let code = app
                    .run_command(OsString::from("app"), Ok(arguments), &mut captured)
                    .await;
                if let Some(mut file) = file {
                    let (stdout, stderr) = captured.into_output();
                    use tokio::io::AsyncWriteExt;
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
            Action::Shell(script) => {
                #[cfg(windows)]
                let mut command = Command::new("cmd");
                #[cfg(not(windows))]
                let mut command = Command::new("sh");
                command.arg(if cfg!(windows) { "/C" } else { "-c" }).arg(script);
                command
            }
        };
        command
            .current_dir(&app.config().app.base_path)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        if let Some((path, append)) = &self.output {
            let file = output_file(&app.config().app.base_path.join(path), *append)
                .await?
                .into_std()
                .await;
            command.stderr(file.try_clone()?).stdout(file);
        } else {
            command.stdout(Stdio::null()).stderr(Stdio::null());
        }
        Ok(command.status().await?.code())
    }
}

/// An inclusive UTC time-of-day window that a task runs within, or outside of.
struct Window {
    start: Time,
    end: Time,
    inside: bool,
}

impl Window {
    fn admits(&self, minute: Timestamp) -> bool {
        // Compare whole minutes so a run starting just after a boundary minute still matches it...
        let time = minute.to_zoned(TimeZone::UTC).time();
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
        .ok_or_else(|| format!("invalid time `{value}`; expected HH:MM"))?;
    let hour = hour.parse::<i8>().map_err(|_| format!("invalid hour in `{value}`"))?;
    let minute = minute
        .parse::<i8>()
        .map_err(|_| format!("invalid minute in `{value}`"))?;
    Time::new(hour, minute, 0, 0).map_err(|error| error.to_string())
}

async fn output_file(path: &Path, append: bool) -> std::io::Result<tokio::fs::File> {
    tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(append)
        .truncate(!append)
        .open(path)
        .await
}
