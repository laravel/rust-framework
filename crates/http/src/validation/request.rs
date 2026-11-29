use http::StatusCode;
use serde::de::DeserializeOwned;

use super::invalid_input::submitted_form;
use super::messages::Message;
use super::{InvalidInput, QueryInput, Rules, ValidatesRequest, Validation, ValidationError, typed};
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
        typed::deserialize(&value, &[]).map_err(|invalid| Error::new(StatusCode::UNPROCESSABLE_ENTITY, invalid))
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
    ///     #[validate(bail, required, max_length = 255)]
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
        self.validate_with(|rules| rules)
    }

    /// Decodes and validates input with the rules declared on `T`, plus rules that the handler
    /// adds.
    ///
    /// Use this when a rule needs a value that only the handler has, such as the ID of the record
    /// being updated. The closure receives `T`'s rules and returns the rules to validate with. Added
    /// rules run after the field's declared rules.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`validate`](Self::validate), with the same responses.
    ///
    /// ```no_run
    /// # #[cfg(feature = "database")]
    /// # async fn update(request: laravel::http::Request, team_id: i64) -> laravel::Result<()> {
    /// use laravel::validation::{DatabaseRules, Rule, Validate};
    ///
    /// #[derive(serde::Deserialize, Validate)]
    /// #[validate(anyone)]
    /// struct UpdateTeam {
    ///     #[validate(required, max_length = 255)]
    ///     name: String,
    /// }
    ///
    /// let team: UpdateTeam = request
    ///     .validate_with(|rules| {
    ///         rules.field("name", [Rule::unique_in::<String>("teams", "name").ignore(team_id)])
    ///     })
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn validate_with<'a, T: DeserializeOwned + ValidatesRequest>(
        &'a self,
        rules: impl FnOnce(Rules) -> Rules + Send + 'a,
    ) -> impl std::future::Future<Output = Result<T, ValidationError>> + Send + 'a {
        let input = self.input_tree();
        async move {
            if !T::authorize(self).await.map_err(ValidationError::Failed)? {
                return Err(ValidationError::Failed(crate::abort_with(
                    403,
                    "This action is unauthorized.",
                )));
            }
            let rules = rules(
                T::rules(self, T::declared_rules())
                    .await
                    .map_err(ValidationError::Failed)?,
            );
            self.hide_passwords(rules.password_paths(input));
            let mut validation = rules
                .validate_input(input, Some(self))
                .await
                .map_err(ValidationError::Failed)?;
            for conflict in self.conflicts() {
                validation.reject(conflict);
            }
            let decoded = std::cell::Cell::new(None);
            decode_validated(input, validation, &|input, message| {
                decoded.set(Some(typed::deserialize_input_with::<T>(input, message)?));
                Ok(())
            })
            .map_err(|errors| ValidationError::Invalid(errors.for_form(submitted_form(input).unwrap_or(T::form()))))?;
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
        typed::deserialize_input(&self.non_file_input())
            .map_err(|invalid| Error::new(StatusCode::UNPROCESSABLE_ENTITY, invalid))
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
        let validation = rules.validate_input(&input, Some(self)).await?;
        validation
            .decode_query(&rules, &input, T::__lenient(), |input, message| {
                typed::deserialize_input_with::<T>(input, message)
            })
            .map_err(|invalid| Error::new(StatusCode::BAD_REQUEST, invalid))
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
