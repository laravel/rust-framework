//! Input normalization.
//!
//! Both are ordinary [`Request::transform_input`] middleware: input is
//! normalized whenever it's read, and never read just to normalize it.

use std::sync::Arc;

use serde_json::{Map, Value};

use super::{Middleware, Next};
use crate::error::Result;
use crate::http::input::each_string;
use crate::http::{Request, Response};

/// Trims whitespace from string input, except passwords and the given
/// fields.
#[derive(Debug, Clone)]
pub struct TrimStrings {
    except: Arc<[String]>,
}

/// The fields never trimmed.
const PASSWORDS: [&str; 3] = ["current_password", "password", "password_confirmation"];

impl TrimStrings {
    /// Trim every field except passwords and these, by dot-notation path.
    /// These exceptions are added to the password fields, which are never trimmed.
    pub fn except<I, S>(fields: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            except: PASSWORDS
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
                    let trimmed = string.trim();
                    if trimmed.len() != string.len() {
                        *string = trimmed.to_owned();
                    }
                }
            });
        }
    }
}

impl Default for TrimStrings {
    /// Passwords are never trimmed.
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

/// Turns empty string input into `null`, except the given fields.
#[derive(Debug, Clone)]
pub struct ConvertEmptyStringsToNull {
    except: Arc<[String]>,
}

impl ConvertEmptyStringsToNull {
    /// Convert every field except these, by dot-notation path.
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
