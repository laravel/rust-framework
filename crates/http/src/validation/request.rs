use http::StatusCode;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::messages::Message;
use super::{InvalidInput, Rules, ValidatesRequest, Validation, ValidationError, typed};
use crate::error::{Error, Result};
use crate::http::Request;
use crate::http::upload::Files;

impl Request {
    /// An input value, deserialized into a type, such as a date, an enum, a float, or a list.
    /// It's `None` when the input is missing, `null`, or an empty string.
    ///
    /// ```no_run
    /// # async fn search(request: laravel::http::Request) -> laravel::Result<()> {
    /// #[derive(serde::Deserialize)]
    /// #[serde(rename_all = "snake_case")]
    /// enum Status { Active, Archived }
    ///
    /// let status: Option<Status> = request.get("status")?;
    /// let price: f64 = request.get("max_price")?.unwrap_or(100.0);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// Forms and query strings send every value as text, so numbers and
    /// booleans are read from it: `?max_price=9.99` is an `f64`. Numbers must fit the requested
    /// type, and floats must be finite.
    ///
    /// # Errors
    ///
    /// Fails with a `422` naming the field when the value doesn't fit the type, as
    /// [`parse`](Self::parse) does.
    pub fn get<T: DeserializeOwned>(&self, path: &str) -> Result<Option<T>> {
        let Some(value) = self
            .input(path)
            .filter(|value| !value.is_null() && value.as_str() != Some(""))
        else {
            return Ok(None);
        };

        let path: Vec<String> = path.split('.').map(str::to_owned).collect();
        typed::deserialize(value, &path)
            .map(Some)
            .map_err(|invalid| Error::new(StatusCode::UNPROCESSABLE_ENTITY, invalid))
    }

    /// The body as JSON, deserialized into a type, whatever its shape: an
    /// object, a list such as a batch of items, or a single value. Input
    /// only holds objects, so this is how a handler reads the others.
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
    /// Fails with a `400` when the body isn't JSON or is a multipart form, and with a `422`
    /// naming the field when it doesn't fit the type, as [`parse`](Self::parse) does. Fails with
    /// a `500` in middleware that hasn't read the body with [`load_input`](Self::load_input).
    pub fn json<T: DeserializeOwned>(&self) -> Result<T> {
        typed::deserialize(&self.json_body()?, &[])
            .map_err(|invalid| Error::new(StatusCode::UNPROCESSABLE_ENTITY, invalid))
    }

    /// Decode and validate input with the rules declared on `T`.
    ///
    /// First, `T`'s [`authorize`](ValidatesRequest::authorize) runs. Then validation
    /// uses the rules that `T`'s [`rules`](ValidatesRequest::rules) returns. Both rule
    /// and decoding errors are collected, even when another field prevents the type from being
    /// constructed.
    ///
    /// # Errors
    ///
    /// Fails with [`ValidationError::Invalid`](ValidationError::Invalid) when
    /// fields don't pass. As a response, it's a `422` for JSON and API requests, and for browser
    /// requests with a session, a redirect back with the errors and old input, without passwords.
    /// Fails with [`ValidationError::Failed`](ValidationError::Failed) holding
    /// a `403` when `authorize` returns `false`, or the error of `authorize`, `rules`, or an async
    /// rule that couldn't run. Match `Invalid` to render the form yourself, or use `?` for the
    /// standard responses.
    ///
    /// ```no_run
    /// # async fn store(request: laravel::http::Request) -> laravel::Result<()> {
    /// #[derive(serde::Deserialize, laravel::validation::Validate)]
    /// #[validate(anyone)]
    /// struct Input { #[validate(bail, required)] name: String }
    /// let input: Input = request.validate().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn validate<T: DeserializeOwned + ValidatesRequest>(
        &self,
    ) -> impl std::future::Future<Output = Result<T, ValidationError>> + Send + '_ {
        self.validate_with(|rules| rules)
    }

    /// Decode and validate input with the rules declared on `T`, plus rules the handler adds, for
    /// a rule that needs a value only the handler has. The closure receives `T`'s rules and
    /// returns them. Added rules run after the field's declared rules.
    ///
    /// # Errors
    ///
    /// Fails as [`validate`](Self::validate) does, with the same responses.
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
        let input = self.all();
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
            let validation = rules
                .validate_input(input, Some(self))
                .await
                .map_err(ValidationError::Failed)?;
            let decoded = std::cell::Cell::new(None);
            decode_validated(
                self.uploads(),
                input,
                &rules,
                validation,
                T::lenient(),
                &|input, message| {
                    decoded.set(Some(typed::deserialize_input_with::<T>(input, message)?));
                    Ok(())
                },
            )
            .map_err(|errors| ValidationError::Invalid(errors.for_form(T::form())))?;

            Ok(decoded
                .into_inner()
                .unwrap_or_else(|| unreachable!("input that decodes sets the decoded value")))
        }
    }

    /// Deserialize all input into a type. Forms send every value as text,
    /// so numbers and booleans are read from it: `age=42` is a `u32`, and a
    /// checkbox's `on` is `true`.
    ///
    /// Nested fields such as `address[city]` or `items[0][sku]` deserialize into nested structs
    /// and lists. A list holds its entries in index order, even when the form sends `items[1]`
    /// before `items[0]`. A `null` field counts as missing unless its type is an `Option`.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidInput`](InvalidInput), a `422 Unprocessable
    /// Content`, naming each field that doesn't match the type: a missing
    /// `email` is "The email field is required." The error names at most 1,000 fields. In input
    /// of more than about a thousand values, it names only the first missing fields.
    pub fn parse<T: DeserializeOwned>(&self) -> Result<T> {
        typed::deserialize_input(self.all()).map_err(|invalid| Error::new(StatusCode::UNPROCESSABLE_ENTITY, invalid))
    }
}

/// The message for a value at a path that doesn't decode.
type DecodingMessage<'a> = dyn Fn(&[String], &Message) -> String + 'a;

/// Decodes input into a value that the caller keeps, given the message for a value that doesn't decode.
type Decode<'a> = dyn Fn(&Map<String, Value>, &DecodingMessage<'_>) -> Result<(), InvalidInput> + 'a;

/// Decode validated `input` with `decode`, which takes the input and the message for a value that
/// doesn't decode. A lenient decode leaves out each field that failed. It names no type to decode
/// into, so it compiles once for every validated type.
fn decode_validated(
    files: &Files,
    input: &Map<String, Value>,
    rules: &Rules,
    validation: Validation,
    lenient: bool,
    decode: &Decode<'_>,
) -> Result<(), InvalidInput> {
    files.decode(input, |input| {
        let decode =
            |input: &Map<String, Value>| decode(input, &|path, message| validation.decoding_message(path, message));
        if lenient {
            validation.without_failed_fields(rules, input, decode)
        } else {
            let decoded = decode(input);
            validation.finish(decoded)
        }
    })
}
