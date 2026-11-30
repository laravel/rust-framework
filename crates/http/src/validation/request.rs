use http::StatusCode;
use serde::de::DeserializeOwned;

use super::invalid_input::submitted_form;
use super::messages::Message;
use super::{InvalidInput, QueryInput, ValidatesRequest, Validation, ValidationError, typed};
use crate::error::{Error, Result};
use crate::http::Request;
use crate::http::input::{InputObject, InputValue};

impl Request {
    /// Returns the JSON body deserialized into a type, whatever its shape: an object, a list such
    /// as a batch of items, or a single value. Request input holds only objects, so a handler
    /// reads a list or a single value with this method.
    ///
    /// ```no_run
    /// # #[derive(serde::Deserialize)] struct Item { sku: String }
    /// async fn import(request: laravel::http::Request) -> laravel::Result<String> {
    ///     let items: Vec<Item> = request.json()?;
    ///     Ok(format!("{} items", items.len()))
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a `400` error when the body isn't JSON or is a multipart form. Like
    /// [`parse`](Self::parse), returns a `422` error that names the field when the body doesn't fit
    /// the type. In middleware that hasn't read the body with [`load_input`](Self::load_input),
    /// returns a `500` error.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T> {
        let value = InputValue::from(self.json_body()?);
        let (decoded, passwords) = typed::deserialize_passwords(&value);
        let passwords = match &value {
            InputValue::Object(object) => expand_password_confirmations(object, passwords),
            _ => passwords,
        };
        self.hide_passwords(passwords);
        decoded.map_err(|invalid| Error::new(StatusCode::UNPROCESSABLE_ENTITY, invalid))
    }

    /// Decodes and validates the request's input with the rules declared on `T`.
    ///
    /// First, `T`'s [`authorize`](ValidatesRequest::authorize) runs. Then validation uses the
    /// rules that `T`'s [`rules`](ValidatesRequest::rules) returns. The error lists both rule
    /// errors and decoding errors, even when one field's error prevents the type from being
    /// constructed.
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError::Invalid`] when fields don't pass. As a response, that error is a
    /// `422` for JSON and API requests. A browser request with a session gets a redirect back with
    /// the errors and old input, without passwords.
    ///
    /// Returns [`ValidationError::Failed`] with a `403` when `authorize` returns `false`. It also
    /// returns `Failed` with the error of `authorize`, `rules`, or an async rule that couldn't run.
    /// Match `Invalid` to render the form yourself, or propagate the error with `?` for the
    /// standard responses.
    ///
    /// ```no_run
    /// # async fn store(request: laravel::http::Request) -> laravel::Result<()> {
    /// #[derive(serde::Deserialize, laravel::validation::Validate)]
    /// #[validate(anyone)]
    /// struct StorePost {
    ///     #[validate(bail, required, max_length(255))]
    ///     title: String,
    /// }
    ///
    /// let post: StorePost = request.validate().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn validate<T: DeserializeOwned + ValidatesRequest>(
        &self,
    ) -> impl std::future::Future<Output = Result<T, ValidationError>> + Send + '_ {
        let input = self.input_tree();
        async move {
            let declared = T::declared_rules();
            self.hide_passwords(declared.password_paths(input));
            if !T::authorize(self).await.map_err(ValidationError::Failed)? {
                return Err(ValidationError::Failed(crate::abort_with(
                    403,
                    "This action is unauthorized.",
                )));
            }
            let rules = T::rules(self, declared).await.map_err(ValidationError::Failed)?;
            self.hide_passwords(rules.password_paths(input));
            let mut validation = rules
                .validate_input(input, Some(self))
                .await
                .map_err(ValidationError::Failed)?;
            for conflict in self.conflicts() {
                validation.reject(conflict);
            }
            let decoded = std::cell::Cell::new(None);
            let discovered_passwords = std::cell::RefCell::new(Vec::new());
            let result = decode_validated(input, validation, &|input, message| {
                let (value, passwords) = typed::deserialize_input_with_passwords::<T>(input, message);
                discovered_passwords.borrow_mut().extend(passwords);
                decoded.set(Some(value?));
                Ok(())
            });
            self.hide_passwords(expand_password_confirmations(input, discovered_passwords.into_inner()));
            result.map_err(|errors| {
                ValidationError::Invalid(errors.for_form(submitted_form(input).unwrap_or(T::form())))
            })?;
            super::invalid_input::ValidatedForm::set(T::form());

            Ok(decoded
                .into_inner()
                .unwrap_or_else(|| unreachable!("input that decodes sets the decoded value")))
        }
    }

    /// Deserializes all of the request's non-file input into a type.
    ///
    /// Forms send every value as text, so numbers and booleans are parsed from the text. For
    /// example, `age=42` reads as a `u32`, and a checked checkbox's `on` reads as `true`.
    ///
    /// Nested fields such as `address[city]` or `items[0][sku]` deserialize into nested structs
    /// and lists. A list holds its entries in index order, even when the form sends `items[1]`
    /// before `items[0]`. A `null` field counts as missing unless its type is an `Option`.
    ///
    /// # Errors
    ///
    /// Returns an [`InvalidInput`] error, a `422 Unprocessable Content`, that names each field
    /// that doesn't match the type. For example, a missing `email` field gets the message "The
    /// email field is required." The error names at most 1,000 fields. For input of more than
    /// about a thousand values, it names only the first missing fields.
    pub fn parse<T: DeserializeOwned>(&self) -> Result<T> {
        let input = self.non_file_input();
        let (decoded, passwords) = typed::deserialize_input_passwords(&input);
        self.hide_passwords(expand_password_confirmations(&input, passwords));
        decoded.map_err(|invalid| Error::new(StatusCode::UNPROCESSABLE_ENTITY, invalid))
    }

    /// Deserializes and validates the query string alone into a [`QueryInput`] type, ignoring the
    /// body, so a body field can't stand in for a query parameter. Values are parsed from text as
    /// [`parse`](Self::parse) parses them, and input middleware such as `TrimStrings` and
    /// `ConvertEmptyStringsToNull` apply.
    ///
    /// Mark the struct with `#[laravel::query]`. Fields with a fallback (`Option<T>`,
    /// `#[default]`, `#[default = expr]`, or `#[serde(default)]`) are lenient: missing, blank
    /// (`?q=`), or invalid (`?page=abc`) values fall back to `None` or their default. Fields
    /// without a fallback are required.
    ///
    /// ```no_run
    /// # async fn index(request: laravel::http::Request) -> laravel::Result<()> {
    /// #[laravel::query]
    /// struct Search {
    ///     #[default]
    ///     q: String,
    ///     #[default = 1]
    ///     page: u32,
    /// }
    ///
    /// let search: Search = request.query().await?;
    /// # let _ = (search.q, search.page);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a `400 Bad Request` wrapping an [`InvalidInput`] when a required parameter (one
    /// without `Option` or a default) is missing, blank, or invalid, or when so many fields fail
    /// that validation stops early. API clients receive a `400` JSON response with the field
    /// errors, and browsers receive a `400` error page rather than a redirect. Any operational
    /// failure from an async validation rule (such as a database outage) is returned with its
    /// original error.
    pub async fn query<T: DeserializeOwned + QueryInput>(&self) -> Result<T> {
        let input = self.query_input();
        let rules = T::declared_rules();
        self.hide_passwords(rules.password_paths(&input));
        let defaults = T::__defaults();
        let discovered_passwords = std::sync::Mutex::new(Vec::new());
        let result = rules
            .decode_query(&input, Some(self), T::__lenient(), &defaults, |input, message| {
                let (value, passwords) = typed::deserialize_input_with_passwords::<T>(input, message);
                discovered_passwords
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .extend(passwords);
                value
            })
            .await?;
        let discovered = discovered_passwords
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.hide_passwords(expand_password_confirmations(&input, discovered));
        result.map_err(|invalid| Error::new(StatusCode::BAD_REQUEST, invalid))
    }
}

fn expand_password_confirmations(input: &InputObject, paths: Vec<Vec<String>>) -> Vec<Vec<String>> {
    let mut expanded = Vec::with_capacity(paths.len());
    for path in paths {
        for index in 0..path.len().saturating_sub(1) {
            let Some(parent) = object_at_segments(input, &path[..index]) else {
                break;
            };
            let confirmation = format!("{}_confirmation", path[index]);
            let Some(confirm_value) = parent.get(&confirmation) else {
                continue;
            };
            let mut confirm_path = path[..index].to_vec();
            confirm_path.push(confirmation);
            if has_value_at_segments(confirm_value, &path[index + 1..]) {
                confirm_path.extend(path[index + 1..].iter().cloned());
            }
            expanded.push(confirm_path);
        }
        expanded.push(path);
    }
    expanded
}

fn object_at_segments<'a>(input: &'a InputObject, segments: &[String]) -> Option<&'a InputObject> {
    let Some((first, rest)) = segments.split_first() else {
        return Some(input);
    };
    let mut current = input.get(first)?;
    for segment in rest {
        current = step_input(current, segment)?;
    }
    match current {
        InputValue::Object(object) => Some(object),
        _ => None,
    }
}

fn has_value_at_segments(mut value: &InputValue, segments: &[String]) -> bool {
    for segment in segments {
        let Some(next) = step_input(value, segment) else {
            return false;
        };
        value = next;
    }
    true
}

fn step_input<'a>(value: &'a InputValue, segment: &str) -> Option<&'a InputValue> {
    match value {
        InputValue::Object(object) => object.get(segment),
        InputValue::Array(items) => segment.parse::<usize>().ok().and_then(|index| items.get(index)),
        _ => None,
    }
}

/// The message for a value at a path that doesn't decode.
type DecodingMessage<'a> = dyn Fn(&[String], &Message) -> String + 'a;

/// Decodes input into a value that the caller keeps, given the message for a value that doesn't decode.
type Decode<'a> = dyn Fn(&InputObject, &DecodingMessage<'_>) -> Result<(), InvalidInput> + 'a;

/// Decode validated `input` with `decode`, which takes the input and the message for a value that
/// doesn't decode. It names no type to decode into, so it compiles once for every validated type.
fn decode_validated(input: &InputObject, validation: Validation, decode: &Decode<'_>) -> Result<(), InvalidInput> {
    let decoded = decode(input, &|path, message| validation.decoding_message(path, message));
    validation.finish(decoded)
}
