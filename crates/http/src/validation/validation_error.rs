use std::fmt;

use super::InvalidInput;

/// The error from validating input: field errors, or a failure that stopped validation.
///
/// [`Request::validate`](crate::http::Request::validate) and [`Rules::validate`](super::Rules::validate)
/// return it, so a handler can match the field errors without downcasting. Propagating it with `?`
/// from a handler that returns [`laravel::Result`](crate::Result) sends the usual validation or
/// error response.
///
/// ```no_run
/// use laravel::prelude::*;
/// use laravel::validation::{Validate, ValidationError};
///
/// #[derive(serde::Deserialize, Validate)]
/// #[validate(anyone)]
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
    /// Field errors, including decoding failures.
    Invalid(InvalidInput),
    /// Validation stopped: `authorize` returned `false`, which is a `403`, or a check couldn't run,
    /// such as when the database is unavailable.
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
    use crate::error::ErrorInternals as _;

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
