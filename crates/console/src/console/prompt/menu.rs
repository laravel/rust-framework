use std::any::{Any, type_name};
use std::fmt;
use std::future::IntoFuture;
use std::io;

use futures_util::future::BoxFuture;

use super::{Answer, ExpectedKind, Input, Options, Prompt, PromptError};
use crate::console::Console;

/// A menu option for [`Console::choice`](super::Console::choice) and
/// [`Console::multiselect`](super::Console::multiselect).
///
/// An option has the value the prompt returns, the label it shows, and an optional hint. The
/// value may be any `Clone + Eq + Send + 'static` type, such as an enum, without converting it to
/// a string. Use an owned `String` for labels built at runtime. A plain string passed as an option
/// is both its value and its label. Defaults, validators, and scripted answers take the value.
///
/// ```no_run
/// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
/// use laravel::console::Choice;
///
/// let environment = console
///     .choice("Environment?", [
///         Choice::new("production", "Production").hint("Live customer traffic"),
///         Choice::new("staging", "Staging").hint("Testing environment"),
///     ])
///     .default("staging")
///     .await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Debug)]
pub struct Choice<T = String> {
    value: T,
    label: String,
    hint: String,
}

impl<T> Choice<T> {
    /// An option that returns `value` and shows `label`.
    pub fn new(value: T, label: impl Into<String>) -> Self {
        Self {
            value,
            label: label.into(),
            hint: String::new(),
        }
    }

    /// Show a hint next to the option's label.
    #[must_use = "use the returned builder"]
    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = hint.into();
        self
    }
}

impl<S: AsRef<str>> From<S> for Choice {
    fn from(value: S) -> Self {
        Self::new(value.as_ref().to_owned(), value.as_ref())
    }
}

/// A menu that returns one option's value, from [`Console::choice`](super::Console::choice).
///
/// Set its options, then await it for the value or a [`PromptError`](super::PromptError).
///
/// ```no_run
/// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
/// use laravel::console::Choice;
///
/// #[derive(Clone, PartialEq, Eq)]
/// enum Environment {
///     Production,
///     Staging,
/// }
///
/// let environment = console
///     .choice("Environment?", [
///         Choice::new(Environment::Production, "Production"),
///         Choice::new(Environment::Staging, "Staging"),
///     ])
///     .default(Environment::Staging)
///     .searchable()
///     .await?;
///
/// assert!(matches!(environment, Environment::Staging));
/// # Ok(()) }
/// ```
///
/// Multiline editing is only available on `ask`, so it doesn't compile on a menu:
///
/// ```compile_fail
/// # fn example(console: &mut laravel::console::Console) {
/// console.choice("Queue?", ["default", "high"]).multiline();
/// # }
/// ```
#[must_use = "a prompt does nothing unless awaited"]
pub struct ChoicePrompt<'a, T>(Prompt<'a, T>);

/// A menu that returns the values of any number of options in menu order, from
/// [`Console::multiselect`](super::Console::multiselect).
///
/// Set its options, then await it for the values or a [`PromptError`](super::PromptError).
///
/// ```no_run
/// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
/// use laravel::console::Choice;
///
/// let user_ids = console
///     .multiselect("Users?", [Choice::new(10u64, "Taylor"), Choice::new(20u64, "Jess")])
///     .default([20u64])
///     .required(true)
///     .await?;
///
/// assert_eq!(user_ids, [20]);
/// # Ok(()) }
/// ```
#[must_use = "a prompt does nothing unless awaited"]
pub struct MultiselectPrompt<'a, T>(Prompt<'a, Vec<T>>);

impl<T> fmt::Debug for ChoicePrompt<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<T> fmt::Debug for MultiselectPrompt<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<'a, T: Clone + Eq + Send + 'static> ChoicePrompt<'a, T> {
    pub(crate) fn new(console: &'a mut Console, question: String, choices: Vec<Choice<T>>) -> Self {
        Self(Prompt::new(console, question, Single(Menu { choices })))
    }

    /// Highlight the option with this value first, and return the value when there's no
    /// interaction.
    ///
    /// A value that isn't one of the options fails with
    /// [`PromptError::InvalidChoice`](super::PromptError::InvalidChoice).
    #[must_use = "use the returned builder"]
    pub fn default(mut self, value: impl Into<T>) -> Self {
        self.0.default = Some(value.into());
        self
    }

    /// Let the user filter the options by typing part of a label.
    #[must_use = "use the returned builder"]
    pub const fn searchable(mut self) -> Self {
        self.0.options.searchable = true;
        self
    }

    /// Check the selected value with a validator that returns an error message for a bad one.
    ///
    /// On a terminal, the prompt shows the message and asks again. An invalid scripted answer
    /// fails the test, and an invalid default fails with
    /// [`PromptError::InvalidAnswer`](super::PromptError::InvalidAnswer).
    #[must_use = "use the returned builder"]
    pub fn validate<F, E>(mut self, validator: F) -> Self
    where
        F: Fn(&T) -> Result<(), E> + Send + Sync + 'static,
        E: ToString,
    {
        self.0 = self.0.validate(validator);
        self
    }
}

impl<T: AsRef<str>> ChoicePrompt<'_, T> {
    /// Reject a blank string value. Off by default.
    ///
    /// Only menus of strings can hold blank values, so other menus don't offer this method.
    ///
    /// ```compile_fail
    /// # fn example(console: &mut laravel::console::Console) {
    /// use laravel::console::Choice;
    /// console.choice("Records?", [Choice::new(10u64, "Taylor")]).required(true);
    /// # }
    /// ```
    #[must_use = "use the returned builder"]
    pub const fn required(mut self, required: bool) -> Self {
        self.0.options.required = required;
        self
    }
}

impl<'a, T: Clone + Eq + Send + 'static> MultiselectPrompt<'a, T> {
    pub(crate) fn new(console: &'a mut Console, question: String, choices: Vec<Choice<T>>) -> Self {
        Self(Prompt::new(console, question, Multiple(Menu { choices })))
    }

    /// Select the options with these values first, and return the values when there's no
    /// interaction.
    ///
    /// An empty iterator selects none. A value that isn't one of the options, or that repeats,
    /// fails with [`PromptError::InvalidChoice`](super::PromptError::InvalidChoice).
    #[must_use = "use the returned builder"]
    pub fn default<I, S>(mut self, values: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<T>,
    {
        self.0.default = Some(values.into_iter().map(Into::into).collect());
        self
    }

    /// Let the user filter the options by typing part of a label.
    #[must_use = "use the returned builder"]
    pub const fn searchable(mut self) -> Self {
        self.0.options.searchable = true;
        self
    }

    /// Require at least one selection. Off by default.
    #[must_use = "use the returned builder"]
    pub const fn required(mut self, required: bool) -> Self {
        self.0.options.required = required;
        self
    }

    /// Check the selected values, in menu order, with a validator that returns an error message
    /// for a bad selection.
    ///
    /// On a terminal, the prompt shows the message and asks again. An invalid scripted answer
    /// fails the test, and an invalid default fails with
    /// [`PromptError::InvalidAnswer`](super::PromptError::InvalidAnswer).
    #[must_use = "use the returned builder"]
    pub fn validate<F, E>(mut self, validator: F) -> Self
    where
        F: Fn(&[T]) -> Result<(), E> + Send + Sync + 'static,
        E: ToString,
    {
        self.0 = self.0.validate(move |values: &Vec<T>| validator(values));
        self
    }
}

impl<'a, T: Clone + Eq + Send + 'static> IntoFuture for ChoicePrompt<'a, T> {
    type Output = Result<T, PromptError>;
    type IntoFuture = BoxFuture<'a, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        self.0.into_future()
    }
}

impl<'a, T: Clone + Eq + Send + 'static> IntoFuture for MultiselectPrompt<'a, T> {
    type Output = Result<Vec<T>, PromptError>;
    type IntoFuture = BoxFuture<'a, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        self.0.into_future()
    }
}

pub struct ChoiceAnswer {
    value: Box<dyn Any + Send>,
    name: &'static str,
}

impl ChoiceAnswer {
    pub fn new<T: Send + 'static>(value: T) -> Self {
        Self {
            value: Box::new(value),
            name: type_name::<T>(),
        }
    }
}

impl fmt::Debug for ChoiceAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match string_value(&*self.value) {
            Some(value) => value.fmt(f),
            None => f.write_str(self.name),
        }
    }
}

fn string_value(value: &dyn Any) -> Option<&str> {
    value
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| value.downcast_ref::<&str>().copied())
}

fn is_string_type<T: 'static>() -> bool {
    std::any::TypeId::of::<T>() == std::any::TypeId::of::<String>()
        || std::any::TypeId::of::<T>() == std::any::TypeId::of::<&str>()
}

struct Menu<T> {
    choices: Vec<Choice<T>>,
}

struct Single<T>(Menu<T>);

struct Multiple<T>(Menu<T>);

impl<T: Clone + Eq + 'static> Menu<T> {
    fn validate(&self, question: &str, values: &[T]) -> Result<(), PromptError> {
        let invalid = |reason: &str| PromptError::InvalidChoice {
            question: question.to_owned(),
            reason: reason.to_owned(),
        };

        if self.choices.is_empty() {
            return Err(invalid("provide at least one option"));
        }

        for (index, choice) in self.choices.iter().enumerate() {
            if self.choices[..index].iter().any(|other| other.value == choice.value) {
                return Err(invalid("provide unique option values"));
            }
        }

        for (index, value) in values.iter().enumerate() {
            let description = string_value(value).map_or_else(
                || format!("value of type `{}`", type_name::<T>()),
                |value| format!("{value:?}"),
            );
            if !self.choices.iter().any(|choice| &choice.value == value) {
                return Err(invalid(&format!("{description} isn't an option")));
            }
            if values[..index].contains(value) {
                return Err(invalid(&format!("{description} was selected more than once")));
            }
        }

        Ok(())
    }

    fn decode(&self, question: &str, answer: &ChoiceAnswer) -> Result<T, PromptError> {
        let typed = answer.value.downcast_ref::<T>();
        let text = string_value(&*answer.value);
        let string_menu = is_string_type::<T>();

        if typed.is_none() && !(string_menu && text.is_some()) {
            return Err(PromptError::InvalidChoice {
                question: question.to_owned(),
                reason: format!("expected value type `{}`, received `{}`", type_name::<T>(), answer.name),
            });
        }

        self.choices
            .iter()
            .find(|choice| typed.map_or_else(|| string_value(&choice.value) == text, |value| &choice.value == value))
            .map(|choice| choice.value.clone())
            .ok_or_else(|| PromptError::InvalidChoice {
                question: question.to_owned(),
                reason: format!("{answer:?} isn't an option"),
            })
    }

    fn normalize(&self, values: &[T]) -> Vec<T> {
        self.choices
            .iter()
            .filter(|choice| values.contains(&choice.value))
            .map(|choice| choice.value.clone())
            .collect()
    }
}

impl<T: Clone + Eq + Send + 'static> Input<T> for Single<T> {
    fn kind(&self) -> ExpectedKind {
        ExpectedKind::Choice
    }

    fn decode(&self, question: &str, answer: Answer) -> Result<T, PromptError> {
        match answer {
            Answer::Choice(answer) => self.0.decode(question, &answer),
            _ => unreachable!("the prompt checks answer types"),
        }
    }

    fn validate(&self, question: &str, value: Option<&T>) -> Result<(), PromptError> {
        self.0.validate(question, value.map_or(&[], std::slice::from_ref))
    }

    fn normalize(&self, value: T) -> T {
        self.0
            .choices
            .iter()
            .find(|choice| choice.value == value)
            .map(|choice| choice.value.clone())
            .unwrap_or(value)
    }

    fn is_missing(&self, value: &T) -> bool {
        string_value(value).is_some_and(|value| value.trim().is_empty())
    }

    fn interact(&self, question: &str, default: Option<&T>, options: &Options<T>) -> io::Result<T> {
        let mut prompt = cliclack::select(question).max_rows(menu_height());
        if options.searchable {
            prompt = prompt.filter_mode();
        }
        for choice in &self.0.choices {
            prompt = prompt.item(choice.value.clone(), &choice.label, &choice.hint);
        }
        if let Some(default) = default {
            prompt = prompt.initial_value(default.clone());
        }
        prompt.interact()
    }
}

impl<T: Clone + Eq + Send + 'static> Input<Vec<T>> for Multiple<T> {
    fn kind(&self) -> ExpectedKind {
        ExpectedKind::Multiselect
    }

    fn decode(&self, question: &str, answer: Answer) -> Result<Vec<T>, PromptError> {
        match answer {
            Answer::Multiple(answer) => {
                if let Some(values) = answer.value.downcast_ref::<Vec<T>>() {
                    return Ok(values.clone());
                }
                let strings = answer
                    .value
                    .downcast_ref::<Vec<String>>()
                    .map(|values| values.iter().map(String::as_str).collect::<Vec<_>>())
                    .or_else(|| answer.value.downcast_ref::<Vec<&str>>().cloned());
                if is_string_type::<T>()
                    && let Some(strings) = strings
                {
                    return strings
                        .into_iter()
                        .map(|value| self.0.decode(question, &ChoiceAnswer::new(value.to_owned())))
                        .collect();
                }
                Err(PromptError::InvalidChoice {
                    question: question.to_owned(),
                    reason: format!(
                        "expected value type `{}`, received `{}`",
                        type_name::<Vec<T>>(),
                        answer.name
                    ),
                })
            }
            _ => unreachable!("the prompt checks answer types"),
        }
    }

    fn validate(&self, question: &str, value: Option<&Vec<T>>) -> Result<(), PromptError> {
        self.0.validate(question, value.map_or(&[], Vec::as_slice))
    }

    fn normalize(&self, values: Vec<T>) -> Vec<T> {
        self.0.normalize(&values)
    }

    fn is_missing(&self, value: &Vec<T>) -> bool {
        value.is_empty()
    }

    fn interact(&self, question: &str, default: Option<&Vec<T>>, options: &Options<Vec<T>>) -> io::Result<Vec<T>> {
        let mut prompt = cliclack::multiselect(question)
            .max_rows(menu_height())
            .required(options.required);
        if options.searchable {
            prompt = prompt.filter_mode();
        }
        for choice in &self.0.choices {
            prompt = prompt.item(choice.value.clone(), &choice.label, &choice.hint);
        }
        if let Some(default) = default {
            prompt = prompt.initial_values(default.clone());
        }
        prompt.interact()
    }
}

fn menu_height() -> usize {
    usize::from(console::Term::stderr().size().0.saturating_sub(4).max(1))
}
