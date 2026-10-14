use std::collections::VecDeque;
use std::fmt;
use std::future::IntoFuture;
use std::io::{self, IsTerminal};
use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::Console;

/// A prompt could not obtain an answer.
#[derive(Debug, thiserror::Error)]
pub enum PromptError {
    /// The user dismissed the prompt.
    #[error("Prompt cancelled.")]
    Cancelled,
    /// No interactive terminal or explicit default was available.
    #[error("Cannot ask {0:?} without an interactive terminal. Supply a default or command-line input.")]
    NonInteractive(String),
    /// A choice prompt had no options or an invalid default or scripted answer.
    #[error("Invalid choice for {0:?}: {1}")]
    InvalidChoice(String, String),
    /// An answer failed validation.
    #[error("Invalid answer for {0:?}: {1}")]
    InvalidAnswer(String, String),
    /// A builder option does not apply to this prompt.
    #[error("Invalid prompt {0:?}: {1}")]
    InvalidConfiguration(String, String),
    /// Reading or rendering the prompt failed.
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// A source of text autocomplete suggestions. Suggestions do not restrict the answer.
///
/// Use a vector, an array, or a synchronous closure. Closures run on the prompt's
/// blocking worker and should return promptly.
///
/// ```no_run
/// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
/// let language = console.ask("Language?").autocomplete(["Rust", "PHP"]).await?;
/// let name = console.ask("Name?").autocomplete(|query: &str| vec![format!("{query} Smith")]).await?;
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

mod menu;

pub use menu::ChoiceAnswer;
pub use menu::{Choice, ChoicePrompt, MultiselectPrompt};

type Validator<T> = Arc<dyn Fn(&T) -> Result<(), String> + Send + Sync>;

struct Options<T> {
    required: bool,
    searchable: bool,
    multiline: bool,
    placeholder: Option<String>,
    suggestions: Option<Arc<dyn Suggest>>,
    validator: Option<Validator<T>>,
}

/// An awaitable text, password or confirmation prompt created by [`Console`].
/// Configure it before awaiting; menus use [`ChoicePrompt`] and [`MultiselectPrompt`].
///
/// Prompts use stderr and a blocking worker, which keeps waiting for input if
/// the prompt future is dropped early. Without a terminal, or with
/// `--no-interaction`, an explicit default is required. Tests can supply scripted
/// answers. Ctrl+C cancels; Escape dismisses visible autocomplete suggestions,
/// previews multiline editing, or cancels the prompt. Propagating
/// [`PromptError::Cancelled`] from a command exits with `130`. Default answers
/// and scripted answers are validated.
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpectedKind {
    Text,
    Password,
    Confirmation,
    Choice,
    Multiselect,
}

pub struct ExpectedPrompt {
    pub question: String,
    pub kind: ExpectedKind,
    pub answer: Answer,
}

impl fmt::Debug for ExpectedPrompt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExpectedPrompt")
            .field("question", &self.question)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub(super) enum Interaction {
    Terminal,
    Disabled,
    Scripted {
        expected: VecDeque<ExpectedPrompt>,
        failures: Vec<String>,
    },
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

    /// Require nonempty text, or a "Yes" answer to a confirmation. Defaults to false.
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// let name = console.ask("Name?").required(true).await?;
    /// console.confirm("Do you accept the terms?").required(true).await?;
    /// # Ok(()) }
    /// ```
    #[must_use = "use the returned builder"]
    pub const fn required(mut self, required: bool) -> Self {
        self.options.required = required;
        self
    }

    /// Validate submitted input. Invalid terminal answers can be corrected;
    /// invalid scripted answers fail the test, and invalid defaults return an error.
    /// Validators must not include passwords in their error messages.
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// let name = console.ask("Name?").validate(|name: &String| {
    ///     if name.trim().is_empty() { Err("Enter a name.") } else { Ok(()) }
    /// }).await?;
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
    pub(super) fn text(console: &mut Console, question: String, password: bool) -> Prompt<'_, String> {
        Prompt::new(console, question, Text { password })
    }

    /// Use this value on Enter, or when interaction is disabled.
    /// Password defaults stay hidden.
    #[must_use = "use the returned builder"]
    pub fn default(mut self, value: impl Into<String>) -> Self {
        self.default = Some(value.into());
        self
    }

    /// Enable multiline editing for `ask`. Enter inserts a newline; Escape
    /// opens a preview, then Enter submits. Typing resumes editing.
    /// Returns a configuration error for passwords.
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

    /// Display a text input hint. The hint is not a default answer.
    /// Only supported by `ask`.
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

    /// Suggest text from an array, vector, or closure. Only supported by `ask`.
    /// Down selects a suggestion, Tab accepts it, and Enter submits the answer.
    /// See [`Suggest`] for examples.
    #[must_use = "use the returned builder"]
    pub fn autocomplete(mut self, suggestions: impl Suggest) -> Self {
        self.options.suggestions = Some(Arc::new(suggestions));
        self
    }
}

impl Prompt<'_, bool> {
    pub(super) fn confirmation(console: &mut Console, question: String) -> Prompt<'_, bool> {
        Prompt::new(console, question, Confirmation)
    }

    /// Use this answer on Enter, or when interaction is disabled.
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
    fn configuration(&self, question: &str, kind: ExpectedKind) -> Result<(), PromptError> {
        let error = if (self.placeholder.is_some() || self.suggestions.is_some()) && kind != ExpectedKind::Text {
            Some("placeholder and autocomplete are only available for text input")
        } else if self.multiline && kind != ExpectedKind::Text {
            Some("multiline is only available for text input")
        } else if self.multiline && self.suggestions.is_some() {
            Some("multiline input cannot use autocomplete")
        } else {
            None
        };

        error.map_or(Ok(()), |message| {
            Err(PromptError::InvalidConfiguration(
                question.to_owned(),
                message.to_owned(),
            ))
        })
    }

    fn validate(&self, question: &str, input: &dyn Input<T>, value: &T) -> Result<(), PromptError> {
        if self.required && input.is_missing(value) {
            return Err(PromptError::InvalidAnswer(
                question.to_owned(),
                "Input required".to_owned(),
            ));
        }

        if let Some(validator) = &self.validator {
            validator(value).map_err(|error| PromptError::InvalidAnswer(question.to_owned(), error))?;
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

            // Scripted prompts fail the test even when the command handles the error...
            if let Err(error) = &answer
                && !console.no_interaction
                && let Interaction::Scripted { failures, .. } = &mut console.interaction
            {
                failures.push(error.to_string());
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
    options.configuration(question, kind)?;
    input.validate(question, default.as_ref())?;

    let answer = match &mut console.interaction {
        _ if console.no_interaction => default,
        Interaction::Scripted { expected, .. } => {
            let answer = input.decode(question, next_expected(expected, question, kind)?)?;
            Some(input.or_default(answer, default.as_ref()))
        }
        Interaction::Terminal if io::stdin().is_terminal() && io::stderr().is_terminal() => {
            // Terminal prompts validate answers themselves, so the user can correct them before submitting...
            return ask_terminal(question.to_owned(), input, default, options).await;
        }
        Interaction::Terminal | Interaction::Disabled => default,
    }
    .ok_or_else(|| PromptError::NonInteractive(question.to_owned()))?;

    input.validate(question, Some(&answer))?;
    let answer = input.normalize(answer);
    options.validate(question, &*input, &answer)?;

    Ok(answer)
}

fn next_expected(
    expected: &mut VecDeque<ExpectedPrompt>,
    question: &str,
    kind: ExpectedKind,
) -> Result<Answer, PromptError> {
    let next = expected.front();

    if !next.is_some_and(|next| next.question == question && next.kind == kind) {
        return Err(PromptError::Io(io::Error::other(format!(
            "Unexpected prompt {question:?} ({kind:?}); next expectation: {next:?}"
        ))));
    }

    Ok(expected.pop_front().expect("the expectation matched").answer)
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
    .map_err(|error| io::Error::other(format!("Prompt worker failed: {error}")))?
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

    // An empty submission takes the default, as Enter does at a terminal...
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
                return Err("Input required".to_owned());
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

    // A required confirmation must be accepted...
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

fn interact<T>(
    question: &str,
    input: &dyn Input<T>,
    mut default: Option<T>,
    options: &Options<T>,
) -> Result<T, PromptError> {
    // Cliclack restores the cursor on normal returns; callbacks can also unwind...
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

        // Text and password validation runs before Cliclack accepts the submission...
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

impl Console {
    pub(crate) fn expect_prompts(&mut self, expected: Vec<ExpectedPrompt>) {
        if !expected.is_empty() {
            self.interaction = Interaction::Scripted {
                expected: expected.into(),
                failures: Vec::new(),
            };
        }
    }

    /// Describe rejected scripted answers and expected prompts the command never asked.
    pub(crate) fn unmet_prompts(&self) -> Vec<String> {
        let Interaction::Scripted { expected, failures } = &self.interaction else {
            return Vec::new();
        };

        let mut unmet = failures.clone();
        if !expected.is_empty() {
            unmet.push(format!("The command did not ask these expected prompts: {expected:?}"));
        }

        unmet
    }
}
