//! Run external processes: build a command, run it or start it, and read its
//! result, with fakes for tests.
//!
//! Commands are lists of arguments, passed to the program without a shell, so
//! input can't change what runs. [`Process::shell`] opts in to a shell for
//! pipes and globs. Processes start in the application's base path, inherit its
//! environment, and time out after 60 seconds.
//!
//! ```no_run
//! use laravel::process::{self, Process};
//! use laravel::time::ToSpan;
//!
//! # async fn example() -> laravel::Result<()> {
//! let status = process::run(["git", "status", "--porcelain"]).await?;
//! if status.output().is_empty() {
//!     // ...
//! }
//!
//! Process::new(["bash", "import.sh"])
//!     .timeout(2.minutes())
//!     .env("IMPORT_PATH", "storage/imports")
//!     .run()
//!     .await?
//!     .ensure_successful()?;
//! # Ok(())
//! # }
//! ```

mod driver;
mod fake;
mod result;
mod running;

pub(crate) use fake::Fakes;
pub use fake::{FakeHandler, FakeResult, FakeSequence, ProcessFake, fake, result, sequence};
pub use result::{ProcessFailed, ProcessResult, ProcessTimedOut};
pub use running::{Chunks, RunningProcess};

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::future::Future;
use std::panic::Location;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use jiff::ZonedArithmetic;
use tokio::sync::mpsc;

use crate::Result;
use crate::context::Context;
use driver::{Limits, Sink};

/// How long a process may run unless its builder says otherwise.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// Run a command and wait for its result, with the default options.
///
/// The shorthand for [`Process::new(command).run()`](Process::run). A non-zero
/// exit is a result, not an error: chain
/// [`ensure_successful`](ProcessResult::ensure_successful) to make it one.
///
/// # Errors
///
/// Fails when the process can't start, times out, or its output can't be read.
///
/// # Panics
///
/// Panics outside a request, command or [`Application::scope`](crate::Application::scope).
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// let result = laravel::process::run(["ls", "-la"]).await?;
/// println!("{}", result.output());
/// # Ok(())
/// # }
/// ```
#[track_caller]
pub fn run<I>(command: I) -> impl Future<Output = Result<ProcessResult>> + Send
where
    I: IntoIterator,
    I::Item: Into<OsString>,
{
    Process::new(command).run()
}

/// A command to run, with its options.
///
/// Build it with [`Process::new`] or [`Process::shell`], then [`run`](Self::run)
/// it and wait, or [`start`](Self::start) it and carry on.
///
/// ```no_run
/// use laravel::process::Process;
/// use laravel::time::ToSpan;
///
/// # async fn example() -> laravel::Result<()> {
/// let result = Process::new(["bash", "import.sh"])
///     .path("scripts")
///     .timeout(2.minutes())
///     .input("first,second\n")
///     .run()
///     .await?;
/// # Ok(())
/// # }
/// ```
#[must_use = "A process does nothing until it's run or started."]
pub struct Process {
    arguments: Vec<OsString>,
    shell: Option<String>,
    path: Option<PathBuf>,
    timeout: Option<Duration>,
    idle_timeout: Option<Duration>,
    env: BTreeMap<OsString, Option<OsString>>,
    inherit_env: bool,
    input: Option<Vec<u8>>,
    quietly: bool,
    on_output: Option<OnOutput>,
}

type OnOutput = Box<dyn FnMut(&Output) + Send>;

impl Process {
    /// A command as a program and its arguments, run without a shell.
    ///
    /// ```
    /// use laravel::process::Process;
    /// let process = Process::new(["git", "log", "--oneline"]);
    /// ```
    pub fn new<I>(command: I) -> Self
    where
        I: IntoIterator,
        I::Item: Into<OsString>,
    {
        Self {
            arguments: command.into_iter().map(Into::into).collect(),
            shell: None,
            path: None,
            timeout: Some(DEFAULT_TIMEOUT),
            idle_timeout: None,
            env: BTreeMap::new(),
            inherit_env: true,
            input: None,
            quietly: false,
            on_output: None,
        }
    }

    /// A command line run by the system's shell: `sh -c` on Unix, `cmd /C` on Windows.
    ///
    /// Use it for pipes, redirects and globs. Never interpolate untrusted input
    /// into the script; pass it to [`Process::new`] as an argument instead.
    ///
    /// ```
    /// use laravel::process::Process;
    /// let process = Process::shell("cat example.txt | grep -i laravel");
    /// ```
    pub fn shell(script: impl Into<String>) -> Self {
        let script = script.into();
        let (program, flag) = if cfg!(windows) { ("cmd", "/C") } else { ("sh", "-c") };

        Self {
            shell: Some(script.clone()),
            ..Self::new([program, flag, &script])
        }
    }

    /// The working directory, relative to the application's base path unless absolute.
    ///
    /// Defaults to the base path.
    pub fn path(mut self, path: impl Into<PathBuf>) -> Self {
        self.path = Some(path.into());
        self
    }

    /// Stop the process with [`ProcessTimedOut`] once it has run this long, such as
    /// `5.minutes()` with [`ToSpan`](crate::time::ToSpan) in scope, or a
    /// `std::time::Duration`. Defaults to 60 seconds. A zero timeout means none,
    /// like [`forever`](Self::forever).
    ///
    /// ```
    /// use laravel::process::Process;
    /// use laravel::time::ToSpan;
    ///
    /// let process = Process::new(["bash", "import.sh"]).timeout(5.minutes());
    /// ```
    pub fn timeout(mut self, timeout: impl Into<ZonedArithmetic>) -> Self {
        self.timeout = limit(timeout);
        self
    }

    /// Let the process run for as long as it takes.
    pub fn forever(mut self) -> Self {
        self.timeout = None;
        self
    }

    /// Stop the process with [`ProcessTimedOut`] once it has gone this long without
    /// any output, such as `30.seconds()` or a `std::time::Duration`. A zero
    /// idle timeout means none.
    pub fn idle_timeout(mut self, timeout: impl Into<ZonedArithmetic>) -> Self {
        self.idle_timeout = limit(timeout);
        self
    }

    /// Set an environment variable for the process.
    ///
    /// The process also inherits the application's environment unless
    /// [`inherit_env(false)`](Self::inherit_env) is set.
    pub fn env(mut self, name: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.insert(name.into(), Some(value.into()));
        self
    }

    /// Set several environment variables for the process.
    pub fn envs<I, K, V>(mut self, variables: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<OsString>,
        V: Into<OsString>,
    {
        self.env.extend(
            variables
                .into_iter()
                .map(|(name, value)| (name.into(), Some(value.into()))),
        );
        self
    }

    /// Remove an inherited environment variable from the process.
    pub fn env_remove(mut self, name: impl Into<OsString>) -> Self {
        self.env.insert(name.into(), None);
        self
    }

    /// Whether the process inherits the application's environment. Defaults to `true`.
    ///
    /// With `false`, the process sees only the variables given with
    /// [`env`](Self::env) and [`envs`](Self::envs), wherever this is called in
    /// the chain. Pass `PATH` yourself if the program relies on it.
    ///
    /// ```
    /// use laravel::process::Process;
    /// let process = Process::new(["node", "render.js"])
    ///     .inherit_env(false)
    ///     .env("NODE_ENV", "production");
    /// ```
    pub fn inherit_env(mut self, inherit: bool) -> Self {
        self.inherit_env = inherit;
        self
    }

    /// Write to the process's standard input, then close it.
    ///
    /// Without input, standard input is empty.
    pub fn input(mut self, input: impl Into<Vec<u8>>) -> Self {
        self.input = Some(input.into());
        self
    }

    /// Don't keep the process's output in its result, to save memory.
    ///
    /// [`on_output`](Self::on_output) and [`RunningProcess::chunks`] still
    /// receive all of it.
    pub fn quietly(mut self) -> Self {
        self.quietly = true;
        self
    }

    /// Call a function with each chunk of output as soon as it's read.
    ///
    /// Chunks from standard output and standard error arrive in the order they
    /// were read, exactly as the process wrote them. A chunk may hold part of a
    /// line, or several lines. For async work with each chunk,
    /// [start](Self::start) the process and read its [`chunks`](RunningProcess::chunks).
    ///
    /// ```no_run
    /// use laravel::process::{OutputKind, Process};
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// Process::new(["npm", "run", "build"])
    ///     .on_output(|output| match output.kind() {
    ///         OutputKind::Stdout => print!("{}", output.text()),
    ///         OutputKind::Stderr => eprint!("{}", output.text()),
    ///     })
    ///     .run()
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn on_output(mut self, callback: impl FnMut(&Output) + Send + 'static) -> Self {
        self.on_output = Some(Box::new(callback));
        self
    }

    /// Run the process and wait for its result.
    ///
    /// A non-zero exit is a result, not an error: chain
    /// [`ensure_successful`](ProcessResult::ensure_successful) to make it one.
    /// Dropping the future, such as when a request is cancelled, kills the process.
    ///
    /// # Errors
    ///
    /// Fails when the process can't start, times out, or its output can't be
    /// read; or, while [faked](fake), when it's a stray process or its sequence
    /// has run out.
    ///
    /// # Panics
    ///
    /// Panics outside a request, command or [`Application::scope`](crate::Application::scope).
    #[track_caller]
    pub fn run(self) -> impl Future<Output = Result<ProcessResult>> + Send {
        // Resolve on first poll so `app.scope(process.run())` works...
        let caller = Location::caller();

        async move {
            let Some(context) = Context::current() else {
                panic!(
                    "`laravel::process::Process::run()` can only be used inside the application: while it handles \
                     a request, or in `Application::scope` (called at {caller})"
                )
            };
            let (invocation, sink) = self.prepare(&context, None);

            if let Some(faked) = context.process_fakes().intercept(&invocation) {
                let faked = faked?;
                if let Some(error) = faked.start_failure(&invocation) {
                    return Err(error);
                }
                return sink.replay(&invocation, &faked);
            }

            let child = spawn(&invocation)?;
            let limits = Limits::of(&invocation);

            let program = invocation.program.to_string_lossy().into_owned();

            driver::drive(child, invocation.input, sink, limits, None, invocation.command, program).await
        }
    }

    /// Start the process and return while it runs.
    ///
    /// Its output is read in the background, so it never waits on a full pipe.
    /// Dropping the [`RunningProcess`] kills the process.
    ///
    /// ```no_run
    /// use laravel::process::Process;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// let mut server = Process::new(["node", "bootstrap/ssr/app.js"]).forever().start()?;
    /// if server.wait_until(|output| output.text().contains("Listening")).await {
    ///     // ...
    /// }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the process can't start, there's no Tokio runtime, or, while
    /// [faked](fake), when it's a stray process or its sequence has run out.
    ///
    /// # Panics
    ///
    /// Panics outside a request, command or [`Application::scope`](crate::Application::scope).
    #[track_caller]
    pub fn start(self) -> Result<RunningProcess> {
        let context = Context::expect("laravel::process::Process::start()");
        let (chunks, receiver) = mpsc::unbounded_channel();
        let (invocation, sink) = self.prepare(&context, Some(chunks));

        if let Some(faked) = context.process_fakes().intercept(&invocation) {
            let faked = faked?;
            if let Some(error) = faked.start_failure(&invocation) {
                return Err(error);
            }
            let result = sink.replay(&invocation, &faked);
            return Ok(RunningProcess::faked(invocation.command, result, receiver));
        }

        tokio::runtime::Handle::try_current()
            .map_err(|error| crate::Error::msg(500, format!("Starting a process requires a Tokio runtime: {error}")))?;
        let child = spawn(&invocation)?;
        let id = child.id().unwrap_or_default();
        let limits = Limits::of(&invocation);
        let (controls, control_receiver) = mpsc::unbounded_channel();
        let command = invocation.command.clone();
        let program = invocation.program.to_string_lossy().into_owned();
        let task = crate::task::spawn(driver::drive(
            child,
            invocation.input,
            sink,
            limits,
            Some(control_receiver),
            invocation.command,
            program,
        ));

        Ok(RunningProcess::started(command, id, task, controls, receiver))
    }

    /// The invocation to run or fake, and where its output goes.
    fn prepare(self, context: &Context, chunks: Option<mpsc::UnboundedSender<Output>>) -> (Invocation, Sink) {
        let base_path = &context.config().app.base_path;
        let path = self.path.map_or_else(|| base_path.clone(), |path| base_path.join(path));
        let command = self.shell.unwrap_or_else(|| display(&self.arguments));
        let mut arguments = self.arguments.into_iter();

        let invocation = Invocation {
            command,
            program: arguments.next().unwrap_or_default(),
            arguments: arguments.collect(),
            path,
            timeout: self.timeout,
            idle_timeout: self.idle_timeout,
            env: self.env,
            inherit_env: self.inherit_env,
            input: self.input,
        };

        (invocation, Sink::new(self.quietly, self.on_output, chunks))
    }
}

impl fmt::Debug for Process {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Process")
            .field("arguments", &self.arguments)
            .field("shell", &self.shell)
            .field("path", &self.path)
            .field("timeout", &self.timeout)
            .field("idle_timeout", &self.idle_timeout)
            .field("inherit_env", &self.inherit_env)
            .field("quietly", &self.quietly)
            .finish_non_exhaustive()
    }
}

/// A process as it was run: its command and options, for fakes and their assertions.
///
/// ```
/// use laravel::process::Invocation;
/// use std::time::Duration;
///
/// fn is_import(process: &Invocation) -> bool {
///     process.command() == "bash import.sh" && process.timeout() == Some(Duration::from_secs(60))
/// }
/// ```
#[derive(Clone, Debug)]
pub struct Invocation {
    command: String,
    program: OsString,
    arguments: Vec<OsString>,
    path: PathBuf,
    timeout: Option<Duration>,
    idle_timeout: Option<Duration>,
    env: BTreeMap<OsString, Option<OsString>>,
    inherit_env: bool,
    input: Option<Vec<u8>>,
}

impl Invocation {
    /// The command line: the arguments quoted for a shell, such as
    /// `ls -la 'my files'`, or a [shell](Process::shell) script as written.
    pub fn command(&self) -> &str {
        &self.command
    }

    /// The program, such as `git`. For a [shell](Process::shell) command, the
    /// shell: `sh` on Unix, `cmd` on Windows.
    pub fn program(&self) -> &OsStr {
        &self.program
    }

    /// The arguments after the program, exactly as given, without quoting. For a
    /// [shell](Process::shell) command, the shell's flag and the script.
    ///
    /// ```
    /// use laravel::process::Invocation;
    ///
    /// fn converts_my_photo(process: &Invocation) -> bool {
    ///     process.program() == "convert" && process.arguments() == ["my photo.png", "out.png"]
    /// }
    /// ```
    pub fn arguments(&self) -> &[OsString] {
        &self.arguments
    }

    /// The working directory, resolved against the application's base path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The timeout, or `None` for a process that runs [forever](Process::forever).
    pub fn timeout(&self) -> Option<Duration> {
        self.timeout
    }

    /// The idle timeout, if one was set.
    pub fn idle_timeout(&self) -> Option<Duration> {
        self.idle_timeout
    }

    /// The value set for an environment variable with [`Process::env`], if any.
    pub fn env(&self, name: impl AsRef<OsStr>) -> Option<&OsStr> {
        self.env.get(name.as_ref()).and_then(Option::as_deref)
    }

    /// Whether the process inherits the application's environment.
    pub fn inherits_env(&self) -> bool {
        self.inherit_env
    }

    /// The standard input written to the process, if any.
    pub fn input(&self) -> Option<&[u8]> {
        self.input.as_deref()
    }
}

/// A chunk of output, as the process wrote it.
///
/// Chunks end wherever a read ended, so one may hold part of a line or several
/// lines. They never split a UTF-8 character, so [`text`](Self::text) is
/// whole for a process writing valid UTF-8.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    kind: OutputKind,
    bytes: Vec<u8>,
}

impl Output {
    pub(super) fn new(kind: OutputKind, bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            kind,
            bytes: bytes.into(),
        }
    }

    /// Which stream the chunk came from.
    pub fn kind(&self) -> OutputKind {
        self.kind
    }

    /// The chunk as text, with invalid UTF-8 replaced.
    pub fn text(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.bytes)
    }

    /// The chunk's bytes, exactly as written.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// Standard output or standard error.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OutputKind {
    /// Standard output.
    Stdout,
    /// Standard error.
    Stderr,
}

/// Start the process, with its output piped for reading.
fn spawn(invocation: &Invocation) -> Result<tokio::process::Child> {
    if invocation.program.is_empty() {
        return Err(crate::Error::msg(500, "A process needs a program to run"));
    }

    let mut command = tokio::process::Command::new(&invocation.program);
    command
        .args(&invocation.arguments)
        .current_dir(&invocation.path)
        .stdin(if invocation.input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if !invocation.inherit_env {
        command.env_clear();
    }
    for (name, value) in &invocation.env {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }

    command.spawn().map_err(|error| failed_to_start(invocation, error))
}

/// Why a process couldn't start, naming its command and directory.
fn failed_to_start(invocation: &Invocation, error: std::io::Error) -> crate::Error {
    let hint = if invocation.program.to_string_lossy().contains(char::is_whitespace) {
        "; pass its arguments as separate items, such as `[\"node\", \"report.js\"]`"
    } else {
        ""
    };
    let message = format!(
        "Failed to start `{}` in `{}`{hint}",
        invocation.command,
        invocation.path.display()
    );

    anyhow::Error::new(error).context(message).into()
}

/// A time limit, where zero, or less, means no limit.
fn limit(limit: impl Into<ZonedArithmetic>) -> Option<Duration> {
    Some(crate::cache::exact_duration(limit)).filter(|limit| !limit.is_zero())
}

/// The arguments as one command line, quoted for a shell.
fn display(arguments: &[OsString]) -> String {
    let words: Vec<Cow<'_, str>> = arguments.iter().map(|argument| argument.to_string_lossy()).collect();

    shlex::try_join(words.iter().map(AsRef::as_ref)).unwrap_or_else(|_| words.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_display_quoted_for_a_shell() {
        let arguments: Vec<OsString> = ["ls", "-la", "my files"].map(OsString::from).into();

        assert_eq!(display(&arguments), "ls -la 'my files'");
    }

    #[test]
    fn shell_commands_display_as_written() {
        let process = Process::shell("cat a.txt | grep b");

        assert_eq!(process.shell.as_deref(), Some("cat a.txt | grep b"));
        assert_eq!(
            process.arguments.last().map(OsString::as_os_str),
            Some(OsStr::new("cat a.txt | grep b"))
        );
    }
}
