use std::io::{self, IsTerminal, Write};

use comfy_table::{ContentArrangement, Table, presets::UTF8_FULL_CONDENSED};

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
}

#[derive(Debug)]
enum Output {
    Terminal,
    Captured { stdout: Vec<u8>, stderr: Vec<u8> },
}

impl Console {
    /// Whether a real interactive terminal is available for custom terminal UI.
    ///
    /// Returns false for captured tests, `--no-interaction`, or redirected stdin
    /// or stderr. Scripted answers to the built-in prompt helpers still work in
    /// tests even when this returns false.
    ///
    /// ```no_run
    /// # fn example(console: &mut laravel::console::Console) -> std::io::Result<()> {
    /// if console.is_interactive() {
    ///     console.info("Interactive terminal available.")?;
    /// }
    /// # Ok(()) }
    /// ```
    #[must_use]
    pub fn is_interactive(&self) -> bool {
        !self.is_captured() && !self.no_interaction && io::stdin().is_terminal() && io::stderr().is_terminal()
    }

    pub(crate) const fn is_captured(&self) -> bool {
        matches!(self.output, Output::Captured { .. })
    }

    pub(crate) fn terminal() -> Self {
        Self {
            output: Output::Terminal,
            interaction: Interaction::Terminal,
            no_interaction: false,
            verbosity: Verbosity::Normal,
            questions: Vec::new(),
            signals: super::signals::ScriptedSignals::default(),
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
        }
    }

    pub(crate) const fn disable_interaction(&mut self) {
        self.no_interaction = true;
    }

    pub(super) const fn set_verbosity(&mut self, verbosity: Verbosity) {
        self.verbosity = verbosity;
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
    /// # fn example(console: &mut laravel::console::Console) -> std::io::Result<()> {
    /// console.verbose("Reading configuration...")?;
    /// console.very_verbose("Checking each configuration entry...")?;
    /// console.debug("Configuration loaded from .env")?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when enabled output cannot be written.
    pub fn verbose(&mut self, message: impl AsRef<str>) -> io::Result<()> {
        self.write_at(message.as_ref(), true, Verbosity::Verbose)
    }

    /// Write a plain diagnostic line to stderr at very verbose verbosity or higher.
    ///
    /// # Errors
    /// Fails when enabled output cannot be written.
    pub fn very_verbose(&mut self, message: impl AsRef<str>) -> io::Result<()> {
        self.write_at(message.as_ref(), true, Verbosity::VeryVerbose)
    }

    /// Write a plain diagnostic line to stderr at debug verbosity.
    ///
    /// # Errors
    /// Fails when enabled output cannot be written.
    pub fn debug(&mut self, message: impl AsRef<str>) -> io::Result<()> {
        self.write_at(message.as_ref(), true, Verbosity::Debug)
    }

    pub(crate) fn into_output(self) -> (String, String) {
        match self.output {
            Output::Captured { stdout, stderr } => (
                String::from_utf8_lossy(&stdout).into_owned(),
                String::from_utf8_lossy(&stderr).into_owned(),
            ),
            Output::Terminal => (String::new(), String::new()),
        }
    }

    /// Write a line to stdout, without adding styling or changing supplied escape sequences.
    ///
    /// Applications can format custom colors with the `console` crate:
    ///
    /// ```no_run
    /// # fn example(console: &mut laravel::console::Console) -> std::io::Result<()> {
    /// console.line(console::style("Hello!").cyan().bold().to_string())?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the output cannot be written.
    pub fn line(&mut self, message: impl AsRef<str>) -> io::Result<()> {
        self.write(message.as_ref(), false)
    }

    /// Write a blank line to stdout.
    ///
    /// ```no_run
    /// # fn example(console: &mut laravel::console::Console) -> std::io::Result<()> {
    /// console.info("Import complete.")?;
    /// console.new_line()?;
    /// console.line("Next steps...")?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the output cannot be written.
    pub fn new_line(&mut self) -> io::Result<()> {
        self.line("")
    }

    /// Display an informational message on stderr, using Cliclack's info marker.
    /// Captured, redirected and color-disabled output is a plain line.
    ///
    /// # Errors
    /// Fails when the output cannot be written.
    pub fn info(&mut self, message: impl AsRef<str>) -> io::Result<()> {
        self.message(message.as_ref(), |message| cliclack::log::info(message))
    }

    /// Display a successful operation on stderr, using Cliclack's success marker.
    /// Captured, redirected and color-disabled output is a plain line.
    ///
    /// ```no_run
    /// # fn example(console: &mut laravel::console::Console) -> std::io::Result<()> {
    /// console.success("Application installed.")?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the message cannot be written.
    pub fn success(&mut self, message: impl AsRef<str>) -> io::Result<()> {
        self.message(message.as_ref(), |message| cliclack::log::success(message))
    }

    /// Display a step in a process on stderr, using Cliclack's step marker.
    ///
    /// ```no_run
    /// # fn example(console: &mut laravel::console::Console) -> std::io::Result<()> {
    /// console.step("Installing dependencies...")?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the message cannot be written.
    pub fn step(&mut self, message: impl AsRef<str>) -> io::Result<()> {
        self.message(message.as_ref(), |message| cliclack::log::step(message))
    }

    fn message(&mut self, message: &str, styled: fn(&str) -> io::Result<()>) -> io::Result<()> {
        self.message_at(message, styled, Verbosity::Normal)
    }

    fn message_at(&mut self, message: &str, styled: fn(&str) -> io::Result<()>, minimum: Verbosity) -> io::Result<()> {
        if self.verbosity < minimum {
            return Ok(());
        }
        if !self.is_captured() && io::stderr().is_terminal() && color_allowed() {
            styled(message)
        } else {
            self.write_at(message, true, minimum)
        }
    }

    /// Display a warning on stderr, using Cliclack's warning marker.
    /// Captured, redirected and color-disabled output is a plain line.
    ///
    /// # Errors
    /// Fails when the output cannot be written.
    pub fn warn(&mut self, message: impl AsRef<str>) -> io::Result<()> {
        self.message(message.as_ref(), |message| cliclack::log::warning(message))
    }

    /// Display an error on stderr, using Cliclack's error marker, including in quiet mode.
    /// Captured, redirected and color-disabled output is a plain line.
    ///
    /// # Errors
    /// Fails when the output cannot be written.
    pub fn error(&mut self, message: impl AsRef<str>) -> io::Result<()> {
        self.message_at(
            message.as_ref(),
            |message| cliclack::log::error(message),
            Verbosity::Quiet,
        )
    }

    pub(super) fn write(&mut self, message: &str, error: bool) -> io::Result<()> {
        self.write_at(message, error, Verbosity::Normal)
    }

    fn write_at(&mut self, message: &str, error: bool, minimum: Verbosity) -> io::Result<()> {
        if self.verbosity < minimum {
            return Ok(());
        }
        match &mut self.output {
            Output::Terminal if error => writeln!(io::stderr().lock(), "{message}"),
            Output::Terminal => writeln!(io::stdout().lock(), "{message}"),
            Output::Captured { stderr, .. } if error => writeln!(stderr, "{message}"),
            Output::Captured { stdout, .. } => writeln!(stdout, "{message}"),
        }
    }

    /// Render a table with headers and rows. Cells support Unicode and newlines.
    ///
    /// Terminal output wraps to the available width. Captured and redirected
    /// output uses the full content width.
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// console.table(["Name", "Status"], [["Taylor", "Active"], ["Jess", "Pending"]])?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when a row has a different number of cells than the header, or
    /// when the output cannot be written.
    pub fn table<H, R, C>(&mut self, headers: H, rows: R) -> io::Result<()>
    where
        H: IntoIterator,
        H::Item: AsRef<str>,
        R: IntoIterator<Item = C>,
        C: IntoIterator,
        C::Item: AsRef<str>,
    {
        let headers: Vec<String> = headers.into_iter().map(|cell| cell.as_ref().to_owned()).collect();
        let mut table = Table::new();
        table.load_preset(UTF8_FULL_CONDENSED).set_header(&headers);
        if !self.is_captured() && io::stdout().is_terminal() {
            table
                .set_content_arrangement(ContentArrangement::Dynamic)
                .set_width(console::Term::stdout().size().1);
        }
        for row in rows {
            let cells: Vec<String> = row.into_iter().map(|cell| cell.as_ref().to_owned()).collect();
            if cells.len() != headers.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Table rows must have the same number of cells as the header.",
                ));
            }
            table.add_row(cells);
        }
        self.line(table.to_string())
    }

    /// Ask for editable text. Await the prompt, optionally providing a default.
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// let name = console.ask("What is your name?").default("Taylor").await?;
    /// console.info(format!("Hello, {name}!"))?;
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

    /// Display a titled note on stderr. Redirected and captured output is plain text.
    ///
    /// ```no_run
    /// # fn example(console: &mut laravel::console::Console) -> std::io::Result<()> {
    /// console.note("Next steps", "Review your configuration, then run the import.")?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// Fails when the note cannot be written.
    pub fn note(&mut self, title: impl AsRef<str>, message: impl AsRef<str>) -> io::Result<()> {
        if self.is_quiet() {
            return Ok(());
        }
        if !self.is_captured() && io::stderr().is_terminal() && color_allowed() {
            cliclack::note(title.as_ref(), message.as_ref())
        } else {
            self.write(&format!("{}\n{}", title.as_ref(), message.as_ref()), true)
        }
    }

    /// Ask for a yes/no answer. An explicit default is required without interaction.
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// if console.confirm("Send the emails?").default(false).await? {
    ///     console.info("Sending...")?;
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

pub(super) fn color_allowed() -> bool {
    std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
        && std::env::var_os("TERM").is_none_or(|value| value != "dumb")
}
