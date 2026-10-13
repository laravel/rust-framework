use std::fmt;
use std::panic::resume_unwind;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};

use futures_util::{Stream, StreamExt};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::driver::Signal;
use super::{Output, ProcessResult};
use crate::Result;

/// A process [started](super::Process::start) in the background.
///
/// Its output is read as it runs, so it never waits on a full pipe. Dropping
/// the handle kills the process; [`wait`](Self::wait) for it to finish.
///
/// ```no_run
/// use laravel::process::Process;
/// use laravel::stream::StreamExt;
///
/// # async fn example() -> laravel::Result<()> {
/// let mut import = Process::new(["bash", "import.sh"]).forever().start()?;
/// let mut lines = import.lines();
///
/// while let Some(output) = lines.next().await {
///     println!("{}", output.line);
/// }
///
/// let result = import.wait().await?.ensure_successful()?;
/// # Ok(())
/// # }
/// ```
pub struct RunningProcess {
    command: String,
    id: u32,
    lines: Option<Lines>,
    outcome: Option<Outcome>,
    signals: Option<mpsc::UnboundedSender<Signal>>,
}

enum Outcome {
    Running(JoinHandle<Result<ProcessResult>>),
    Faked(ProcessResult),
}

impl RunningProcess {
    pub(super) fn started(
        command: String,
        id: u32,
        task: JoinHandle<Result<ProcessResult>>,
        signals: mpsc::UnboundedSender<Signal>,
        lines: mpsc::UnboundedReceiver<Output>,
    ) -> Self {
        Self {
            command,
            id,
            lines: Some(Lines(lines)),
            outcome: Some(Outcome::Running(task)),
            signals: Some(signals),
        }
    }

    pub(super) fn faked(command: String, result: ProcessResult, lines: mpsc::UnboundedReceiver<Output>) -> Self {
        Self {
            command,
            id: 0,
            lines: Some(Lines(lines)),
            outcome: Some(Outcome::Faked(result)),
            signals: None,
        }
    }

    /// The command line that's running.
    pub fn command(&self) -> &str {
        &self.command
    }

    /// The operating system's ID for the process, or `0` for a faked process.
    pub fn id(&self) -> u32 {
        self.id
    }

    /// Whether the process is still running, or its output is still being read.
    pub fn running(&self) -> bool {
        match &self.outcome {
            Some(Outcome::Running(task)) => !task.is_finished(),
            _ => false,
        }
    }

    /// The process's output, line by line, as it's written.
    ///
    /// Every line since the process started is included. Lines are queued until
    /// read, so a long-running process whose output you won't read should be
    /// started [quietly](super::Process::quietly) with its lines dropped:
    /// `drop(process.lines())`. The stream ends when the process closes its output.
    ///
    /// # Panics
    ///
    /// Panics when the lines were already taken.
    #[track_caller]
    pub fn lines(&mut self) -> Lines {
        let Some(lines) = self.lines.take() else {
            panic!("The lines of `{}` were already taken", self.command)
        };

        lines
    }

    /// Wait until a line of output satisfies the predicate, such as a server
    /// saying it's ready, then return `true`. Returns `false` if the output ends
    /// first.
    ///
    /// Lines read here aren't returned by [`lines`](Self::lines) afterwards.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let mut server = laravel::process::Process::new(["node", "server.js"]).forever().start()?;
    /// if !server.wait_until(|output| output.line.contains("Listening")).await {
    ///     server.wait().await?.ensure_successful()?;
    /// }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when the lines were already taken.
    pub async fn wait_until(&mut self, mut predicate: impl FnMut(&Output) -> bool) -> bool {
        let Some(lines) = self.lines.as_mut() else {
            panic!("The lines of `{}` were already taken", self.command)
        };

        while let Some(output) = lines.next().await {
            if predicate(&output) {
                return true;
            }
        }

        false
    }

    /// Send a signal to the process, such as [`Signal::Terminate`] or [`Signal::User2`].
    ///
    /// Signals to a faked process are ignored.
    ///
    /// ```no_run
    /// use laravel::console::Signal;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// let process = laravel::process::Process::new(["bash", "import.sh"]).start()?;
    /// process.signal(Signal::Terminate)?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the process has already finished.
    #[cfg(unix)]
    pub fn signal(&self, signal: Signal) -> Result<()> {
        let Some(signals) = &self.signals else {
            return Ok(());
        };

        signals
            .send(signal)
            .map_err(|_| crate::Error::msg(500, format!("The process `{}` has already finished", self.command)))
    }

    /// Wait for the process to finish and return its result.
    ///
    /// # Errors
    ///
    /// Fails when the process times out or its output can't be read.
    ///
    /// # Panics
    ///
    /// Resumes a panic from the [`on_output`](super::Process::on_output) callback.
    pub async fn wait(mut self) -> Result<ProcessResult> {
        // Unread lines are no longer wanted...
        self.lines = None;

        match self.outcome.take() {
            Some(Outcome::Running(task)) => match task.await {
                Ok(result) => result,
                Err(error) if error.is_panic() => resume_unwind(error.into_panic()),
                Err(error) => Err(error.into()),
            },
            Some(Outcome::Faked(result)) => Ok(result),
            None => unreachable!("only `wait` takes the outcome, and it consumes the process"),
        }
    }
}

impl Drop for RunningProcess {
    fn drop(&mut self) {
        // Cancelling the task drops the child, which kills it...
        if let Some(Outcome::Running(task)) = &self.outcome {
            task.abort();
        }
    }
}

impl fmt::Debug for RunningProcess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunningProcess")
            .field("command", &self.command)
            .field("id", &self.id)
            .field("running", &self.running())
            .finish_non_exhaustive()
    }
}

/// A running process's output, line by line: a [`Stream`] of [`Output`].
///
/// Read it with [`StreamExt`](crate::stream::StreamExt), in a loop or with `select!`.
pub struct Lines(mpsc::UnboundedReceiver<Output>);

impl Stream for Lines {
    type Item = Output;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Option<Output>> {
        self.0.poll_recv(cx)
    }
}

impl fmt::Debug for Lines {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Lines").finish_non_exhaustive()
    }
}
