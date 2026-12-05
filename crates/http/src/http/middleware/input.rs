//! Middleware that normalize string input before handlers read it.

use std::fmt;
use std::sync::Arc;

use crate::error::Result;
use crate::http::input::{PASSWORD_FIELDS, StringChange, Transform};
use crate::http::{Middleware, Next};
use crate::http::{Request, Response};

/// Trims leading and trailing whitespace and NUL bytes from string input, except passwords and the
/// fields you name. Validation skips most rules on a string of only those characters, as Laravel
/// does, so trimming them keeps such a string from reaching a handler unchecked.
///
/// `TrimStrings` is in the default global middleware. It trims the input when the handler reads
/// it, including strings inside arrays and nested objects, and it never reads the body only to
/// trim it.
///
/// ```
/// use laravel::http::MiddlewareConfig;
/// use laravel::http::middleware::TrimStrings;
///
/// fn configure(middleware: &mut MiddlewareConfig) {
///     middleware.replace(TrimStrings::except(["signature"]));
/// }
/// ```
#[derive(Clone)]
pub struct TrimStrings {
    except: Arc<[String]>,
    transform: Transform,
}

impl fmt::Debug for TrimStrings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrimStrings").field("except", &self.except).finish()
    }
}

impl TrimStrings {
    /// Trim every field except these, named by dot-notation path, such as `address.line_1`.
    ///
    /// The top-level `password`, `password_confirmation`, and `current_password` fields are
    /// always left untrimmed as well.
    pub fn except<I, S>(fields: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let except: Arc<[String]> = PASSWORD_FIELDS
            .into_iter()
            .map(str::to_owned)
            .chain(fields.into_iter().map(Into::into))
            .collect();
        let transform = build_trim_transform(Arc::clone(&except));
        Self { except, transform }
    }

    pub(crate) fn apply_to(&self, request: &mut Request) {
        request.transform_input_arc(self.transform.clone());
    }

    pub(crate) fn apply_to_http(&self, request: &mut axum::extract::Request, can_skip_empty: bool) {
        apply_transform_to_http(&self.transform, request, can_skip_empty);
    }

    #[cfg(test)]
    fn transform(&self) -> Transform {
        self.transform.clone()
    }
}

fn apply_transform_to_http(transform: &Transform, request: &mut axum::extract::Request, can_skip_empty: bool) {
    if can_skip_empty
        && request.uri().query().is_none()
        && http_body::Body::is_end_stream(request.body())
        && !crate::http::request::has_loaded_input(request.extensions())
    {
        return;
    }
    request
        .extensions_mut()
        .get_or_insert_default::<crate::http::input::Transforms>()
        .push(transform.clone());
}

fn build_trim_transform(except: Arc<[String]>) -> Transform {
    Transform::Strings(Arc::new(move |path, text| {
        let trimmed = text.trim_matches(|c: char| c.is_whitespace() || c == '\0');
        if trimmed.len() == text.len() || except.iter().any(|field| field == path) {
            StringChange::Keep
        } else {
            StringChange::Replace(trimmed.to_owned())
        }
    }))
}

impl Default for TrimStrings {
    /// Trim every field except the top-level password fields.
    fn default() -> Self {
        Self::except(std::iter::empty::<String>())
    }
}

impl Middleware for TrimStrings {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        self.apply_to(&mut request);
        Ok(next.run(request).await)
    }
}

/// Turns empty string input into `null`, except the fields you name.
///
/// `ConvertEmptyStringsToNull` is in the default global middleware, after [`TrimStrings`], so a
/// field that holds only whitespace also becomes `null`. Like `TrimStrings`, it converts the input
/// when the handler reads it.
#[derive(Clone)]
pub struct ConvertEmptyStringsToNull {
    except: Arc<[String]>,
    transform: Transform,
}

impl fmt::Debug for ConvertEmptyStringsToNull {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConvertEmptyStringsToNull")
            .field("except", &self.except)
            .finish()
    }
}

impl ConvertEmptyStringsToNull {
    /// Convert every field except these, named by dot-notation path, such as `address.line_2`.
    pub fn except<I, S>(fields: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let except: Arc<[String]> = fields.into_iter().map(Into::into).collect();
        let transform = build_empty_to_null_transform(Arc::clone(&except));
        Self { except, transform }
    }

    pub(crate) fn apply_to(&self, request: &mut Request) {
        request.transform_input_arc(self.transform.clone());
    }

    pub(crate) fn apply_to_http(&self, request: &mut axum::extract::Request, can_skip_empty: bool) {
        apply_transform_to_http(&self.transform, request, can_skip_empty);
    }

    #[cfg(test)]
    fn transform(&self) -> Transform {
        self.transform.clone()
    }
}

fn build_empty_to_null_transform(except: Arc<[String]>) -> Transform {
    Transform::Strings(Arc::new(move |path, text| {
        if text.is_empty() && !except.iter().any(|field| field == path) {
            StringChange::Null
        } else {
            StringChange::Keep
        }
    }))
}

impl Default for ConvertEmptyStringsToNull {
    fn default() -> Self {
        Self::except(Vec::<String>::new())
    }
}

impl Middleware for ConvertEmptyStringsToNull {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        self.apply_to(&mut request);
        Ok(next.run(request).await)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn trims_then_converts_except_the_given_fields() {
        let Value::Object(mut input) = json!({
            "name": "  Taylor  ",
            "password": "  secret  ",
            "empty": "   ",
            "tags": [" a ", ""],
            "user": { "bio": " hi " },
        }) else {
            unreachable!()
        };

        TrimStrings::default().transform().apply(&mut input);
        ConvertEmptyStringsToNull::default().transform().apply(&mut input);

        assert_eq!(
            Value::Object(input),
            json!({
                "name": "Taylor",
                "password": "  secret  ",
                "empty": null,
                "tags": ["a", null],
                "user": { "bio": "hi" },
            })
        );
    }

    #[test]
    fn fields_given_to_except_are_added_to_the_passwords() {
        let Value::Object(mut input) = json!({ "password": " pw ", "secret": " s ", "name": " n " }) else {
            unreachable!()
        };

        TrimStrings::except(["secret"]).transform().apply(&mut input);

        assert_eq!(
            Value::Object(input),
            json!({ "password": " pw ", "secret": " s ", "name": "n" })
        );
    }

    #[test]
    fn empty_strings_become_null_except_the_given_fields() {
        let Value::Object(mut input) = json!({ "kept": "", "nulled": "" }) else {
            unreachable!()
        };

        ConvertEmptyStringsToNull::except(["kept"])
            .transform()
            .apply(&mut input);

        assert_eq!(Value::Object(input), json!({ "kept": "", "nulled": null }));
    }

    #[test]
    fn nested_fields_are_excepted_by_their_dot_path() {
        let Value::Object(mut input) = json!({
            "address": { "line_1": " a ", "line_2": " b " },
            "tags": [" x ", " y "],
        }) else {
            unreachable!()
        };

        TrimStrings::except(["address.line_2", "tags.1"])
            .transform()
            .apply(&mut input);

        assert_eq!(
            Value::Object(input),
            json!({
                "address": { "line_1": "a", "line_2": " b " },
                "tags": ["x", " y "],
            })
        );
    }
}
