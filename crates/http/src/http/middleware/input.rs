//! Middleware that normalize string input before handlers read it.

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::error::Result;
use crate::http::input::PASSWORD_FIELDS;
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
#[derive(Debug, Clone)]
pub struct TrimStrings {
    except: Arc<[String]>,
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
        Self {
            except: PASSWORD_FIELDS
                .into_iter()
                .map(str::to_owned)
                .chain(fields.into_iter().map(Into::into))
                .collect(),
        }
    }

    fn transform(&self) -> impl Fn(&mut Map<String, Value>) + Send + Sync + 'static {
        let except = Arc::clone(&self.except);

        move |input| {
            each_string(input, &|path, value| {
                if let Value::String(string) = value
                    && !except.iter().any(|field| field == path)
                {
                    let trimmed = string.trim_matches(|c: char| c.is_whitespace() || c == '\0');
                    if trimmed.len() != string.len() {
                        *string = trimmed.to_owned();
                    }
                }
            });
        }
    }
}

impl Default for TrimStrings {
    /// Trim every field except the top-level password fields.
    fn default() -> Self {
        Self::except(std::iter::empty::<String>())
    }
}

impl Middleware for TrimStrings {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        request.transform_input(self.transform());
        Ok(next.run(request).await)
    }
}

/// Turns empty string input into `null`, except the fields you name.
///
/// `ConvertEmptyStringsToNull` is in the default global middleware, after [`TrimStrings`], so a
/// field that holds only whitespace also becomes `null`. Like `TrimStrings`, it converts the input
/// when the handler reads it.
#[derive(Debug, Clone)]
pub struct ConvertEmptyStringsToNull {
    except: Arc<[String]>,
}

impl ConvertEmptyStringsToNull {
    /// Convert every field except these, named by dot-notation path, such as `address.line_2`.
    pub fn except<I, S>(fields: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            except: fields.into_iter().map(Into::into).collect(),
        }
    }

    fn transform(&self) -> impl Fn(&mut Map<String, Value>) + Send + Sync + 'static {
        let except = Arc::clone(&self.except);

        move |input| {
            each_string(input, &|path, value| {
                if value.as_str() == Some("") && !except.iter().any(|field| field == path) {
                    *value = Value::Null;
                }
            });
        }
    }
}

impl Default for ConvertEmptyStringsToNull {
    fn default() -> Self {
        Self::except(Vec::<String>::new())
    }
}

impl Middleware for ConvertEmptyStringsToNull {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        request.transform_input(self.transform());
        Ok(next.run(request).await)
    }
}

fn each_string(input: &mut Map<String, Value>, visit: &impl Fn(&str, &mut Value)) {
    for (key, value) in input.iter_mut() {
        walk(value, key, visit);
    }
}

fn walk(value: &mut Value, path: &str, visit: &impl Fn(&str, &mut Value)) {
    match value {
        Value::String(_) => visit(path, value),
        Value::Array(items) => {
            for (index, item) in items.iter_mut().enumerate() {
                walk(item, &format!("{path}.{index}"), visit);
            }
        }
        Value::Object(object) => {
            for (key, item) in object.iter_mut() {
                walk(item, &format!("{path}.{key}"), visit);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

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

        TrimStrings::default().transform()(&mut input);
        ConvertEmptyStringsToNull::default().transform()(&mut input);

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

        TrimStrings::except(["secret"]).transform()(&mut input);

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

        ConvertEmptyStringsToNull::except(["kept"]).transform()(&mut input);

        assert_eq!(Value::Object(input), json!({ "kept": "", "nulled": null }));
    }
}
