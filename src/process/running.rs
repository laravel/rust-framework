use std::fmt;
use std::panic::resume_unwind;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};

use futures_util::{Stream, StreamExt};
use jiff::ZonedArithmetic;
use tokio::sync::mpsc;
use tokio::task::{JoinError, JoinHandle};

use super::driver::Control;
#[cfg(unix)]
use super::driver::Signal;
use super::{Output, ProcessResult};
use crate::Result;

/// A process [started](super::Process::start) in the background.
///
/// Its output is read as it runs, so it never waits on a full pipe. Dropping
/// the handle kills the process. [`wait`](Self::wait) for it to finish, or
/// [`stop`](Self::stop) it gracefully.
///
/// ```no_run
/// use laravel::process::Process;
/// use laravel::stream::StreamExt;
///
/// # async fn example() -> laravel::Result<()> {
/// let mut import = Process::new(["bash", "import.sh"]).forever().start()?;
/// let mut chunks = import.chunks();
///
/// while let Some(output) = chunks.next().await {
///     print!("{}", output.text());
/// }
///
/// let result = import.wait().await?.ensure_successful()?;
/// # Ok(())
/// # }
/// ```
pub struct RunningProcess {
    command: String,
    id: u32,
    chunks: Option<Chunks>,
    outcome: Option<Outcome>,
    controls: Option<mpsc::UnboundedSender<Control>>,
}

enum Outcome {
    Running(JoinHandle<Result<ProcessResult>>),
    Faked(Result<ProcessResult>),
}

impl RunningProcess {
    pub(super) fn started(
        command: String,
        id: u32,
        task: JoinHandle<Result<ProcessResult>>,
        controls: mpsc::UnboundedSender<Control>,
        chunks: mpsc::UnboundedReceiver<Output>,
    ) -> Self {
        Self {
            command,
            id,
            chunks: Some(Chunks(chunks)),
            outcome: Some(Outcome::Running(task)),
            controls: Some(controls),
        }
    }

    pub(super) fn faked(
        command: String,
        result: Result<ProcessResult>,
        chunks: mpsc::UnboundedReceiver<Output>,
    ) -> Self {
        Self {
            command,
            id: 0,
            chunks: Some(Chunks(chunks)),
            outcome: Some(Outcome::Faked(result)),
            controls: None,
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

    /// The process's output, a chunk at a time, as it's read.
    ///
    /// Every chunk since the process started is included, exactly as the
    /// process wrote it: a chunk may hold part of a line, or several lines.
    /// Chunks are queued until read, so a long-running process whose output you
    /// won't read should be started [quietly](super::Process::quietly) with its
    /// chunks dropped: `drop(process.chunks())`. The stream ends when the process
    /// closes its output.
    ///
    /// # Panics
    ///
    /// Panics when the chunks were already taken.
    #[track_caller]
    pub fn chunks(&mut self) -> Chunks {
        let Some(chunks) = self.chunks.take() else {
            panic!("The output of `{}` was already taken", self.command)
        };

        chunks
    }

    /// Wait until a chunk of output satisfies the predicate, such as a server
    /// saying it's ready, then return `true`. Returns `false` if the output ends
    /// first.
    ///
    /// The predicate sees each chunk as it was read, which may hold part of a
    /// line or several lines. Chunks read here aren't returned by
    /// [`chunks`](Self::chunks) afterwards.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let mut server = laravel::process::Process::new(["node", "server.js"]).forever().start()?;
    /// if !server.wait_until(|output| output.text().contains("Listening")).await {
    ///     server.wait().await?.ensure_successful()?;
    /// }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when the chunks were already taken.
    pub async fn wait_until(&mut self, mut predicate: impl FnMut(&Output) -> bool) -> bool {
        let Some(chunks) = self.chunks.as_mut() else {
            panic!("The output of `{}` was already taken", self.command)
        };

        while let Some(output) = chunks.next().await {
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
        let Some(controls) = &self.controls else {
            return Ok(());
        };

        controls
            .send(Control::Signal(signal))
            .map_err(|_| crate::Error::msg(500, format!("The process `{}` has already finished", self.command)))
    }

    /// Stop the process gracefully, and return its result.
    ///
    /// On Unix, the process is sent [`Signal::Terminate`], then killed if it's
    /// still running after the grace period, such as `10.seconds()` or a
    /// `std::time::Duration`. On Windows, it's killed straight away. A process
    /// that finishes on its own first returns its result as usual.
    ///
    /// ```no_run
    /// use laravel::process::Process;
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// let server = Process::new(["node", "bootstrap/ssr/app.js"]).forever().start()?;
    /// // ...
    /// let result = server.stop(10.seconds()).await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the process timed out before it was stopped, or its output can't be read.
    ///
    /// # Panics
    ///
    /// Resumes a panic from the [`on_output`](super::Process::on_output) callback.
    #[cfg_attr(not(unix), allow(unused_variables, reason = "Windows has no termination signal"))]
    pub async fn stop(mut self, grace: impl Into<ZonedArithmetic>) -> Result<ProcessResult> {
        let grace = crate::cache::exact_duration(grace);
        self.chunks = None;

        let task = match self.outcome.take() {
            Some(Outcome::Running(task)) => task,
            Some(Outcome::Faked(result)) => return result,
            None => unreachable!("only `wait` and `stop` take the outcome, and they consume the process"),
        };
        let Some(controls) = self.controls.take() else {
            unreachable!("a started process has its controls")
        };

        // Sending fails only when the driver has finished, and the task has the result...
        #[cfg(unix)]
        let task = {
            let mut task = task;
            let _ = controls.send(Control::Signal(Signal::Terminate));
            match tokio::time::timeout(grace, &mut task).await {
                Ok(joined) => return result(joined),
                Err(_) => task,
            }
        };
        let _ = controls.send(Control::Kill);

        result(task.await)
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
        // Unread chunks are no longer wanted...
        self.chunks = None;

        match self.outcome.take() {
            Some(Outcome::Running(task)) => result(task.await),
            Some(Outcome::Faked(result)) => result,
            None => unreachable!("only `wait` and `stop` take the outcome, and they consume the process"),
        }
    }
}

/// The driver's result, or its panic resumed here.
fn result(joined: std::result::Result<Result<ProcessResult>, JoinError>) -> Result<ProcessResult> {
    match joined {
        Ok(result) => result,
        Err(error) if error.is_panic() => resume_unwind(error.into_panic()),
        Err(error) => Err(error.into()),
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

/// A running process's output, a chunk at a time: a [`Stream`] of [`Output`].
///
/// Read it with [`StreamExt`](crate::stream::StreamExt), in a loop or with `select!`.
pub struct Chunks(mpsc::UnboundedReceiver<Output>);

impl Stream for Chunks {
    type Item = Output;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Option<Output>> {
        self.0.poll_recv(cx)
    }
}

impl fmt::Debug for Chunks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Chunks").finish_non_exhaustive()
    }
}
