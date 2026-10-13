//! Input that isn't valid, by field.

use std::fmt;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Input validation failures, with messages by field, such as `user.email`.
/// For HTTP requests, the JSON response has a `422 Unprocessable Content`
/// status and the following shape:
///
/// ```json
/// { "message": "The email field is required.", "errors": { "email": ["The email field is required."] } }
/// ```
///
/// [`Request::parse`](crate::Request::parse) fails with one, naming every
/// field that didn't fit. [`Request::validate`](crate::Request::validate)
/// also evaluates declared rules and redirects browser forms with a session
/// back with errors and old input. Only the field messages are serialized.
///
/// ```
/// use laravel::validation::InvalidInput;
///
/// let errors = InvalidInput::new().with("email", "This email address is already taken.");
/// assert_eq!(errors.errors()["email"], ["This email address is already taken."]);
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct InvalidInput {
    errors: IndexMap<String, Vec<String>>,
    // Capture input before the exception boundary loses access to the body consumed by the extractor...
    #[serde(skip)]
    pub(crate) input: Option<Box<Map<String, Value>>>,
}

impl InvalidInput {
    /// No errors yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a message for a field.
    #[must_use]
    pub fn with(mut self, field: impl Into<String>, message: impl Into<String>) -> Self {
        self.add(field, message);
        self
    }

    /// Add a message for a field.
    pub fn add(&mut self, field: impl Into<String>, message: impl Into<String>) -> &mut Self {
        self.errors.entry(field.into()).or_default().push(message.into());
        self
    }

    /// The messages, by field, in the order they were added.
    #[must_use]
    pub const fn errors(&self) -> &IndexMap<String, Vec<String>> {
        &self.errors
    }

    /// Whether there are no errors.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.errors.is_empty()
    }
}

/// The first message and the number of remaining messages:
/// "The name field is required. (and 1 more error)".
impl fmt::Display for InvalidInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut messages = self.errors.values().flatten();
        let Some(first) = messages.next() else {
            return f.write_str("The given data was invalid.");
        };

        f.write_str(first)?;
        match messages.count() {
            0 => Ok(()),
            1 => f.write_str(" (and 1 more error)"),
            more => write!(f, " (and {more} more errors)"),
        }
    }
}

impl std::error::Error for InvalidInput {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_say_how_many_more_there_are() {
        let input = InvalidInput::new()
            .with("name", "The name field is required.")
            .with("email", "The email field is required.")
            .with("email", "The email must be valid.");

        assert_eq!(input.to_string(), "The name field is required. (and 2 more errors)");
    }

    #[test]
    fn empty_single_and_two_message_summaries_match_classic() {
        let mut input = InvalidInput::new();
        assert_eq!(input.to_string(), "The given data was invalid.");
        input.add("name", "The name field is required.");
        assert_eq!(input.to_string(), "The name field is required.");
        input.add("email", "The email field is required.");
        assert_eq!(input.to_string(), "The name field is required. (and 1 more error)");
    }
}
