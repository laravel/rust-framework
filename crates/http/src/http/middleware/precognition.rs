//! Precognition: running a route's middleware and validation without its handler, so a frontend can
//! validate a form while the user fills it in.

use std::fmt;

use axum::body::Body;
use axum::response::IntoResponse;
use http::{HeaderName, HeaderValue, StatusCode, header};

use crate::error::{Error, Result};
use crate::http::{Middleware, Next};
use crate::http::{Request, Response};

const PRECOGNITION: HeaderName = HeaderName::from_static("precognition");
const PRECOGNITION_SUCCESS: HeaderName = HeaderName::from_static("precognition-success");
const VALIDATE_ONLY: HeaderName = HeaderName::from_static("precognition-validate-only");

/// Lets a frontend validate a form before the user submits it, using Laravel Precognition's
/// JavaScript libraries.
///
/// A request with a `Precognition: true` header runs the route's middleware and the handler's
/// arguments, such as a [`Valid<T>`](crate::validation::Valid) that validates the input, but never
/// the handler itself. When the arguments are valid, the response is a `204 No Content` with a
/// `Precognition-Success: true` header. When the input isn't valid, the response is the usual
/// `422` with the field errors.
///
/// A `Precognition-Validate-Only` header, such as `email,address.city`, limits validation to the
/// fields it names, so a form shows errors only for the fields the user has filled in. A `*` stands
/// for one segment of a field's path, as in `items.*.quantity`.
///
/// Attach `HandlePrecognitiveRequests` to the routes that validate their forms this way, before the
/// route's other middleware, so they can tell a precognitive request from the real one:
///
/// ```
/// use laravel::http::middleware::HandlePrecognitiveRequests;
/// use laravel::routing::Router;
///
/// # async fn store() {}
/// fn routes(route: &mut Router) {
///     route.post("/users", store).middleware(HandlePrecognitiveRequests);
/// }
/// ```
///
/// The responses to precognitive requests carry `Precognition: true`, and every response of the
/// route carries `Vary: Precognition`. A middleware with side effects checks
/// [`Request::is_precognitive`] to skip them, and `StartSession` leaves the session as it was.
#[derive(Debug, Clone, Copy, Default)]
pub struct HandlePrecognitiveRequests;

impl Middleware for HandlePrecognitiveRequests {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        let precognitive = request.headers().get(PRECOGNITION).is_some_and(|value| value == "true");
        if precognitive {
            request.extensions_mut().insert(Precognitive);
        }

        let mut response = next.run(request).await;
        if precognitive {
            response
                .headers_mut()
                .insert(PRECOGNITION, HeaderValue::from_static("true"));
            response.extensions_mut().insert(Precognitive);
        }
        response
            .headers_mut()
            .append(header::VARY, HeaderValue::from_static("Precognition"));

        Ok(response)
    }
}

/// Marks a precognitive request, and its response for the middleware that ran before
/// [`HandlePrecognitiveRequests`], such as `StartSession`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Precognitive;

/// The response to a precognitive request whose arguments are valid.
pub(crate) fn succeeded() -> http::Response<Body> {
    let mut response = StatusCode::NO_CONTENT.into_response();
    response
        .headers_mut()
        .insert(PRECOGNITION_SUCCESS, HeaderValue::from_static("true"));
    response
}

/// Ends a precognitive request whose named fields are valid. Validation can't return the input it
/// checked, since the fields it skipped may not decode, so it returns this error instead.
#[derive(Debug)]
pub(crate) struct Passed;

impl Passed {
    pub(crate) fn error() -> Error {
        Error::new(StatusCode::NO_CONTENT, Self)
    }
}

impl fmt::Display for Passed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("The fields passed validation.")
    }
}

impl std::error::Error for Passed {}

/// Renders [`Passed`] as the response to a precognitive request whose arguments are valid.
pub(crate) fn render(error: &Error, _request: &Request, _status: StatusCode) -> Option<http::Response<Body>> {
    error.is::<Passed>().then(succeeded)
}

/// The fields that a precognitive request's `Precognition-Validate-Only` header names, separated by
/// commas. As in Laravel Classic, the names aren't trimmed, and an empty header names no field.
#[derive(Debug)]
pub(crate) struct ValidateOnly(HeaderValue);

impl ValidateOnly {
    /// The fields to validate, or `None` when the request validates every field.
    pub(crate) fn of(request: &Request) -> Option<Self> {
        if !request.is_precognitive() {
            return None;
        }

        request.headers().get(VALIDATE_ONLY).cloned().map(Self)
    }

    /// Whether the header names the field, such as `items.0.quantity` for `items.*.quantity`.
    pub(crate) fn contains(&self, field: &str) -> bool {
        self.0
            .as_bytes()
            .split(|&byte| byte == b',')
            .any(|pattern| matches(pattern, field.as_bytes()))
    }
}

/// Whether a field's path matches a pattern segment by segment, where a `*` stands for one or more
/// characters within a segment.
fn matches(pattern: &[u8], field: &[u8]) -> bool {
    let mut patterns = pattern.split(|&byte| byte == b'.');
    let mut segments = field.split(|&byte| byte == b'.');
    loop {
        match (patterns.next(), segments.next()) {
            (Some(pattern), Some(segment)) if segment_matches(pattern, segment) => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

/// Matches a segment in time proportional to the pattern's length times the segment's, since the
/// pattern comes from the client.
fn segment_matches(pattern: &[u8], segment: &[u8]) -> bool {
    let (mut p, mut s) = (0, 0);
    // The pattern after the last `*`, and where the segment continues after what that `*` took...
    let mut star = None;
    while s < segment.len() {
        if pattern.get(p) == Some(&b'*') {
            star = Some((p + 1, s + 1));
            p += 1;
            s += 1;
        } else if pattern.get(p) == Some(&segment[s]) {
            p += 1;
            s += 1;
        } else if let Some((after, taken)) = star {
            star = Some((after, taken + 1));
            p = after;
            s = taken + 1;
        } else {
            return false;
        }
    }

    p == pattern.len()
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::exact("email", "email", true)]
    #[case::other("email", "name", false)]
    #[case::prefix("email", "email_confirmation", false)]
    #[case::nested("address.city", "address.city", true)]
    #[case::parent("address", "address.city", false)]
    #[case::child("address.city", "address", false)]
    #[case::index("users.*", "users.0", true)]
    #[case::one_segment("users.*", "users.0.email", false)]
    #[case::field_of_each("users.*.email", "users.1.email", true)]
    #[case::other_field_of_each("users.*.email", "users.1.name", false)]
    #[case::every_field_of_each("users.*.*", "users.1.name", true)]
    #[case::specific_index("users.1.email", "users.0.email", false)]
    #[case::not_empty("users.*", "users.", false)]
    #[case::root("*", "email", true)]
    #[case::within_a_segment("user_*", "user_name", true)]
    #[case::within_a_segment_not_empty("user_*", "user_", false)]
    #[case::around("a*c*e", "abcde", true)]
    #[case::around_backtracks("a*c", "accc", true)]
    #[case::around_needs_each_star("a*c*e", "ace", false)]
    #[case::spaces(" name ", " name ", true)]
    #[case::spaces_matter(" name ", "name", false)]
    #[case::empty("", "email", false)]
    fn fields_match_patterns(#[case] pattern: &str, #[case] field: &str, #[case] expected: bool) {
        assert_eq!(matches(pattern.as_bytes(), field.as_bytes()), expected);
    }

    #[test]
    fn the_header_names_fields_separated_by_commas() {
        let only = ValidateOnly(HeaderValue::from_static("name,users.*.email"));

        assert!(only.contains("name"));
        assert!(only.contains("users.2.email"));
        assert!(!only.contains("email"));
        assert!(!ValidateOnly(HeaderValue::from_static("")).contains("name"));
        assert!(!ValidateOnly(HeaderValue::from_static("name, email")).contains("email"));
    }

    #[test]
    fn long_patterns_match_quickly() {
        let pattern = "*a".repeat(100);
        let segment = "a".repeat(10_000);

        assert!(!matches(format!("{pattern}b").as_bytes(), segment.as_bytes()));
    }
}
