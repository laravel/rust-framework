//! Run other programs, such as `git`, `ffmpeg`, or a build script, and read what they wrote.
//!
//! [`run`] runs a command and waits for its [`ProcessResult`]. [`Process`] sets options first,
//! and [`Process::start`] returns a [`RunningProcess`] you can read from, signal, or stop while it
//! runs. [`fake`] replaces processes in tests. The
//! [processes guide](https://github.com/laravel/rust-framework/blob/1.x/docs/processes.md)
//! walks through each of these.
//!
//! Commands are lists of arguments, passed to the program without a shell, so input can't change
//! what runs. [`Process::shell`] opts in to a shell for pipes and globs. Processes start in the
//! application's base path, inherit its environment, and time out after 60 seconds.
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
//!
//! A run returns once the process exits. It doesn't wait for programs the process started in the
//! background, such as a server launched with `&`, and its result leaves out what they write
//! afterward. Passing a whole command line as one argument, such as
//! `Process::new(["node report.js"])`, fails to start, with an error that says to split the
//! arguments. Without an inherited `PATH`, Unix looks for the program in a short default list of
//! directories. A zero or negative timeout means no timeout.
//!
//! On Unix, each process leads its own process group. Signals, [`RunningProcess::stop`],
//! timeouts, and dropping the process reach the whole group, so they also stop the programs it
//! started. Pressing Ctrl+C signals the application but not the process, which stops when the
//! application drops it. When a process exits on its own, programs it started in the background
//! keep running, as does a program that moves to its own process group.
//!
//! Output without a line ending, such as a prompt or a progress bar redrawn with `\r`, reaches
//! [`Process::on_output`] and [`RunningProcess::chunks`] right away. A chunk can end mid-word, so
//! [`RunningProcess::wait_until`] can miss text split across two chunks. A started fake has already
//! finished when `start` returns.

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

use jiff::ZonedDateTimeArithmetic;
use tokio::sync::mpsc;

use crate::Result;
use crate::context::Context;
use crate::time::ExactDuration;
use driver::Sink;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// Run a command with the default options and wait for its result.
///
/// The same as [`Process::new(command).run()`](Process::run). A non-zero exit is a result, not an
/// error. Chain [`ensure_successful`](ProcessResult::ensure_successful) to turn it into one.
///
/// # Errors
///
/// Fails when the process can't start, times out, or its output can't be read. While
/// [faked](fake), it also fails for a stray process or for a sequence that has run out.
///
/// # Panics
///
/// Panics outside a request, a command, or [`Application::scope`](crate::Application::scope).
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
/// it and wait, or [`start`](Self::start) it and continue while it runs.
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
#[must_use = "a process does nothing until it's run or started"]
pub struct Process {
    invocation: Invocation,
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
        let arguments: Vec<OsString> = command.into_iter().map(Into::into).collect();
        let command = display(&arguments);
        let mut arguments = arguments.into_iter();

        Self {
            invocation: Invocation {
                command,
                shell: false,
                program: arguments.next().unwrap_or_default(),
                arguments: arguments.collect(),
                path: PathBuf::new(),
                timeout: Some(DEFAULT_TIMEOUT),
                idle_timeout: None,
                env: BTreeMap::new(),
                inherit_env: true,
                input: None,
            },
            quietly: false,
            on_output: None,
        }
    }

    /// A command line run by the system's shell: `sh -c` on Unix, `cmd /C` on Windows.
    ///
    /// Use it for pipes, redirects, and globs. Never interpolate untrusted input into the script.
    /// Pass the input to [`Process::new`] as an argument instead.
    ///
    /// ```
    /// use laravel::process::Process;
    /// let process = Process::shell("cat example.txt | grep -i laravel");
    /// ```
    pub fn shell(script: impl Into<String>) -> Self {
        let script = script.into();
        let (program, flag) = SHELL;

        let mut process = Self::new([program, flag, &script]);
        process.invocation.command = script;
        process.invocation.shell = true;
        process
    }

    /// The working directory, relative to the application's base path unless absolute.
    ///
    /// Defaults to the base path.
    pub fn path(mut self, path: impl Into<PathBuf>) -> Self {
        self.invocation.path = path.into();
        self
    }

    /// Kill the process and fail with [`ProcessTimedOut`] once it has run this long.
    ///
    /// Takes a span such as `5.minutes()` or a `std::time::Duration`. Defaults to 60 seconds. A
    /// zero or negative timeout means no timeout, like [`forever`](Self::forever).
    ///
    /// ```
    /// use laravel::process::Process;
    /// use laravel::time::ToSpan;
    ///
    /// let process = Process::new(["bash", "import.sh"]).timeout(5.minutes());
    /// ```
    pub fn timeout(mut self, timeout: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.invocation.timeout = limit(timeout);
        self
    }

    /// Remove the timeout, so the process runs until it exits.
    ///
    /// An [`idle_timeout`](Self::idle_timeout) still applies.
    pub fn forever(mut self) -> Self {
        self.invocation.timeout = None;
        self
    }

    /// Kill the process and fail with [`ProcessTimedOut`] once it has gone this long without
    /// writing any output.
    ///
    /// Takes a span such as `30.seconds()` or a `std::time::Duration`. There's no idle timeout by
    /// default, and a zero or negative one means none.
    pub fn idle_timeout(mut self, timeout: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.invocation.idle_timeout = limit(timeout);
        self
    }

    /// Set an environment variable for the process.
    ///
    /// The process also inherits the application's environment unless
    /// you call [`without_inheriting_env`](Self::without_inheriting_env).
    pub fn env(mut self, name: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.invocation.env.insert(name.into(), Some(value.into()));
        self
    }

    /// Set several environment variables for the process, as [`env`](Self::env) does.
    pub fn envs<I, K, V>(mut self, variables: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<OsString>,
        V: Into<OsString>,
    {
        self.invocation.env.extend(
            variables
                .into_iter()
                .map(|(name, value)| (name.into(), Some(value.into()))),
        );
        self
    }

    /// Remove an inherited environment variable from the process.
    pub fn env_remove(mut self, name: impl Into<OsString>) -> Self {
        self.invocation.env.insert(name.into(), None);
        self
    }

    /// Start the process without the application's environment.
    ///
    /// The process sees only the variables given with [`env`](Self::env) and
    /// [`envs`](Self::envs), wherever this call appears in the chain. Pass `PATH`
    /// yourself if the program relies on it.
    ///
    /// ```
    /// use laravel::process::Process;
    /// let process = Process::new(["node", "render.js"])
    ///     .without_inheriting_env()
    ///     .env("NODE_ENV", "production");
    /// ```
    pub fn without_inheriting_env(mut self) -> Self {
        self.invocation.inherit_env = false;
        self
    }

    /// Write to the process's standard input, then close it.
    ///
    /// Without input, standard input is empty.
    pub fn input(mut self, input: impl Into<Vec<u8>>) -> Self {
        self.invocation.input = Some(input.into());
        self
    }

    /// Leave the output out of the process's result, so a process that writes a lot doesn't hold
    /// it all in memory.
    ///
    /// [`ProcessResult::output`] and [`ProcessResult::error_output`] are empty. [`on_output`](Self::on_output)
    /// and [`RunningProcess::chunks`] still receive every chunk.
    pub fn quietly(mut self) -> Self {
        self.quietly = true;
        self
    }

    /// Call a function with each chunk of output as soon as it's read.
    ///
    /// Chunks from standard output and standard error arrive in the order they were read, exactly
    /// as the process wrote them. A chunk may hold part of a line, or several lines. The callback
    /// runs on the task that reads the output, so a slow callback delays reading. For async work
    /// with each chunk, [start](Self::start) the process and read its
    /// [`chunks`](RunningProcess::chunks).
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
    /// A non-zero exit is a result, not an error. Chain
    /// [`ensure_successful`](ProcessResult::ensure_successful) to turn it into an error.
    /// Dropping the future, such as when a request is cancelled, kills the process.
    ///
    /// # Errors
    ///
    /// Fails when the process can't start, times out, or its output can't be
    /// read. While [faked](fake), it also fails for a stray process or for a
    /// sequence that has run out.
    ///
    /// # Panics
    ///
    /// Panics outside a request, a command, or [`Application::scope`](crate::Application::scope).
    #[track_caller]
    pub fn run(self) -> impl Future<Output = Result<ProcessResult>> + Send {
        let caller = Location::caller();

        async move {
            let context = Context::expect_for("laravel::process::Process::run()", caller);
            let (invocation, sink) = self.prepare(&context, None);

            if let Some(faked) = context.part::<crate::process::Fakes>().intercept(&invocation) {
                return sink.replay(&invocation, &faked?);
            }

            let child = spawn(&invocation)?;

            driver::drive(child, invocation, sink, None).await
        }
    }

    /// Start the process and return a [`RunningProcess`] while it runs.
    ///
    /// A background task reads the output, so the process never waits on a full pipe. Dropping
    /// the [`RunningProcess`] kills the process.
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
    /// Fails when the process can't start. While [faked](fake), it also fails
    /// for a stray process or for a sequence that has run out.
    ///
    /// # Panics
    ///
    /// Panics outside a request, a command, or [`Application::scope`](crate::Application::scope).
    #[track_caller]
    pub fn start(self) -> Result<RunningProcess> {
        let context = Context::expect("laravel::process::Process::start()");
        let (chunks, receiver) = mpsc::unbounded_channel();
        let (invocation, sink) = self.prepare(&context, Some(chunks));

        if let Some(faked) = context.part::<crate::process::Fakes>().intercept(&invocation) {
            let result = sink.replay(&invocation, &faked?);
            return Ok(RunningProcess::faked(invocation.command, result, receiver));
        }

        let child = spawn(&invocation)?;
        let id = child.id();

        let command = invocation.command.clone();
        let (controls, control_receiver) = mpsc::unbounded_channel();
        let task = crate::task::spawn(driver::drive(child, invocation, sink, Some(control_receiver)));

        Ok(RunningProcess::started(command, id, task, controls, receiver))
    }

    fn prepare(self, context: &Context, chunks: Option<mpsc::UnboundedSender<Output>>) -> (Invocation, Sink) {
        let base_path = &context.config().app.base_path;
        let mut invocation = self.invocation;
        invocation.path = if invocation.path.as_os_str().is_empty() {
            base_path.clone()
        } else {
            base_path.join(&invocation.path)
        };

        (invocation, Sink::new(self.quietly, self.on_output, chunks))
    }
}

impl fmt::Debug for Process {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Process")
            .field("invocation", &self.invocation)
            .field("quietly", &self.quietly)
            .finish_non_exhaustive()
    }
}

/// A process as it ran, with its command and options, for fakes and their assertions.
///
/// ```
/// use laravel::process::Invocation;
/// use laravel::time::ToSpan;
///
/// fn is_import(process: &Invocation) -> bool {
///     process.command() == "bash import.sh" && process.timeout() == Some(1.minutes().into())
/// }
/// ```
#[derive(Clone)]
pub struct Invocation {
    command: String,
    shell: bool,
    program: OsString,
    arguments: Vec<OsString>,
    path: PathBuf,
    timeout: Option<Duration>,
    idle_timeout: Option<Duration>,
    env: BTreeMap<OsString, Option<OsString>>,
    inherit_env: bool,
    input: Option<Vec<u8>>,
}

impl fmt::Debug for Invocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Invocation")
            .field("command", &self.command)
            .field("path", &self.path)
            .field("timeout", &self.timeout)
            .field("idle_timeout", &self.idle_timeout)
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .field("inherit_env", &self.inherit_env)
            .finish_non_exhaustive()
    }
}

impl Invocation {
    /// The command line: the arguments quoted for a shell, such as `ls -la 'my files'`, or a
    /// [shell](Process::shell) script as written. Fake patterns and assertions match against it.
    pub fn command(&self) -> &str {
        &self.command
    }

    /// The program, such as `git`. For a [shell](Process::shell) command, the
    /// program is the shell: `sh` on Unix, `cmd` on Windows.
    pub fn program(&self) -> &OsStr {
        &self.program
    }

    /// The arguments after the program, exactly as given, without quoting. For a
    /// [shell](Process::shell) command, the arguments are the shell's flag and the script.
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
    pub fn timeout(&self) -> Option<ExactDuration> {
        self.timeout.map(ExactDuration::from)
    }

    /// The idle timeout, if one was set.
    pub fn idle_timeout(&self) -> Option<ExactDuration> {
        self.idle_timeout.map(ExactDuration::from)
    }

    /// The value set for an environment variable with [`Process::env`] or [`Process::envs`].
    ///
    /// Returns `None` for an inherited variable, or one removed with [`Process::env_remove`].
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
/// A chunk ends where a read ended, so a chunk may hold part of a line or several
/// lines. Chunks never split a UTF-8 character, so [`text`](Self::text) is
/// whole for a process that writes valid UTF-8.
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

fn spawn(invocation: &Invocation) -> Result<tokio::process::Child> {
    if invocation.program.is_empty() {
        return Err(crate::error::fail("a process needs a program to run"));
    }

    let mut command = if invocation.shell {
        shell(&invocation.command)
    } else {
        let mut command = tokio::process::Command::new(&invocation.program);
        command.args(&invocation.arguments);
        command
    };
    command
        .current_dir(&invocation.path)
        .stdin(if invocation.input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // Lead a new process group, so timeouts, drops and signals reach everything the process starts...
    #[cfg(unix)]
    command.process_group(0);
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

/// The system's shell and the flag that runs a script with it.
const SHELL: (&str, &str) = if cfg!(windows) { ("cmd", "/C") } else { ("sh", "-c") };

/// A command that runs `script` with the system's shell: `sh -c` on Unix, `cmd /S /C` on Windows.
pub(crate) fn shell(script: &str) -> tokio::process::Command {
    let (program, flag) = SHELL;
    let mut command = tokio::process::Command::new(program);
    #[cfg(windows)]
    command.raw_arg(cmd_arguments(flag, script));
    #[cfg(not(windows))]
    command.arg(flag).arg(script);
    command
}

/// `cmd`'s arguments for `script`. `cmd` splits its own command line, so the script goes verbatim,
/// and `/S` strips just the quotes around it. Quoting it as a program argument would escape its
/// quotes as `\"`, which `cmd` runs as written.
#[cfg(any(windows, test))]
fn cmd_arguments(flag: &str, script: &str) -> String {
    format!("/S {flag} \"{script}\"")
}

fn failed_to_start(invocation: &Invocation, error: std::io::Error) -> crate::Error {
    let hint = if invocation.program.to_string_lossy().contains(char::is_whitespace) {
        "; pass its arguments as separate items, such as `[\"node\", \"report.js\"]`"
    } else {
        ""
    };
    let message = format!(
        "failed to start `{}` in `{}`{hint}",
        invocation.command,
        invocation.path.display()
    );

    anyhow::Error::new(error).context(message).into()
}

fn limit(limit: impl Into<ZonedDateTimeArithmetic>) -> Option<Duration> {
    Some(crate::clock::exact_duration(limit)).filter(|limit| !limit.is_zero())
}

fn display(arguments: &[OsString]) -> String {
    let words: Vec<Cow<'_, str>> = arguments.iter().map(|argument| argument.to_string_lossy()).collect();

    shlex::try_join(words.iter().map(AsRef::as_ref)).unwrap_or_else(|_| words.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmd_receives_the_script_verbatim() {
        assert_eq!(
            cmd_arguments("/C", r#"echo "two words" | findstr "two" > C:\out\"#),
            r#"/S /C "echo "two words" | findstr "two" > C:\out\""#
        );
    }
}
