/// A custom rule's field failure or an error while performing its check.
///
/// Use [`RuleError::invalid`] for invalid input. Service and I/O errors use
/// `?`; they abort validation and reach the application's exception handler.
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
    /// A literal message attached to the submitted field.
    Invalid(String),
    /// An operational failure, such as an unavailable database.
    Failed(anyhow::Error),
}

impl RuleError {
    /// Reject the field with a literal message.
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }
}

impl<E: Into<anyhow::Error>> From<E> for RuleError {
    fn from(error: E) -> Self {
        Self::Failed(error.into())
    }
}
