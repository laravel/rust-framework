use std::collections::VecDeque;
use std::fmt;
use std::future::IntoFuture;
use std::io;
use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::Console;
use crate::context::Internals;

mod menu;

#[doc(hidden)]
pub use menu::ChoiceAnswer;
pub use menu::{Choice, ChoicePrompt, MultiselectPrompt};

/// Why a prompt returned no answer.
///
/// A command that returns [`Cancelled`](Self::Cancelled) exits with status `130`. The other
/// variants fail the command with status `1`.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PromptError {
    /// The user pressed Ctrl+C or Escape.
    #[error("prompt cancelled")]
    Cancelled,
    /// The prompt has no default, and either there's no terminal to ask on or `--no-interaction`
    /// is set. The variant holds the question.
    #[error("can't ask {0:?} without an interactive terminal; supply a default or command-line input")]
    NonInteractive(String),
    /// A menu has no options or repeats a value, or its default or a test's scripted answer isn't
    /// one of its options.
    #[error("invalid choice for {question:?}: {reason}")]
    InvalidChoice {
        /// The prompt's question.
        question: String,
        /// Why the choice is invalid.
        reason: String,
    },
    /// A default or a test's scripted answer failed validation.
    #[error("invalid answer for {question:?}: {reason}")]
    InvalidAnswer {
        /// The prompt's question.
        question: String,
        /// The validation error.
        reason: String,
    },
    /// The prompt combines builder options that don't work together, such as
    /// [`multiline`](Prompt::multiline) and [`autocomplete`](Prompt::autocomplete).
    #[error("invalid prompt {question:?}: {reason}")]
    InvalidConfiguration {
        /// The prompt's question.
        question: String,
        /// Which options conflict.
        reason: String,
    },
    /// Reading or rendering the prompt failed.
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Autocomplete suggestions for [`Prompt::autocomplete`].
///
/// Pass a vector, an array, or a closure that takes the current input. A vector or an array
/// suggests the values that match the input. A closure runs on the prompt's blocking thread, so a
/// slow closure delays the prompt. Suggestions don't restrict the answer, so the user may still
/// type any text.
///
/// ```no_run
/// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
/// let queue = console.ask("Queue?").autocomplete(["default", "emails"]).await?;
///
/// let email = console
///     .ask("Email?")
///     .autocomplete(|input: &str| vec![format!("{input}@example.com")])
///     .await?;
/// # Ok(()) }
/// ```
pub trait Suggest: Send + Sync + 'static {
    /// Return suggestions for the current input.
    fn suggest(&self, input: &str) -> Vec<String>;
}

impl<S: AsRef<str> + Send + Sync + 'static> Suggest for Vec<S> {
    fn suggest(&self, input: &str) -> Vec<String> {
        let values: Vec<String> = self.iter().map(|value| value.as_ref().to_owned()).collect();

        cliclack::Suggest::suggest(&values, input)
    }
}

impl<S: AsRef<str> + Send + Sync + 'static, const N: usize> Suggest for [S; N] {
    fn suggest(&self, input: &str) -> Vec<String> {
        let values: Vec<String> = self.iter().map(|value| value.as_ref().to_owned()).collect();

        cliclack::Suggest::suggest(&values, input)
    }
}

impl<F: Fn(&str) -> Vec<String> + Send + Sync + 'static> Suggest for F {
    fn suggest(&self, input: &str) -> Vec<String> {
        self(input)
    }
}

/// A text or confirmation prompt from [`Console::ask`] or [`Console::confirm`].
///
/// Set its options, then await it for the answer or a [`PromptError`]. Passwords use
/// [`PasswordPrompt`], and menus use [`ChoicePrompt`] and [`MultiselectPrompt`].
///
/// Prompts write to stderr and read input on a blocking thread. If you drop the future early,
/// that thread keeps waiting for input. Without a terminal, or with `--no-interaction`, the prompt
/// returns its default, or fails with [`PromptError::NonInteractive`] if it has none. Tests answer
/// prompts with scripted answers. The prompt validates defaults and scripted answers in the same
/// way as typed answers.
///
/// Ctrl+C cancels the prompt. Escape hides autocomplete suggestions when they're visible, opens
/// the preview of multiline text, or otherwise cancels the prompt. A command that returns
/// [`PromptError::Cancelled`] exits with status `130`.
#[must_use = "a prompt does nothing unless awaited"]
pub struct Prompt<'a, T> {
    console: &'a mut Console,
    question: String,
    input: Box<dyn Input<T>>,
    default: Option<T>,
    options: Options<T>,
}

impl<T> fmt::Debug for Prompt<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Prompt")
            .field("question", &self.question)
            .field("kind", &self.input.kind())
            .finish_non_exhaustive()
    }
}

impl<'a, T: 'static> Prompt<'a, T> {
    fn new(console: &'a mut Console, question: String, input: impl Input<T> + 'static) -> Self {
        Self {
            console,
            question,
            input: Box::new(input),
            default: None,
            options: Options::default(),
        }
    }

    /// Require text that isn't blank, or a "Yes" answer to a confirmation. Off by default.
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// let name = console.ask("Name?").required(true).await?;
    ///
    /// console.confirm("Do you accept the terms?").required(true).await?;
    /// # Ok(()) }
    /// ```
    #[must_use = "use the returned builder"]
    pub const fn required(mut self, required: bool) -> Self {
        self.options.required = required;
        self
    }

    /// Check each answer with a validator that returns an error message for a bad one.
    ///
    /// On a terminal, the prompt shows the message and asks again. An invalid scripted answer
    /// fails the test, and an invalid default fails with [`PromptError::InvalidAnswer`].
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// let email = console
    ///     .ask("Email?")
    ///     .validate(|email: &String| {
    ///         if email.contains('@') { Ok(()) } else { Err("Enter a valid email address.") }
    ///     })
    ///     .await?;
    /// # Ok(()) }
    /// ```
    #[must_use = "use the returned builder"]
    pub fn validate<F, E>(mut self, validator: F) -> Self
    where
        F: Fn(&T) -> Result<(), E> + Send + Sync + 'static,
        E: ToString,
    {
        self.options.validator = Some(Arc::new(move |answer| {
            validator(answer).map_err(|error| error.to_string())
        }));
        self
    }
}

impl Prompt<'_, String> {
    pub(super) fn text(console: &mut Console, question: String) -> Prompt<'_, String> {
        Prompt::new(console, question, Text { password: false })
    }

    /// Use this answer when the user presses Enter without typing, or when there's no interaction.
    #[must_use = "use the returned builder"]
    pub fn default(mut self, value: impl Into<String>) -> Self {
        self.default = Some(value.into());
        self
    }

    /// Accept several lines of text.
    ///
    /// Enter inserts a newline. Escape opens a preview, where Enter submits the text and typing
    /// resumes editing. Combining it with [`autocomplete`](Self::autocomplete) fails with
    /// [`PromptError::InvalidConfiguration`].
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// let description = console.ask("Description?").multiline().required(true).await?;
    /// # Ok(()) }
    /// ```
    #[must_use = "use the returned builder"]
    pub const fn multiline(mut self) -> Self {
        self.options.multiline = true;
        self
    }

    /// Show a hint in the input while it's empty. The hint isn't a default answer.
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// let email = console.ask("Email?").placeholder("you@example.com").await?;
    /// # Ok(()) }
    /// ```
    #[must_use = "use the returned builder"]
    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.options.placeholder = Some(placeholder.into());
        self
    }

    /// Suggest answers from an array, a vector, or a closure, as [`Suggest`] describes.
    ///
    /// The Down key selects a suggestion, Tab accepts it, and Enter submits the answer.
    #[must_use = "use the returned builder"]
    pub fn autocomplete(mut self, suggestions: impl Suggest) -> Self {
        self.options.suggestions = Some(Arc::new(suggestions));
        self
    }
}

/// A prompt for masked text, from [`Console::password`].
///
/// Set its options, then await it for the answer or a [`PromptError`]. A password prompt offers
/// only `default`, `required`, and `validate`. Its `Debug` output leaves out the default and any
/// scripted answers.
///
/// ```no_run
/// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
/// let password = console.password("Password?").required(true).await?;
/// # Ok(()) }
/// ```
///
/// Multiline editing, placeholders, and autocomplete are only available on `ask`, so they don't
/// compile on a password prompt:
///
/// ```compile_fail
/// # fn example(console: &mut laravel::console::Console) {
/// console.password("Password?").multiline();
/// # }
/// ```
///
/// ```compile_fail
/// # fn example(console: &mut laravel::console::Console) {
/// console.password("Password?").placeholder("secret");
/// # }
/// ```
///
/// ```compile_fail
/// # fn example(console: &mut laravel::console::Console) {
/// console.password("Password?").autocomplete(["secret"]);
/// # }
/// ```
#[must_use = "a prompt does nothing unless awaited"]
pub struct PasswordPrompt<'a>(Prompt<'a, String>);

impl fmt::Debug for PasswordPrompt<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<'a> PasswordPrompt<'a> {
    pub(super) fn new(console: &'a mut Console, question: String) -> Self {
        Self(Prompt::new(console, question, Text { password: true }))
    }

    /// Use this password when the user presses Enter without typing, or when there's no
    /// interaction. The prompt doesn't show it.
    #[must_use = "use the returned builder"]
    pub fn default(mut self, value: impl Into<String>) -> Self {
        self.0 = self.0.default(value);
        self
    }

    /// Require a password that isn't blank. Off by default.
    #[must_use = "use the returned builder"]
    pub const fn required(mut self, required: bool) -> Self {
        self.0.options.required = required;
        self
    }

    /// Check each password with a validator that returns an error message for a bad one.
    ///
    /// On a terminal, the prompt shows the message and asks again. An invalid scripted answer
    /// fails the test, and an invalid default fails with [`PromptError::InvalidAnswer`]. Keep the
    /// password out of the message, because the prompt shows the message and errors carry it.
    #[must_use = "use the returned builder"]
    pub fn validate<F, E>(mut self, validator: F) -> Self
    where
        F: Fn(&String) -> Result<(), E> + Send + Sync + 'static,
        E: ToString,
    {
        self.0 = self.0.validate(validator);
        self
    }
}

impl<'a> IntoFuture for PasswordPrompt<'a> {
    type Output = Result<String, PromptError>;
    type IntoFuture = BoxFuture<'a, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        self.0.into_future()
    }
}

impl Prompt<'_, bool> {
    pub(super) fn confirmation(console: &mut Console, question: String) -> Prompt<'_, bool> {
        Prompt::new(console, question, Confirmation)
    }

    /// Use this answer when the user presses Enter, or when there's no interaction.
    #[must_use = "use the returned builder"]
    pub const fn default(mut self, value: bool) -> Self {
        self.default = Some(value);
        self
    }
}

trait Input<T>: Send {
    fn kind(&self) -> ExpectedKind;
    fn decode(&self, question: &str, answer: Answer) -> Result<T, PromptError>;
    fn interact(&self, question: &str, default: Option<&T>, options: &Options<T>) -> io::Result<T>;

    fn validate(&self, _question: &str, _value: Option<&T>) -> Result<(), PromptError> {
        Ok(())
    }

    fn normalize(&self, value: T) -> T {
        value
    }

    fn or_default(&self, answer: T, _default: Option<&T>) -> T {
        answer
    }

    fn is_missing(&self, _value: &T) -> bool {
        false
    }
}

type Validator<T> = Arc<dyn Fn(&T) -> Result<(), String> + Send + Sync>;

struct Options<T> {
    required: bool,
    searchable: bool,
    multiline: bool,
    placeholder: Option<String>,
    suggestions: Option<Arc<dyn Suggest>>,
    validator: Option<Validator<T>>,
}

impl<T> Default for Options<T> {
    fn default() -> Self {
        Self {
            required: false,
            searchable: false,
            multiline: false,
            placeholder: None,
            suggestions: None,
            validator: None,
        }
    }
}

impl<T> Options<T> {
    fn configuration(&self, question: &str) -> Result<(), PromptError> {
        if self.multiline && self.suggestions.is_some() {
            return Err(PromptError::InvalidConfiguration {
                question: question.to_owned(),
                reason: "multiline input can't use autocomplete".to_owned(),
            });
        }

        Ok(())
    }

    fn validate(&self, question: &str, input: &dyn Input<T>, value: &T) -> Result<(), PromptError> {
        if self.required && input.is_missing(value) {
            return Err(PromptError::InvalidAnswer {
                question: question.to_owned(),
                reason: "input required".to_owned(),
            });
        }

        if let Some(validator) = &self.validator {
            validator(value).map_err(|reason| PromptError::InvalidAnswer {
                question: question.to_owned(),
                reason,
            })?;
        }

        Ok(())
    }
}

impl<'a, T: Send + 'static> IntoFuture for Prompt<'a, T> {
    type Output = Result<T, PromptError>;
    type IntoFuture = BoxFuture<'a, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let Prompt {
                console,
                question,
                input,
                default,
                options,
            } = self;
            console.questions.push(question.clone());

            let answer = answer(console, &question, input, default, options).await;

            if let Err(error) = &answer
                && !console.no_interaction
                && let Some(script) = &mut console.script
            {
                script.failures.push(error.to_string());
            }

            answer
        })
    }
}

async fn answer<T: Send + 'static>(
    console: &mut Console,
    question: &str,
    input: Box<dyn Input<T>>,
    default: Option<T>,
    options: Options<T>,
) -> Result<T, PromptError> {
    let kind = input.kind();
    options.configuration(question)?;
    input.validate(question, default.as_ref())?;

    let answer = if console.no_interaction {
        default
    } else if let Some(script) = &mut console.script {
        let answer = input.decode(question, next_expected(&mut script.expected, question, kind)?)?;
        Some(input.or_default(answer, default.as_ref()))
    } else if console.is_interactive() {
        console.space_after_prompt()?;
        let answer = ask_terminal(question.to_owned(), input, default, options).await;
        console.answered = answer.is_ok();
        return answer;
    } else {
        default
    }
    .ok_or_else(|| PromptError::NonInteractive(question.to_owned()))?;

    input.validate(question, Some(&answer))?;
    let answer = input.normalize(answer);
    options.validate(question, &*input, &answer)?;

    Ok(answer)
}

async fn ask_terminal<T: Send + 'static>(
    question: String,
    input: Box<dyn Input<T>>,
    default: Option<T>,
    options: Options<T>,
) -> Result<T, PromptError> {
    let context = crate::context::Context::current();

    tokio::task::spawn_blocking(move || {
        let ask = || interact(&question, &*input, default, &options);
        match context {
            Some(context) => context.sync_scope(ask),
            None => ask(),
        }
    })
    .await
    .map_err(|error| io::Error::other(format!("prompt worker failed: {error}")))?
}

fn interact<T>(
    question: &str,
    input: &dyn Input<T>,
    mut default: Option<T>,
    options: &Options<T>,
) -> Result<T, PromptError> {
    // Cliclack restores the cursor on normal returns, but callbacks can also unwind...
    let _cursor = PromptCursor(console::Term::stderr());

    loop {
        let answer = input.interact(question, default.as_ref(), options).map_err(|error| {
            if error.kind() == io::ErrorKind::Interrupted {
                PromptError::Cancelled
            } else {
                PromptError::Io(error)
            }
        })?;
        let answer = input.normalize(answer);

        if matches!(input.kind(), ExpectedKind::Text | ExpectedKind::Password) {
            return Ok(answer);
        }

        match input
            .validate(question, Some(&answer))
            .and_then(|()| options.validate(question, input, &answer))
        {
            Ok(()) => return Ok(answer),
            Err(error) => {
                cliclack::log::warning(error.to_string())?;
                default = Some(answer);
            }
        }
    }
}

struct PromptCursor(console::Term);

impl Drop for PromptCursor {
    fn drop(&mut self) {
        let _ = self.0.show_cursor();
    }
}

struct Text {
    password: bool,
}

impl Input<String> for Text {
    fn kind(&self) -> ExpectedKind {
        if self.password {
            ExpectedKind::Password
        } else {
            ExpectedKind::Text
        }
    }

    fn decode(&self, _question: &str, answer: Answer) -> Result<String, PromptError> {
        match answer {
            Answer::Text(value) | Answer::Secret(value) => Ok(value),
            _ => unreachable!("the prompt checks answer types"),
        }
    }

    fn is_missing(&self, value: &String) -> bool {
        value.trim().is_empty()
    }

    fn or_default(&self, answer: String, default: Option<&String>) -> String {
        match default {
            Some(default) if answer.is_empty() => default.clone(),
            _ => answer,
        }
    }

    fn interact(&self, question: &str, default: Option<&String>, options: &Options<String>) -> io::Result<String> {
        let validator = options.validator.clone();
        let required = options.required;
        let fallback = default.cloned();
        let validate = move |value: &String| -> Result<(), String> {
            let value = if value.is_empty() {
                fallback.as_ref().unwrap_or(value)
            } else {
                value
            };

            if required && value.trim().is_empty() {
                return Err("input required".to_owned());
            }

            validator.as_ref().map_or(Ok(()), |validator| validator(value))
        };

        if self.password {
            cliclack::password(question)
                .mask('▪')
                .allow_empty()
                .validate(validate)
                .interact()
                .map(|value| self.or_default(value, default))
        } else {
            let mut prompt = cliclack::input(question).required(false).validate(validate);

            if options.multiline {
                prompt = prompt.multiline();
            }

            if let Some(default) = default {
                prompt = prompt.default_input(default);
            }

            if let Some(placeholder) = &options.placeholder {
                prompt = prompt.placeholder(placeholder);
            }

            if let Some(suggestions) = &options.suggestions {
                let suggestions = Arc::clone(suggestions);
                prompt = prompt.autocomplete(move |input: &str| suggestions.suggest(input));
            }

            prompt.interact::<String>()
        }
    }
}

struct Confirmation;

impl Input<bool> for Confirmation {
    fn kind(&self) -> ExpectedKind {
        ExpectedKind::Confirmation
    }

    fn decode(&self, _question: &str, answer: Answer) -> Result<bool, PromptError> {
        match answer {
            Answer::Confirmation(value) => Ok(value),
            _ => unreachable!("the prompt checks answer types"),
        }
    }

    fn is_missing(&self, value: &bool) -> bool {
        !value
    }

    fn interact(&self, question: &str, default: Option<&bool>, _options: &Options<bool>) -> io::Result<bool> {
        let mut prompt = cliclack::confirm(question);

        if let Some(default) = default {
            prompt = prompt.initial_value(*default);
        }

        prompt.interact()
    }
}

pub enum Answer {
    Text(String),
    Secret(String),
    Confirmation(bool),
    Choice(ChoiceAnswer),
    Multiple(ChoiceAnswer),
}

impl fmt::Debug for Answer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(value) => f.debug_tuple("Text").field(value).finish(),
            Self::Secret(_) => f.write_str("Secret([redacted])"),
            Self::Confirmation(value) => f.debug_tuple("Confirmation").field(value).finish(),
            Self::Choice(value) => f.debug_tuple("Choice").field(value).finish(),
            Self::Multiple(value) => f.debug_tuple("Multiple").field(value).finish(),
        }
    }
}

impl Answer {
    const fn kind(&self) -> ExpectedKind {
        match self {
            Self::Text(_) => ExpectedKind::Text,
            Self::Secret(_) => ExpectedKind::Password,
            Self::Confirmation(_) => ExpectedKind::Confirmation,
            Self::Choice(_) => ExpectedKind::Choice,
            Self::Multiple(_) => ExpectedKind::Multiselect,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExpectedKind {
    Text,
    Password,
    Confirmation,
    Choice,
    Multiselect,
}

pub struct ExpectedPrompt {
    pub question: String,
    pub answer: Answer,
}

impl fmt::Debug for ExpectedPrompt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExpectedPrompt")
            .field("question", &self.question)
            .field("kind", &self.answer.kind())
            .finish_non_exhaustive()
    }
}

/// A test's expected prompts and their answers, and the prompts that went wrong.
#[derive(Debug)]
pub(super) struct Script {
    expected: VecDeque<ExpectedPrompt>,
    failures: Vec<String>,
}

fn next_expected(
    expected: &mut VecDeque<ExpectedPrompt>,
    question: &str,
    kind: ExpectedKind,
) -> Result<Answer, PromptError> {
    let next = expected.front();

    if !next.is_some_and(|next| next.question == question && next.answer.kind() == kind) {
        return Err(PromptError::Io(io::Error::other(format!(
            "unexpected prompt {question:?} ({kind:?}); next expectation: {next:?}"
        ))));
    }

    Ok(expected.pop_front().expect("the expectation matched").answer)
}

impl Console {
    /// Ask for a line of text.
    ///
    /// Returns a [`Prompt`] to set options on and await.
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// let name = console.ask("What is your name?").default("Taylor").await?;
    ///
    /// console.info(format!("Hello, {name}!"));
    /// # Ok(()) }
    /// ```
    pub fn ask(&mut self, question: impl Into<String>) -> Prompt<'_, String> {
        Prompt::text(self, question.into())
    }

    /// Ask for a password or other secret, masked as the user types.
    ///
    /// Returns a [`PasswordPrompt`] to set options on and await. It accepts an empty answer
    /// unless you call [`required(true)`](PasswordPrompt::required).
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// let password = console.password("Password?").required(true).await?;
    /// # Ok(()) }
    /// ```
    pub fn password(&mut self, question: impl Into<String>) -> PasswordPrompt<'_> {
        PasswordPrompt::new(self, question.into())
    }

    /// Ask a yes or no question.
    ///
    /// Returns a [`Prompt`] to set options on and await. Without interaction, the prompt needs a
    /// [`default`](Prompt::default) to return.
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

    /// Ask the user to pick one option from a menu.
    ///
    /// Returns a [`ChoicePrompt`] to set options on and await. A menu of strings returns a
    /// `String`. For typed values with their own labels and hints, pass [`Choice<T>`](Choice)
    /// options. Defaults and validators take the option's value, not its index or label.
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// let queue = console
    ///     .choice("Which queue?", ["default", "high"])
    ///     .default("default")
    ///     .await?;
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

    /// Ask the user to pick any number of options from a menu.
    ///
    /// Returns a [`MultiselectPrompt`] to set options on and await. Space toggles an option, and
    /// Enter submits the selection. The prompt accepts an empty selection unless you call
    /// [`required(true)`](MultiselectPrompt::required). It returns the values in menu order,
    /// including in tests and when it returns its defaults.
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// let roles = console
    ///     .multiselect("Roles?", ["admin", "editor"])
    ///     .searchable()
    ///     .default(["editor"])
    ///     .await?;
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

    pub(super) fn set_expected_prompts(&mut self, expected: Vec<ExpectedPrompt>) {
        if !expected.is_empty() {
            self.script = Some(Script {
                expected: expected.into(),
                failures: Vec::new(),
            });
        }
    }

    pub(super) fn collect_unmet_prompts(&self) -> Vec<String> {
        let Some(Script { expected, failures }) = &self.script else {
            return Vec::new();
        };

        let mut unmet = failures.clone();
        if !expected.is_empty() {
            unmet.push(format!("the command didn't ask these expected prompts: {expected:?}"));
        }

        unmet
    }
}
