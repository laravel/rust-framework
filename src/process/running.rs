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
/// A background task reads the output as the process runs, so the process
/// never waits on a full pipe. Dropping the handle kills the process and
/// everything it started.
/// [`wait`](Self::wait) for it to finish, or [`stop`](Self::stop) it gracefully.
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
#[must_use = "dropping a `RunningProcess` kills the process"]
pub struct RunningProcess {
    command: String,
    id: u32,
    chunks: Option<Chunks>,
    outcome: Outcome,
}

enum Outcome {
    Running(Driver),
    Faked(Result<ProcessResult>),
}

struct Driver {
    task: JoinHandle<Result<ProcessResult>>,
    controls: mpsc::UnboundedSender<Control>,
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.task.abort();
    }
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
            outcome: Outcome::Running(Driver { task, controls }),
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
            outcome: Outcome::Faked(result),
        }
    }

    /// The command line that's running.
    pub fn command(&self) -> &str {
        &self.command
    }

    /// The operating system's ID for the process, or `0` for a faked process.
    ///
    /// `0` isn't a real process ID. Passed to `kill` or another signal API, it targets the
    /// caller's own process group. Send signals with `signal` instead, which does nothing for a
    /// faked process.
    pub fn id(&self) -> u32 {
        self.id
    }

    /// Whether the process is still running, or its output is still being read.
    pub fn running(&self) -> bool {
        match &self.outcome {
            Outcome::Running(driver) => !driver.task.is_finished(),
            Outcome::Faked(_) => false,
        }
    }

    /// The process's output, a chunk at a time, as it's read.
    ///
    /// The stream includes every chunk since the process started, exactly as the
    /// process wrote it. A chunk may hold part of a line, or several lines.
    /// Chunks stay queued until read. If you won't read a long-running process's
    /// output, start it [quietly](super::Process::quietly) and drop its chunks
    /// with `drop(process.chunks())`. The stream ends when the process closes its
    /// output.
    ///
    /// # Panics
    ///
    /// Panics when the chunks were already taken.
    #[track_caller]
    pub fn chunks(&mut self) -> Chunks {
        let Some(chunks) = self.chunks.take() else {
            panic!("the output of `{}` was already taken", self.command)
        };

        chunks
    }

    /// Wait until a chunk of output satisfies the predicate, such as a server
    /// saying it's ready, then return `true`. Returns `false` if the output ends
    /// first.
    ///
    /// The predicate sees each chunk as it was read, which may hold part of a
    /// line or several lines. [`chunks`](Self::chunks) doesn't return the chunks
    /// read here afterwards.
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
            panic!("the output of `{}` was already taken", self.command)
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
    /// The process runs in its own process group, so the signal also reaches the programs it
    /// started. A faked process ignores signals.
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
    /// Fails when the signal number isn't a valid signal, or the process has already finished.
    #[cfg(unix)]
    pub fn signal(&self, signal: Signal) -> Result<()> {
        let Outcome::Running(driver) = &self.outcome else {
            return Ok(());
        };

        if !is_signal(signal.number()) {
            return Err(crate::Error::msg(
                500,
                format!(
                    "can't send signal {} to `{}`: it isn't a signal",
                    signal.number(),
                    self.command
                ),
            ));
        }

        driver
            .controls
            .send(Control::Signal(signal))
            .map_err(|_| crate::Error::msg(500, format!("the process `{}` has already finished", self.command)))
    }

    /// Stop the process gracefully, and return its result.
    ///
    /// On Unix, this sends [`Signal::Terminate`] to the process and the programs
    /// it started. If the process is still running after the grace period, such
    /// as `10.seconds()` or a `std::time::Duration`, this kills them. On Windows,
    /// this kills the process immediately. A process that finishes on its own
    /// first returns its result as usual. Dropping the future kills the process.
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
    pub async fn stop(self, grace: impl Into<ZonedArithmetic>) -> Result<ProcessResult> {
        let grace = crate::clock::exact_duration(grace);
        drop(self.chunks);

        let mut driver = match self.outcome {
            Outcome::Running(driver) => driver,
            Outcome::Faked(result) => return result,
        };

        #[cfg(unix)]
        {
            let _ = driver.controls.send(Control::Signal(Signal::Terminate));
            if let Ok(joined) = tokio::time::timeout(grace, &mut driver.task).await {
                return result(joined);
            }
        }
        let _ = driver.controls.send(Control::Kill);

        result((&mut driver.task).await)
    }

    /// Wait for the process to finish and return its result.
    ///
    /// Dropping the future, such as when a request is cancelled, kills the process.
    ///
    /// # Errors
    ///
    /// Fails when the process times out or its output can't be read.
    ///
    /// # Panics
    ///
    /// Resumes a panic from the [`on_output`](super::Process::on_output) callback.
    pub async fn wait(self) -> Result<ProcessResult> {
        drop(self.chunks);

        match self.outcome {
            Outcome::Running(mut driver) => result((&mut driver.task).await),
            Outcome::Faked(result) => result,
        }
    }
}

#[cfg(unix)]
fn is_signal(number: i32) -> bool {
    // SAFETY: both calls only write to the set they're given, which lives on this stack...
    unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, number) == 0
    }
}

fn result(joined: std::result::Result<Result<ProcessResult>, JoinError>) -> Result<ProcessResult> {
    match joined {
        Ok(result) => result,
        Err(error) if error.is_panic() => resume_unwind(error.into_panic()),
        Err(error) => Err(error.into()),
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
