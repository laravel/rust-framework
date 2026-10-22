//! Input that isn't valid, by field.

use std::fmt;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

/// Input validation failures, with messages by field, such as `user.email`.
/// For HTTP requests, the JSON response has a `422 Unprocessable Content`
/// status and the following shape:
///
/// ```json
/// { "message": "The email field is required.", "errors": { "email": ["The email field is required."] } }
/// ```
///
/// [`Request::parse`](crate::http::Request::parse) fails with one, naming every
/// field that didn't fit, and [`Request::validate`](crate::http::Request::validate)
/// also evaluates declared rules. However an `InvalidInput` is created, it
/// redirects a browser form that has a session back with errors and old input.
/// Serialization includes only the field messages.
///
/// ```
/// use laravel::validation::InvalidInput;
///
/// let errors = InvalidInput::new().with("email", "This email address is already taken.");
/// assert_eq!(errors.errors()["email"], ["This email address is already taken."]);
/// ```
///
/// The errors belong to the page's `default` form unless you name another with
/// [`for_form`](Self::for_form), so a page with several forms can show each
/// form's errors on their own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct InvalidInput {
    errors: IndexMap<String, Vec<String>>,
    #[serde(skip, default = "default_form")]
    form: String,
}

impl Default for InvalidInput {
    fn default() -> Self {
        Self {
            errors: IndexMap::new(),
            form: default_form(),
        }
    }
}

fn default_form() -> String {
    "default".to_owned()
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

    /// Name the form the errors belong to, for a page with several forms.
    /// Views read them with `error("email", form="login")`, and JSON responses
    /// don't name the form.
    ///
    /// ```
    /// use laravel::validation::InvalidInput;
    ///
    /// let errors = InvalidInput::new().with("email", "These credentials do not match our records.").for_form("login");
    /// assert_eq!(errors.form(), "login");
    /// ```
    #[must_use]
    pub fn for_form(mut self, form: impl Into<String>) -> Self {
        self.form = form.into();
        self
    }

    /// The form the errors belong to: `default` unless named with [`for_form`](Self::for_form).
    #[must_use]
    pub fn form(&self) -> &str {
        &self.form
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

/// Fail with an [`InvalidInput`] built from `field => message` pairs, by
/// returning it from the current function, as `return Err(..)` would.
///
/// A field is a name, or a quoted path such as `"items.0.quantity"`. A list
/// of messages, or the same field more than once, gives a field several
/// messages, in order.
///
/// ```
/// use laravel::validation::invalid;
///
/// fn check(taken: bool) -> laravel::Result<()> {
///     if taken {
///         invalid!(
///             email => "This email address is already taken.",
///             password => ["The password is too common.", "The password appeared in a data breach."],
///             "items.0.quantity" => "Only 3 are left in stock.",
///         );
///     }
///
///     Ok(())
/// }
///
/// let error = check(true).unwrap_err();
/// let errors = error.downcast_ref::<laravel::validation::InvalidInput>().unwrap().errors();
///
/// assert_eq!(errors["password"].len(), 2);
/// assert_eq!(errors["items.0.quantity"], ["Only 3 are left in stock."]);
/// ```
///
/// To decide after collecting errors, build an [`InvalidInput`] with
/// [`add`](InvalidInput::add) and return it when it isn't empty.
#[macro_export]
#[doc(hidden)]
macro_rules! __invalid {
    (@add $errors:ident;) => {};
    (@add $errors:ident; $field:ident => [$($message:expr),+ $(,)?] $(, $($rest:tt)*)?) => {
        $( $errors.add($crate::view::__private::name(::std::stringify!($field)), $message); )+
        $crate::__invalid!(@add $errors; $($($rest)*)?);
    };
    (@add $errors:ident; $field:literal => [$($message:expr),+ $(,)?] $(, $($rest:tt)*)?) => {
        $( $errors.add($field, $message); )+
        $crate::__invalid!(@add $errors; $($($rest)*)?);
    };
    (@add $errors:ident; $field:ident => $message:expr $(, $($rest:tt)*)?) => {
        $errors.add($crate::view::__private::name(::std::stringify!($field)), $message);
        $crate::__invalid!(@add $errors; $($($rest)*)?);
    };
    (@add $errors:ident; $field:literal => $message:expr $(, $($rest:tt)*)?) => {
        $errors.add($field, $message);
        $crate::__invalid!(@add $errors; $($($rest)*)?);
    };
    ($($fields:tt)+) => {{
        let mut errors = $crate::validation::InvalidInput::new();
        $crate::__invalid!(@add errors; $($fields)+);
        return ::core::result::Result::Err(::core::convert::Into::into(errors));
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries_show_the_first_message_and_count_the_rest() {
        let mut input = InvalidInput::new();
        assert_eq!(input.to_string(), "The given data was invalid.");
        input.add("name", "The name field is required.");
        assert_eq!(input.to_string(), "The name field is required.");
        input.add("email", "The email field is required.");
        assert_eq!(input.to_string(), "The name field is required. (and 1 more error)");
        input.add("email", "The email must be valid.");
        assert_eq!(input.to_string(), "The name field is required. (and 2 more errors)");
    }
}
