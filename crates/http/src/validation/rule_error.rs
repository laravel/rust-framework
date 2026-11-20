/// The error a custom rule returns: a rejected field, or a check that couldn't run.
///
/// Return [`RuleError::invalid`] or [`Field::reject`](super::Field::reject) for invalid input.
/// Propagate service and I/O errors with `?`, including [`laravel::Result`](crate::Result) failures
/// from the database or cache. Those errors abort validation and reach the application's exception
/// handler with their original status, headers, and location.
///
/// ```
/// use laravel::validation::{Field, RuleError, ValidationRule};
/// struct Allowed;
/// impl ValidationRule for Allowed {
///     async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
///         if field.value.and_then(|value| value.as_str()) == Some("allowed") {
///             Ok(())
///         } else {
///             Err(RuleError::invalid("This value is unavailable."))
///         }
///     }
/// }
/// ```
#[derive(Debug)]
pub enum RuleError {
    /// The field is invalid, with the message to show for it.
    Invalid(String),
    /// The check couldn't run, such as when the database is unavailable.
    Failed(crate::Error),
}

impl RuleError {
    /// Returns an error that rejects the field with `message` as written. Placeholders such as
    /// `:attribute` stay as they are, so use [`Field::reject`](super::Field::reject) to fill them in.
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }
}

/// Anything `?` converts into [`laravel::Error`](crate::Error): any error type,
/// `anyhow::Error`, and `laravel::Error` itself.
impl<E> From<E> for RuleError
where
    crate::Error: From<E>,
{
    #[track_caller]
    fn from(error: E) -> Self {
        Self::Failed(crate::Error::from(error))
    }
}
