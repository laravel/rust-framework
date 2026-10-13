use std::fmt;

use super::InvalidInput;

/// Invalid request input or a failure while checking it.
///
/// [`Request::validate`](crate::Request::validate) and [`Rules::validate`](super::Rules::validate)
/// return this error so handlers can render field errors without downcasting. Using `?`
/// in a handler returning [`crate::Result`] preserves the normal validation and exception responses.
///
/// ```no_run
/// use laravel::prelude::*;
/// use laravel::validation::{Validate, ValidationError};
///
/// #[derive(serde::Deserialize, Validate)]
/// struct Input {
///     #[validate(required)]
///     name: String,
/// }
///
/// async fn store(request: Request) -> laravel::Result<Response> {
///     let input = match request.validate::<Input>().await {
///         Ok(input) => input,
///         Err(ValidationError::Invalid(errors)) => {
///             return Ok(Response::new((
///                 StatusCode::UNPROCESSABLE_ENTITY,
///                 view("users.create", data! { name => request.string("name") })
///                     .with_errors(&errors),
///             )));
///         }
///         Err(ValidationError::Failed(error)) => return Err(error),
///     };
///     Ok(Response::new(format!("Hello, {}", input.name)))
/// }
/// ```
#[derive(Debug)]
pub enum ValidationError {
    /// Field errors, including decoding failures and captured old input.
    Invalid(InvalidInput),
    /// An operational failure, such as an unavailable database.
    Failed(crate::Error),
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(errors) => errors.fmt(f),
            Self::Failed(error) => error.fmt(f),
        }
    }
}

// Convert contents directly so the exception handler retains InvalidInput's type and original error metadata...
impl From<ValidationError> for crate::Error {
    #[track_caller]
    fn from(error: ValidationError) -> Self {
        match error {
            ValidationError::Invalid(errors) => errors.into(),
            ValidationError::Failed(error) => error,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_conversion_preserves_the_original_error() {
        let original =
            crate::Error::new(503, std::io::Error::other("directory offline")).with_header("retry-after", "30");
        let location = original.location();
        let type_name = original.type_name();
        let error: crate::Error = ValidationError::Failed(original).into();

        assert!(error.is::<std::io::Error>());
        assert_eq!(error.status(), http::StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error.headers().unwrap()["retry-after"], "30");
        assert_eq!(error.location(), location);
        assert_eq!(error.type_name(), type_name);
        assert_eq!(error.to_string(), "directory offline");
    }
}
