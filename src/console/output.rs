use std::io::{self, IsTerminal, Write};

use comfy_table::{
    Attribute, Cell, ContentArrangement, Table,
    presets::{NOTHING, UTF8_FULL_CONDENSED},
};

use super::Verbosity;
use super::prompt::{Choice, ChoicePrompt, Interaction, MultiselectPrompt, Prompt};

/// A command's output and interactive input.
///
/// Plain lines and tables use stdout; informational and diagnostic messages,
/// success and step messages, prompts and progress use stderr.
/// Styling is disabled for redirected streams, `NO_COLOR`, and in-process tests.
#[derive(Debug)]
pub struct Console {
    output: Output,
    pub(super) interaction: Interaction,
    pub(super) no_interaction: bool,
    verbosity: Verbosity,
    pub(crate) questions: Vec<String>,
    pub(crate) signals: super::signals::ScriptedSignals,
    /// The streams a write failed on, which later writes skip...
    closed: Closed,
    /// The first failed write the command hasn't seen, which it ends with...
    failure: Option<io::Error>,
}

#[derive(Debug, Default)]
struct Closed {
    stdout: bool,
    stderr: bool,
}

impl Closed {
    const fn contains(&self, stream: Stream) -> bool {
        match stream {
            Stream::Stdout => self.stdout,
            Stream::Stderr => self.stderr,
        }
    }

    const fn insert(&mut self, stream: Stream) {
        match stream {
            Stream::Stdout => self.stdout = true,
            Stream::Stderr => self.stderr = true,
        }
    }
}

#[derive(Debug)]
enum Output {
    Terminal,
    Captured {
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
    /// Stdout that nothing reads anymore, as with `| head` after its lines.
    #[cfg(test)]
    ClosedStdout {
        stderr: Vec<u8>,
    },
}

/// Why a write failed when the terminal's output stopped being read, such as
/// by `head` once it has its lines: the command can end quietly.
#[derive(Debug, thiserror::Error)]
#[error("the console's output was closed")]
pub(crate) struct OutputClosed;

impl OutputClosed {
    /// Whether an error is the console's own output being closed, rather than
    /// another pipe, such as a child process's input.
    pub(crate) fn is(error: &crate::Error) -> bool {
        error
            .downcast_ref::<io::Error>()
            .and_then(io::Error::get_ref)
            .is_some_and(|inner| inner.is::<Self>())
    }

    /// The error a write to the terminal fails with once its reader has gone.
    fn mark(error: io::Error) -> io::Error {
        match error.kind() {
            io::ErrorKind::BrokenPipe => io::Error::new(io::ErrorKind::BrokenPipe, Self),
            _ => error,
        }
    }
}

#[derive(Clone, Copy)]
enum Stream {
    Stdout,
    Stderr,
}

impl Console {
    /// Register a synchronous callback for one or more signals during this invocation, as
    /// [`Command::trap`](super::Command::trap) does for command structs.
    ///
    /// ```no_run
    /// use std::sync::Arc;
    /// use std::sync::atomic::{AtomicBool, Ordering};
    /// use laravel::console::{Console, Signal, command};
    ///
    /// /// Process pending jobs until stopped.
    /// #[command("work")]
    /// async fn work(console: &mut Console) -> laravel::Result<()> {
    ///     let stopping = Arc::new(AtomicBool::new(false));
    ///     let stop = Arc::clone(&stopping);
    ///     console.trap([Signal::Interrupt, Signal::Terminate], move |_| stop.store(true, Ordering::Relaxed))?;
    ///
    ///     while !stopping.load(Ordering::Relaxed) {
    ///         tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    ///     }
    ///
    ///     Ok(())
    /// }
    /// # fn main() {}
    /// ```
    ///
    /// # Errors
    ///
    /// Fails for an empty signal selection, an unsupported or uncatchable signal, or an OS
    /// registration failure.
    ///
    /// # Panics
    ///
    /// Panics outside a command invocation.
    #[track_caller]
    pub fn trap(
        &self,
        signals: impl Into<super::Signals>,
        callback: impl FnMut(super::Signal) + Send + 'static,
    ) -> std::io::Result<()> {
        super::signals::trap("Console::trap()", signals.into(), callback)
    }

    pub(crate) fn terminal() -> Self {
        Self {
            output: Output::Terminal,
            interaction: Interaction::Terminal,
            no_interaction: false,
            verbosity: Verbosity::Normal,
            questions: Vec::new(),
            signals: super::signals::ScriptedSignals::default(),
            closed: Closed::default(),
            failure: None,
        }
    }

    pub(crate) fn captured() -> Self {
        Self {
            output: Output::Captured {
                stdout: Vec::new(),
                stderr: Vec::new(),
            },
            interaction: Interaction::Disabled,
            no_interaction: false,
            verbosity: Verbosity::Normal,
            questions: Vec::new(),
            signals: super::signals::ScriptedSignals::default(),
            closed: Closed::default(),
            failure: None,
        }
    }

    /// A console whose stdout nothing reads anymore, with captured stderr.
    #[cfg(test)]
    pub(crate) fn with_closed_stdout() -> Self {
        Self {
            output: Output::ClosedStdout { stderr: Vec::new() },
            ..Self::captured()
        }
    }

    pub(crate) const fn is_captured(&self) -> bool {
        !matches!(self.output, Output::Terminal)
    }

    pub(crate) fn into_output(self) -> (String, String) {
        match self.output {
            Output::Captured { stdout, stderr } => (
                String::from_utf8_lossy(&stdout).into_owned(),
                String::from_utf8_lossy(&stderr).into_owned(),
            ),
            Output::Terminal => (String::new(), String::new()),
            #[cfg(test)]
            Output::ClosedStdout { stderr } => (String::new(), String::from_utf8_lossy(&stderr).into_owned()),
        }
    }

    pub(crate) const fn disable_interaction(&mut self) {
        self.no_interaction = true;
    }

    pub(super) const fn set_verbosity(&mut self, verbosity: Verbosity) {
        self.verbosity = verbosity;
    }

    /// Whether a real interactive terminal is available for custom terminal UI.
    ///
    /// Returns false for captured tests, `--no-interaction`, or redirected stdin
    /// or stderr. Scripted answers to the built-in prompt helpers still work in
    /// tests even when this returns false.
    ///
    /// ```no_run
    /// # fn example(console: &mut laravel::console::Console) -> std::io::Result<()> {
    /// if console.is_interactive() {
    ///     console.info("Interactive terminal available.");
    /// }
    /// # Ok(()) }
    /// ```
    #[must_use]
    pub fn is_interactive(&self) -> bool {
        !self.is_captured() && !self.no_interaction && io::stdin().is_terminal() && io::stderr().is_terminal()
    }

    /// Whether progress displays may animate: someone is watching stderr, whatever stdin is.
    pub(super) fn can_animate(&self) -> bool {
        !self.is_captured() && !self.no_interaction && io::stderr().is_terminal()
    }

    /// The exact output level selected by the global quiet and verbose flags.
    ///
    /// ```no_run
    /// # fn example(console: &laravel::console::Console) {
    /// use laravel::console::Verbosity;
    /// if console.verbosity() == Verbosity::VeryVerbose {
    ///     // This branch runs at -vv, but not at -vvv...
    /// }
    /// # }
    /// ```
    #[must_use]
    pub const fn verbosity(&self) -> Verbosity {
        self.verbosity
    }

    /// Whether ordinary output and progress are suppressed (`-q` or `--quiet`).
    #[must_use]
    pub fn is_quiet(&self) -> bool {
        self.verbosity == Verbosity::Quiet
    }

    /// Whether verbose details are enabled (`-v`, `-vv` or `-vvv`).
    #[must_use]
    pub fn is_verbose(&self) -> bool {
        self.verbosity >= Verbosity::Verbose
    }

    /// Whether very verbose details are enabled (`-vv` or `-vvv`).
    #[must_use]
    pub fn is_very_verbose(&self) -> bool {
        self.verbosity >= Verbosity::VeryVerbose
    }

    /// Whether debugging details are enabled (`-vvv` or higher).
    #[must_use]
    pub fn is_debug(&self) -> bool {
        self.verbosity >= Verbosity::Debug
    }

    /// Write a plain diagnostic line to stderr at verbose verbosity or higher.
    ///
    /// ```no_run
    /// # fn example(console: &mut laravel::console::Console) {
    /// console.verbose("Reading configuration...");
    /// console.very_verbose("Checking each configuration entry...");
    /// console.debug("Configuration loaded from .env");
    /// # }
    /// ```
    pub fn verbose(&mut self, message: impl AsRef<str>) {
        self.write_line(Stream::Stderr, message.as_ref(), Verbosity::Verbose);
    }

    /// Write a plain diagnostic line to stderr at very verbose verbosity or higher.
    pub fn very_verbose(&mut self, message: impl AsRef<str>) {
        self.write_line(Stream::Stderr, message.as_ref(), Verbosity::VeryVerbose);
    }

    /// Write a plain diagnostic line to stderr at debug verbosity.
    pub fn debug(&mut self, message: impl AsRef<str>) {
        self.write_line(Stream::Stderr, message.as_ref(), Verbosity::Debug);
    }

    /// Write a line to stdout, without adding styling or changing supplied escape sequences.
    ///
    /// Applications can format custom colors with the `console` crate:
    ///
    /// ```no_run
    /// # fn example(console: &mut laravel::console::Console) {
    /// console.line(console::style("Hello!").cyan().bold().to_string());
    /// # }
    /// ```
    pub fn line(&mut self, message: impl AsRef<str>) {
        self.write_line(Stream::Stdout, message.as_ref(), Verbosity::Normal);
    }

    /// Write inline styled markup to stdout, followed by a newline.
    ///
    /// Supports `fg`, `bg`, and `options` attributes, closed with `</>`. Nested tags inherit
    /// and restore outer formatting. Colors include ANSI names, Tailwind CSS v4.3.3 shades,
    /// and `#rgb` / `#rrggbb`. Options are `bold`, `underscore`, `blink`, `reverse`, `conceal`.
    /// Use [`escape_markup`](super::escape_markup) for interpolated literal or untrusted text.
    ///
    /// Unknown or invalid tags and their matching `</>` remain literal. Unclosed styles end
    /// at this call; unmatched `</>` remains literal. `\<` and `\\` escape `<` and `\`.
    /// Raw terminal escapes and control characters except newlines and tabs are removed.
    /// Captured, redirected, `NO_COLOR`, and `TERM=dumb` output omits recognized tags and
    /// styling. Quiet mode suppresses the line, just like [`line`](Self::line).
    ///
    /// ```no_run
    /// # fn example(console: &mut laravel::console::Console) {
    /// console.markup("<fg=sky-400>Hello, Taylor.</>");
    /// console.markup("<fg=black;bg=cyan> Notice </> <fg=emerald-400;options=bold>Ready</>");
    /// # }
    /// ```
    pub fn markup(&mut self, message: impl AsRef<str>) {
        use super::markup::Colors;

        if self.is_quiet() || self.closed.contains(Stream::Stdout) {
            return;
        }

        let terminal = console::Term::stdout();
        let colors = if self.is_captured()
            || !io::stdout().is_terminal()
            || !color_allowed()
            || !terminal.features().colors_supported()
        {
            Colors::Plain
        } else if terminal.features().true_colors_supported() {
            Colors::Rgb
        } else if std::env::var("TERM").is_ok_and(|term| term.contains("256color")) {
            Colors::Indexed
        } else {
            Colors::Ansi
        };

        self.line(super::markup::render(message.as_ref(), colors));
    }

    pub(crate) fn help(&mut self, help: &super::clap::builder::StyledStr) {
        let message = if !self.is_captured() && io::stdout().is_terminal() && color_allowed() {
            help.ansi().to_string()
        } else {
            help.to_string()
        };

        self.line(message.trim_end());
    }

    /// Write a blank line to stdout.
    ///
    /// ```no_run
    /// # fn example(console: &mut laravel::console::Console) {
    /// console.info("Import complete.");
    /// console.new_line();
    /// console.line("Next steps...");
    /// # }
    /// ```
    pub fn new_line(&mut self) {
        self.line("");
    }

    /// Display an informational message on stderr with a blue dot.
    /// Captured, redirected and color-disabled output is a plain line.
    pub fn info(&mut self, message: impl AsRef<str>) {
        self.message(message.as_ref(), console::style("●").blue());
    }

    /// Display a successful operation on stderr with a green solid diamond.
    /// Captured, redirected and color-disabled output is a plain line.
    ///
    /// ```no_run
    /// # fn example(console: &mut laravel::console::Console) {
    /// console.success("Application installed.");
    /// # }
    /// ```
    pub fn success(&mut self, message: impl AsRef<str>) {
        self.message(message.as_ref(), console::style("◆").green());
    }

    /// Display a step in a process on stderr with a green hollow diamond.
    ///
    /// ```no_run
    /// # fn example(console: &mut laravel::console::Console) {
    /// console.step("Installing dependencies...");
    /// # }
    /// ```
    pub fn step(&mut self, message: impl AsRef<str>) {
        self.message(message.as_ref(), console::style("◇").green());
    }

    /// Display a warning on stderr with a yellow triangle.
    /// Captured, redirected and color-disabled output is a plain line.
    pub fn warn(&mut self, message: impl AsRef<str>) {
        self.message(message.as_ref(), console::style("▲").yellow());
    }

    /// Display an error on stderr with a red square, including in quiet mode.
    /// Captured, redirected and color-disabled output is a plain line.
    pub fn error(&mut self, message: impl AsRef<str>) {
        self.message_at(message.as_ref(), console::style("■").red(), Verbosity::Quiet);
    }

    pub(crate) fn argument_error(&mut self, error: &clap::Error) {
        let message = error.to_string();
        let mut paragraphs = message.strip_prefix("error: ").unwrap_or(&message).split("\n\n");
        let original = paragraphs.next().unwrap_or_default();
        let normalized = parser_message(error);
        let headline = normalized.as_deref().unwrap_or(original);
        let paragraphs = paragraphs.skip_while(|paragraph| {
            normalized.is_some() && !paragraph.starts_with("Usage:") && !paragraph.starts_with("For more information,")
        });
        let message = std::iter::once(headline)
            .chain(paragraphs)
            .filter(|paragraph| !paragraph.trim_start().starts_with("tip:"))
            .collect::<Vec<_>>()
            .join("\n\n");
        self.error(message.trim_end());
    }

    /// Display a titled note on stderr. Redirected and captured output is plain text.
    ///
    /// ```no_run
    /// # fn example(console: &mut laravel::console::Console) {
    /// console.note("Next steps", "Review your configuration, then run the import.");
    /// # }
    /// ```
    pub fn note(&mut self, title: impl AsRef<str>, message: impl AsRef<str>) {
        if self.is_quiet() || self.closed.contains(Stream::Stderr) {
            return;
        }

        let result = if self.styles_stderr() {
            cliclack::note(title.as_ref(), message.as_ref())
        } else {
            self.write_status(&format!("{}\n{}", title.as_ref(), message.as_ref()))
        };
        self.record(Stream::Stderr, result);
    }

    /// Fail with the error of the first write that failed, such as once
    /// nothing reads stdout. The output methods don't return errors: after a
    /// write to stdout or stderr fails, they skip later writes to that stream,
    /// and the command ends with the failure when it returns. A command that
    /// writes in a long loop can call this to stop early.
    ///
    /// ```no_run
    /// # fn example(console: &mut laravel::console::Console, rows: Vec<String>) -> std::io::Result<()> {
    /// for row in rows {
    ///     console.line(row);
    ///     console.ensure_written()?;
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when a write failed. It returns the error once; the command
    /// then ends with it, unless it handles the error.
    pub fn ensure_written(&mut self) -> io::Result<()> {
        self.take_failure().map_or(Ok(()), Err)
    }

    /// The first write failure that the command hasn't seen yet.
    pub(crate) const fn take_failure(&mut self) -> Option<io::Error> {
        self.failure.take()
    }

    fn message(&mut self, message: &str, marker: console::StyledObject<&str>) {
        self.message_at(message, marker, Verbosity::Normal);
    }

    fn message_at(&mut self, message: &str, marker: console::StyledObject<&str>, minimum: Verbosity) {
        if self.verbosity < minimum || self.closed.contains(Stream::Stderr) {
            return;
        }

        let result = if self.styles_stderr() {
            self.try_write_line(
                Stream::Stderr,
                &format!("{} {}", marker.force_styling(true), message.replace('\n', "\n  ")),
            )
        } else {
            self.try_write_line(Stream::Stderr, message)
        };
        self.record(Stream::Stderr, result);
    }

    fn styles_stderr(&self) -> bool {
        !self.is_captured() && io::stderr().is_terminal() && color_allowed()
    }

    /// Write a plain status line to stderr, unless quiet.
    pub(super) fn write_status(&mut self, message: &str) -> io::Result<()> {
        if self.verbosity < Verbosity::Normal {
            return Ok(());
        }

        self.try_write_line(Stream::Stderr, message)
    }

    fn write_line(&mut self, stream: Stream, message: &str, minimum: Verbosity) {
        if self.verbosity < minimum || self.closed.contains(stream) {
            return;
        }

        let result = self.try_write_line(stream, message);
        self.record(stream, result);
    }

    fn try_write_line(&mut self, stream: Stream, message: &str) -> io::Result<()> {
        match (&mut self.output, stream) {
            (Output::Terminal, Stream::Stdout) => {
                writeln!(io::stdout().lock(), "{message}").map_err(OutputClosed::mark)
            }
            (Output::Terminal, Stream::Stderr) => {
                writeln!(io::stderr().lock(), "{message}").map_err(OutputClosed::mark)
            }
            (Output::Captured { stdout, .. }, Stream::Stdout) => writeln!(stdout, "{message}"),
            (Output::Captured { stderr, .. }, Stream::Stderr) => writeln!(stderr, "{message}"),
            #[cfg(test)]
            (Output::ClosedStdout { .. }, Stream::Stdout) => Err(OutputClosed::mark(io::ErrorKind::BrokenPipe.into())),
            #[cfg(test)]
            (Output::ClosedStdout { stderr }, Stream::Stderr) => writeln!(stderr, "{message}"),
        }
    }

    fn record(&mut self, stream: Stream, result: io::Result<()>) {
        if let Err(error) = result {
            self.closed.insert(stream);
            self.failure.get_or_insert(error);
        }
    }

    /// Render a table with headers and rows. Cells support Unicode and newlines.
    ///
    /// The header and each row are arrays with the same length. The compiler
    /// checks the cell count. The number of rows can vary at runtime.
    ///
    /// Terminal output wraps to the available width. Captured and redirected
    /// output uses the full content width.
    ///
    /// ```no_run
    /// # fn example(console: &mut laravel::console::Console) {
    /// console.table(["Name", "Status"], [["Taylor", "Active"], ["Jess", "Pending"]]);
    /// # }
    /// ```
    ///
    /// Rows with fewer or more cells than the header do not compile:
    ///
    /// ```compile_fail
    /// # fn example(console: &mut laravel::console::Console) {
    /// console.table(["Name", "Status"], [["Taylor"]]);
    /// # }
    /// ```
    ///
    /// ```compile_fail
    /// # fn example(console: &mut laravel::console::Console) {
    /// console.table(["Name", "Status"], [["Taylor", "Active", "Extra"]]);
    /// # }
    /// ```
    pub fn table<H, R, C, const N: usize>(&mut self, headers: [H; N], rows: R)
    where
        H: AsRef<str>,
        R: IntoIterator<Item = [C; N]>,
        C: AsRef<str>,
    {
        let mut table = Table::new();
        table
            .load_preset(UTF8_FULL_CONDENSED)
            .set_header(headers.map(|cell| cell.as_ref().to_owned()));

        if !self.is_captured() && io::stdout().is_terminal() {
            table
                .set_content_arrangement(ContentArrangement::Dynamic)
                .set_width(console::Term::stdout().size().1);
        }

        for row in rows {
            table.add_row(row.map(|cell| cell.as_ref().to_owned()));
        }

        self.line(table.to_string());
    }

    pub(crate) fn listing(&mut self, headers: Vec<&str>, rows: impl IntoIterator<Item = Vec<Cell>>) {
        let mut table = Table::new();
        table.load_preset(NOTHING).force_no_tty().set_header(
            headers
                .into_iter()
                .map(|header| Cell::new(header).add_attribute(Attribute::Dim)),
        );

        if !self.is_captured() && io::stdout().is_terminal() {
            table
                .set_content_arrangement(ContentArrangement::Dynamic)
                .set_width(console::Term::stdout().size().1);
            if color_allowed() {
                table.enforce_styling();
            }
        }

        for row in rows {
            table.add_row(row);
        }
        for column in table.column_iter_mut() {
            column.set_padding((0, 2));
        }

        self.line(table.trim_fmt());
    }

    /// Ask for editable text. Await the prompt, optionally providing a default.
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// let name = console.ask("What is your name?").default("Taylor").await?;
    /// console.info(format!("Hello, {name}!"));
    /// # Ok(()) }
    /// ```
    pub fn ask(&mut self, question: impl Into<String>) -> Prompt<'_, String> {
        Prompt::text(self, question.into(), false)
    }

    /// Ask for masked text. Empty input is accepted unless `required(true)` is set.
    /// Password defaults and scripted answers are redacted from debug output.
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// let password = console.password("Password?").required(true).await?;
    /// # Ok(()) }
    /// ```
    pub fn password(&mut self, question: impl Into<String>) -> Prompt<'_, String> {
        Prompt::text(self, question.into(), true)
    }

    /// Ask for a yes/no answer. An explicit default is required without interaction.
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// if console.confirm("Send the emails?").default(false).await? {
    ///     console.info("Sending...");
    /// }
    /// # Ok(()) }
    /// ```
    pub fn confirm(&mut self, question: impl Into<String>) -> Prompt<'_, bool> {
        Prompt::confirmation(self, question.into())
    }

    /// Choose one of the provided values using an arrow-key menu.
    ///
    /// Plain strings return an owned `String`. Pass [`Choice<T>`](Choice) options
    /// for typed values with separate labels and hints. Defaults and validators
    /// use the stored value, rather than its index or label.
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// let queue = console.choice("Which queue?", ["default", "high"]).default("default").await?;
    /// # Ok(()) }
    /// ```
    pub fn choice<T, I, S>(&mut self, question: impl Into<String>, choices: I) -> ChoicePrompt<'_, T>
    where
        I: IntoIterator<Item = S>,
        S: Into<Choice<T>>,
        T: Clone + Eq + Send + 'static,
    {
        let choices = choices.into_iter().map(Into::into).collect();
        ChoicePrompt::new(self, question.into(), choices)
    }

    /// Choose multiple values. Space toggles an option; Enter submits.
    /// Empty selections are accepted unless `required(true)` is set.
    /// Values are returned in menu order, including in tests and with defaults.
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// let roles = console.multiselect("Roles?", ["admin", "editor"])
    ///     .searchable().default(["editor"]).await?;
    /// # Ok(()) }
    /// ```
    pub fn multiselect<T, I, S>(&mut self, question: impl Into<String>, choices: I) -> MultiselectPrompt<'_, T>
    where
        I: IntoIterator<Item = S>,
        S: Into<Choice<T>>,
        T: Clone + Eq + Send + 'static,
    {
        let choices = choices.into_iter().map(Into::into).collect();
        MultiselectPrompt::new(self, question.into(), choices)
    }
}

fn parser_message(error: &clap::Error) -> Option<String> {
    use clap::error::{ContextKind as Context, ContextValue as Value, ErrorKind as Kind};

    let string = |kind| match error.get(kind) {
        Some(Value::String(value)) => Some(value.as_str()),
        _ => None,
    };
    let number = |kind| match error.get(kind) {
        Some(Value::Number(value)) => Some(value),
        _ => None,
    };
    let choices = |kind, label: &str| match error.get(kind) {
        Some(Value::Strings(values)) if !values.is_empty() => format!("\n{label}: {}.", values.join(", ")),
        _ => String::new(),
    };

    Some(match error.kind() {
        Kind::InvalidSubcommand => format!("Unknown command [{}].", string(Context::InvalidSubcommand)?),
        Kind::UnknownArgument => format!("Unexpected argument [{}].", string(Context::InvalidArg)?),
        Kind::MissingRequiredArgument => {
            let Some(Value::Strings(arguments)) = error.get(Context::InvalidArg) else {
                return None;
            };
            format!("Missing required arguments:\n  {}", arguments.join("\n  "))
        }
        Kind::MissingSubcommand => format!(
            "Command [{}] requires a subcommand.{}",
            string(Context::InvalidSubcommand)?,
            choices(Context::ValidSubcommand, "Available commands"),
        ),
        Kind::NoEquals => format!(
            "Argument [{}] requires a value using [=].",
            string(Context::InvalidArg)?
        ),
        Kind::InvalidValue | Kind::ValueValidation => {
            let argument = string(Context::InvalidArg)?;
            let value = string(Context::InvalidValue)?;
            let mut message = if value.is_empty() && error.kind() == Kind::InvalidValue {
                format!("Argument [{argument}] requires a value.")
            } else {
                format!("Invalid value [{value}] for [{argument}].")
            };
            message.push_str(&choices(Context::ValidValue, "Valid values"));
            if error.kind() == Kind::ValueValidation
                && let Some(source) = std::error::Error::source(error)
            {
                message.push('\n');
                message.push_str(&source.to_string());
            }
            message
        }
        Kind::TooManyValues => format!(
            "Unexpected value [{}] for [{}]. No more values were expected.",
            string(Context::InvalidValue)?,
            string(Context::InvalidArg)?,
        ),
        Kind::TooFewValues | Kind::WrongNumberOfValues => {
            let expected = number(if error.kind() == Kind::TooFewValues {
                Context::MinValues
            } else {
                Context::ExpectedNumValues
            })?;
            let minimum = if error.kind() == Kind::TooFewValues {
                "at least "
            } else {
                ""
            };
            let unit = if *expected == 1 { "value" } else { "values" };
            format!(
                "Argument [{}] requires {minimum}{expected} {unit}; received {}.",
                string(Context::InvalidArg)?,
                number(Context::ActualNumValues)?,
            )
        }
        Kind::ArgumentConflict => {
            let subject = if let Some(argument) = string(Context::InvalidArg) {
                format!("Argument [{argument}]")
            } else {
                format!("Command [{}]", string(Context::InvalidSubcommand)?)
            };
            match error.get(Context::PriorArg)? {
                Value::String(prior) if Some(prior.as_str()) == string(Context::InvalidArg) => {
                    format!("{subject} cannot be used multiple times.")
                }
                Value::String(prior) => format!("{subject} cannot be used with [{prior}]."),
                Value::Strings(prior) => format!("{subject} cannot be used with:\n  {}", prior.join("\n  ")),
                Value::None => format!("{subject} cannot be used with the other specified arguments."),
                _ => return None,
            }
        }
        Kind::InvalidUtf8 => "An argument contains invalid UTF-8.".to_owned(),
        _ => return None,
    })
}

pub(super) fn color_allowed() -> bool {
    std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
        && std::env::var_os("TERM").is_none_or(|value| value != "dumb")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_stdout_fails_once_and_leaves_stderr_writable() {
        let mut console = Console::with_closed_stdout();

        console.line("first");
        console.line("second");
        console.warn("Skipped a row.");

        let error = console.ensure_written().unwrap_err();
        assert!(
            error.get_ref().is_some_and(|inner| inner.is::<OutputClosed>()),
            "{error:?}"
        );
        assert!(console.ensure_written().is_ok());
        assert_eq!(console.into_output(), (String::new(), "Skipped a row.\n".to_owned()));
    }
}
