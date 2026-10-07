use std::io;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

use super::Console;
use super::output::color_allowed;

mod update;
pub use update::ProgressUpdate;

/// A scoped spinner or progress bar, writing to stderr.
///
/// Finish with `finish`, `cancel`, or `fail`. Dropping an unfinished handle clears
/// its animation and writes a cancellation message. The handle borrows `Console`
/// so other output and prompts cannot interfere with the active display.
/// Redirected output, tests, `NO_COLOR`, and `--no-interaction` use plain start
/// and finish messages, without per-tick output.
///
/// ```no_run
/// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
/// let mut progress = console.progress(3, "Importing records...")?;
/// for _ in 0..3 {
///     // Import a record here.
///     progress.advance(1);
/// }
/// progress.finish("Imported three records.")?;
/// # Ok(()) }
/// ```
#[must_use = "keep the progress handle alive until the operation completes"]
pub struct Progress<'a> {
    output: ProgressOutput<'a>,
    display: Option<cliclack::ProgressBar>,
    updates: ProgressUpdate,
    finished: bool,
}

impl std::fmt::Debug for Progress<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Progress")
            .field("updates", &self.updates)
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
}

impl Console {
    /// Wait for Ctrl+C or, on Unix, SIGTERM, using the server's signal handling.
    /// Captured tests never install signal handlers and this future stays pending.
    /// Create the future before borrowing the console for progress. Use it around
    /// asynchronous work, after prompts have completed.
    /// For graceful shutdown callbacks, use [`Command::trap`](super::Command::trap).
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// let shutdown = console.shutdown();
    /// let spinner = console.spinner("Working...")?;
    /// tokio::select! {
    ///     () = shutdown => {
    ///         spinner.cancel("Cancelled.")?;
    ///         return Err(laravel::console::PromptError::Cancelled.into());
    ///     }
    ///     () = async { /* Work here. */ } => spinner.finish("Done.")?,
    /// }
    /// # Ok(()) }
    /// ```
    pub fn shutdown(&self) -> impl Future<Output = ()> + Send + 'static {
        let captured = self.is_captured();
        async move {
            if captured {
                std::future::pending().await
            } else {
                crate::foundation::shutdown_signal().await;
            }
        }
    }

    /// Start a spinner for work whose length is unknown.
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// let spinner = console.spinner("Connecting...")?;
    /// // Connect to the service here.
    /// spinner.finish("Connected.")?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the initial plain message cannot be written.
    pub fn spinner(&mut self, message: impl Into<String>) -> io::Result<Progress<'_>> {
        Progress::new(self, None, message.into())
    }

    /// Run an asynchronous operation while displaying a spinner.
    ///
    /// The closure runs on the command's task, preserving application context.
    /// Returns its value on success and its original error on failure. Dropping
    /// this future or unwinding clears the animation with a cancellation message.
    /// The console remains borrowed until the operation completes.
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// let value = console.spin("Preparing...", || async {
    ///     tokio::task::yield_now().await;
    ///     Ok(42)
    /// }).await?;
    /// assert_eq!(value, 42);
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Returns the operation's error, or an I/O error writing start/success output.
    pub async fn spin<T, F, Fut>(&mut self, message: impl Into<String>, work: F) -> crate::Result<T>
    where
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = crate::Result<T>> + Send,
    {
        let message = message.into();
        let spinner = self.spinner(message.clone())?;
        match work().await {
            Ok(value) => {
                spinner.finish(message)?;
                Ok(value)
            }
            Err(error) => {
                if matches!(
                    error.downcast_ref::<super::PromptError>(),
                    Some(super::PromptError::Cancelled)
                ) {
                    let _ = spinner.cancel(format!("Cancelled: {message}"));
                } else {
                    let _ = spinner.fail(format!("Failed: {message}"));
                }
                Err(error)
            }
        }
    }

    /// Process a collection sequentially, advancing after each successful callback.
    ///
    /// The iterator must have a known exact length. Returns callback results in
    /// input order. Callbacks receive an owned [`ProgressUpdate`] for changing the
    /// label and hint, and run in the command's application context. Errors stop
    /// iteration and finish the bar with a failure or cancellation message;
    /// panics and dropped futures cancel the bar through its scoped handle.
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// let results = console.progress_each("Updating users", ["Taylor", "Jess"], |name, mut progress| async move {
    ///     progress.with_message(format!("Updating {name}")).with_hint("Saving profile...");
    ///     tokio::task::yield_now().await;
    ///     Ok(name.to_uppercase())
    /// }).await?;
    /// assert_eq!(results, ["TAYLOR", "JESS"]);
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Returns the first callback error, or an I/O error writing start/success output.
    pub async fn progress_each<I, F, Fut, T>(
        &mut self,
        message: impl Into<String>,
        items: I,
        mut work: F,
    ) -> crate::Result<Vec<T>>
    where
        I: IntoIterator + Send,
        I::IntoIter: ExactSizeIterator + Send,
        I::Item: Send,
        F: FnMut(I::Item, ProgressUpdate) -> Fut + Send,
        Fut: Future<Output = crate::Result<T>> + Send,
        T: Send,
    {
        let message = message.into();
        let items = items.into_iter();
        let mut progress = self.progress(items.len() as u64, message.clone())?;
        let mut results = Vec::new();
        for item in items {
            match work(item, progress.updates.copy()).await {
                Ok(result) => {
                    progress.advance(1);
                    results.push(result);
                }
                Err(error) => {
                    let message = progress.updates.message();
                    if matches!(
                        error.downcast_ref::<super::PromptError>(),
                        Some(super::PromptError::Cancelled)
                    ) {
                        let _ = progress.cancel(format!("Cancelled: {message}"));
                    } else {
                        let _ = progress.fail(format!("Failed: {message}"));
                    }
                    return Err(error);
                }
            }
        }
        progress.finish(message)?;
        Ok(results)
    }

    /// Start a group of progress bars and spinners under one heading.
    /// See [`ProgressGroup`] for simultaneous work and completion semantics.
    ///
    /// # Errors
    /// Fails when the initial plain heading cannot be written.
    pub fn progress_group(&mut self, message: impl Into<String>) -> io::Result<ProgressGroup<'_>> {
        ProgressGroup::new(self, message.into())
    }

    /// Start a progress bar with a known total. See [`Progress`] for an example.
    ///
    /// # Errors
    /// Fails when the initial plain message cannot be written.
    pub fn progress(&mut self, total: u64, message: impl Into<String>) -> io::Result<Progress<'_>> {
        Progress::new(self, Some(total), message.into())
    }
}

impl<'a> Progress<'a> {
    fn new(console: &'a mut Console, length: Option<u64>, message: String) -> io::Result<Self> {
        let display = if !console.is_quiet() && console.is_interactive() && color_allowed() {
            let display = match length {
                Some(total) => cliclack::progress_bar(total),
                None => cliclack::spinner(),
            };
            display.start(&message);
            Some(display)
        } else {
            console.write(&message, true)?;
            None
        };
        Ok(Self {
            output: ProgressOutput::Console(console),
            updates: ProgressUpdate::new(display.clone(), length, message),
            display,
            finished: false,
        })
    }

    /// Advance the bar, saturating at its total. Spinners have no numeric progress.
    pub fn advance(&mut self, amount: u64) {
        self.updates.advance(amount);
    }

    /// Update the active label and return this handle for chaining.
    /// Plain output still writes only start and finish messages.
    ///
    /// ```no_run
    /// # fn example(console: &mut laravel::console::Console) -> std::io::Result<()> {
    /// let mut progress = console.progress(3, "Importing...")?;
    /// progress.with_message("Importing users").with_hint("Saving profiles...");
    /// progress.finish("Imported.")?;
    /// # Ok(()) }
    /// ```
    pub fn with_message(&mut self, message: impl Into<String>) -> &mut Self {
        self.updates.with_message(message);
        self
    }

    /// Display a subdued hint below the bar or spinner. An empty string clears it.
    /// See [`Progress::with_message`] for a chaining example.
    pub fn with_hint(&mut self, hint: impl Into<String>) -> &mut Self {
        self.updates.with_hint(hint);
        self
    }

    /// The current completed count, or zero for a spinner.
    pub fn position(&self) -> u64 {
        self.updates.position()
    }

    /// The total count, or `None` for a spinner.
    pub fn length(&self) -> Option<u64> {
        self.updates.length()
    }

    /// Finish successfully and display a final message.
    ///
    /// # Errors
    /// Fails when the final plain message cannot be written.
    pub fn finish(mut self, message: impl AsRef<str>) -> io::Result<()> {
        self.end(message.as_ref(), End::Success)
    }

    /// Finish with a cancellation message. This does not change the command's exit status.
    ///
    /// # Errors
    /// Fails when the final plain message cannot be written.
    pub fn cancel(mut self, message: impl AsRef<str>) -> io::Result<()> {
        self.end(message.as_ref(), End::Cancelled)
    }

    /// Finish with an error message. Return an error or status from the handler separately.
    ///
    /// # Errors
    /// Fails when the final plain message cannot be written.
    pub fn fail(mut self, message: impl AsRef<str>) -> io::Result<()> {
        self.end(message.as_ref(), End::Failed)
    }

    fn end(&mut self, message: &str, end: End) -> io::Result<()> {
        self.finished = true;
        self.updates.close();
        if let ProgressOutput::Group(group) = &self.output {
            group.record(end);
        }
        if let Some(display) = &self.display {
            match end {
                End::Success => display.stop(message),
                End::Cancelled => display.cancel(message),
                End::Failed => display.error(message),
            }
            Ok(())
        } else {
            self.output.write(message)
        }
    }
}

impl Drop for Progress<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let message = format!("Cancelled: {}", self.updates.message());
            let _ = self.end(&message, End::Cancelled);
        }
    }
}

#[derive(Clone, Copy)]
#[repr(u8)]
enum End {
    Success,
    Cancelled,
    Failed,
}

enum ProgressOutput<'a> {
    Console(&'a mut Console),
    Group(&'a dyn GroupOutput),
}

impl ProgressOutput<'_> {
    fn write(&mut self, message: &str) -> io::Result<()> {
        match self {
            Self::Console(console) => console.write(message, true),
            Self::Group(group) => group.write(message),
        }
    }
}

trait GroupOutput: Send + Sync {
    fn write(&self, message: &str) -> io::Result<()>;
    fn record(&self, end: End);
}

/// A scoped group of simultaneous progress bars and spinners.
///
/// Child handles borrow the group, so finish them before finishing the group.
/// The group borrows the console, preventing unrelated output from interfering.
/// A cancelled or failed child makes the final group cancelled or failed, even
/// when `finish` is called. Cliclack presents the final outcome for the whole group.
/// Interactive groups end with a styled closing message and a blank separator.
/// Dropping an unfinished group cancels it. Plain output writes headings and
/// child start/finish messages to stderr, without animation or per-tick output.
///
/// ```no_run
/// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
/// let group = console.progress_group("Preparing application")?;
/// let assets = group.spinner("Building assets...")?;
/// let mut records = group.progress(3, "Importing records...")?;
/// for _ in 0..3 {
///     records.advance(1);
/// }
/// records.finish("Records imported.")?;
/// assets.finish("Assets built.")?;
/// group.finish("Application ready.")?;
/// # Ok(()) }
/// ```
#[must_use = "keep the group alive until its operations complete"]
pub struct ProgressGroup<'a> {
    console: Mutex<&'a mut Console>,
    display: Option<cliclack::MultiProgress>,
    message: String,
    outcome: AtomicU8,
    finished: bool,
}

impl std::fmt::Debug for ProgressGroup<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProgressGroup")
            .field("message", &self.message)
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
}

impl<'a> ProgressGroup<'a> {
    fn new(console: &'a mut Console, message: String) -> io::Result<Self> {
        let display = if !console.is_quiet() && console.is_interactive() && color_allowed() {
            Some(cliclack::multi_progress(&message))
        } else {
            console.write(&message, true)?;
            None
        };
        Ok(Self {
            console: Mutex::new(console),
            display,
            message,
            outcome: AtomicU8::new(End::Success as u8),
            finished: false,
        })
    }

    /// Start a spinner in this group. Multiple child handles may coexist.
    ///
    /// # Errors
    /// Fails when the initial plain message cannot be written.
    pub fn spinner(&self, message: impl Into<String>) -> io::Result<Progress<'_>> {
        self.add(None, message.into())
    }

    /// Start a progress bar in this group. See [`ProgressGroup`] for an example.
    ///
    /// # Errors
    /// Fails when the initial plain message cannot be written.
    pub fn progress(&self, total: u64, message: impl Into<String>) -> io::Result<Progress<'_>> {
        self.add(Some(total), message.into())
    }

    fn add(&self, length: Option<u64>, message: String) -> io::Result<Progress<'_>> {
        let display = if let Some(group) = &self.display {
            let bar = match length {
                Some(total) => cliclack::progress_bar(total),
                None => cliclack::spinner(),
            };
            let bar = group.add(bar);
            bar.start(&message);
            Some(bar)
        } else {
            self.write(&message)?;
            None
        };
        Ok(Progress {
            output: ProgressOutput::Group(self),
            updates: ProgressUpdate::new(display.clone(), length, message),
            display,
            finished: false,
        })
    }

    /// Finish the group. Child cancellations and failures retain their outcome.
    /// This does not change the command's exit status.
    ///
    /// # Errors
    /// Fails when the final message cannot be written.
    pub fn finish(mut self, message: impl AsRef<str>) -> io::Result<()> {
        self.end(message.as_ref(), End::Success)
    }

    /// Cancel the group. A child failure still takes precedence.
    ///
    /// # Errors
    /// Fails when the final message cannot be written.
    pub fn cancel(mut self, message: impl AsRef<str>) -> io::Result<()> {
        self.end(message.as_ref(), End::Cancelled)
    }

    /// Finish the group with an error. Return a handler error separately.
    ///
    /// # Errors
    /// Fails when the final message cannot be written.
    pub fn fail(mut self, message: impl AsRef<str>) -> io::Result<()> {
        self.end(message.as_ref(), End::Failed)
    }

    fn end(&mut self, message: &str, end: End) -> io::Result<()> {
        self.finished = true;
        self.record(end);
        if let Some(display) = &self.display {
            let terminal = console::Term::stderr();
            match self.outcome.load(Ordering::Relaxed) {
                0 => {
                    display.stop();
                    cliclack::outro(message)?;
                }
                1 => {
                    display.cancel();
                    // Cliclack's cancellation footer has fixed text; replace it
                    // with the caller's message after the animation has stopped.
                    if display.length() > 0 {
                        terminal.clear_last_lines(1)?;
                    }
                    cliclack::outro_cancel(message)?;
                }
                _ => {
                    display.error(message);
                    // With no child bars, Cliclack doesn't render a footer.
                    if display.length() == 0 {
                        cliclack::outro_cancel(message)?;
                    }
                }
            }
            terminal.write_line("")
        } else {
            self.write(message)
        }
    }
}

impl GroupOutput for ProgressGroup<'_> {
    fn write(&self, message: &str) -> io::Result<()> {
        self.console
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .write(message, true)
    }

    fn record(&self, end: End) {
        self.outcome.fetch_max(end as u8, Ordering::Relaxed);
    }
}

impl Drop for ProgressGroup<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let message = format!("Cancelled: {}", self.message);
            let _ = self.end(&message, End::Cancelled);
        }
    }
}
