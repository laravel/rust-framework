//! Typed request validation and rules for submitted input.
//!
//! ```no_run
//! use laravel::validation::{Valid, Validate};
//! use serde::Deserialize;
//!
//! #[derive(Deserialize, Validate)]
//! struct NewUser {
//!     #[validate(required, max_length = 100, label = "display name",
//!         messages(required = "Please enter your :attribute."))]
//!     name: String,
//!     #[validate(required, email)]
//!     email: String,
//!     #[validate(url("https"))]
//!     website: Option<String>,
//!     #[validate(between(0.0, 5.0))]
//!     rating: Option<f64>,
//! }
//!
//! async fn store(Valid(user): Valid<NewUser>) -> String {
//!     format!("Hello, {}", user.name)
//! }
//! ```

use std::future::Future;

use axum::body::Body;
use axum::extract::FromRequest;

use indexmap::IndexMap;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::http::Request;

mod invalid_input;
pub use invalid_input::InvalidInput;

mod validation_error;
pub use validation_error::ValidationError;

mod addresses;
mod dates;
pub(crate) mod messages;
mod numeric;
pub use numeric::Number;
mod presence;
mod rules;
mod text;
use messages::{Message, Presentation};
pub use rules::{CustomRule, Rule};

mod rule_error;
pub use rule_error::RuleError;

/// Declare rules on a named input struct. `String` fields enforce string
/// input; `Option` fields are nullable. Supports serde field names and aliases,
/// custom rule expressions, and bare `#[validate]` for child types' rules.
/// The bare attribute uses `nested` for objects and `each` for `Vec` entries.
///
/// ```
/// use laravel::validation::Validate;
///
/// #[derive(Validate)]
/// struct Address {
///     #[validate(required)]
///     city: String,
/// }
///
/// #[derive(Validate)]
/// struct Profile {
///     #[validate]
///     #[validate(required)]
///     address: Option<Address>,
///     #[validate]
///     previous_addresses: Vec<Address>,
/// }
/// ```
///
/// Child types must implement `Validate`:
///
/// ```compile_fail
/// #[derive(laravel::validation::Validate)]
/// struct Profile {
///     #[validate]
///     address: Address,
/// }
/// struct Address {
///     city: String,
/// }
/// ```
pub use laravel_omega_macros::Validate;

/// The rules a request input type declares, evaluated before decoding it.
///
/// Implement this directly for dynamic rules or field paths, or derive it.
/// The rules inspect submitted values, never deserializer placeholders.
#[diagnostic::on_unimplemented(
    message = "`{Self}` doesn't declare validation rules",
    label = "`{Self}` doesn't implement `Validate`",
    note = "derive it with `#[derive(Deserialize, Validate)]`; scalar fields and lists use rules such as `#[validate(required)]` or `#[validate(each(required))]` instead of a bare `#[validate]`"
)]
pub trait Validate {
    /// The input's rules, in declaration order.
    fn rules() -> Rules;
}

impl<T: Validate> Validate for Box<T> {
    fn rules() -> Rules {
        T::rules()
    }
}

/// A submitted field passed to a validation rule.
///
/// List entries use their original input keys, such as `users.2.name`.
/// `input` contains the complete normalized request input for cross-field rules.
#[derive(Debug, Clone, Copy)]
pub struct Field<'a> {
    /// The submitted field's dotted path.
    pub name: &'a str,
    /// The original value, or `None` for an absent field.
    pub value: Option<&'a Value>,
    /// The complete input, including fields outside the current list entry.
    pub input: &'a Map<String, Value>,
    /// The dotted path of the object declaring the rule, empty at the root.
    pub scope: &'a str,
    rules: &'a Rules,
    presentation: &'a Presentation,
}

impl<'a> Field<'a> {
    /// The friendly label, or the submitted path with underscores replaced by spaces.
    pub fn label(&self) -> String {
        self.presentation
            .label
            .clone()
            .unwrap_or_else(|| self.name.replace('_', " "))
    }

    fn other_label(&self, name: &str) -> String {
        self.rules
            .label_for(name)
            .unwrap_or_else(|| self.qualify(name).replace('_', " "))
    }

    fn message(&self, message: &Message) -> String {
        message.render(self.name, self.presentation)
    }

    /// Read another submitted field relative to the object declaring this rule.
    /// References inside a list item stay within that item; dots address nested fields.
    /// Declared fields also resolve their serde aliases, with the primary name winning.
    pub fn get(&self, name: &str) -> Option<&'a Value> {
        let (head, tail) = name
            .split_once('.')
            .map_or((name, None), |(head, tail)| (head, Some(tail)));
        if let Some(definition) = self.rules.0.get(name) {
            return std::iter::once(name)
                .chain(definition.aliases.iter().map(String::as_str))
                .find_map(|name| crate::http::input::get(self.input, &self.qualify(name)));
        }
        if let Some(definition) = self.rules.0.get(head) {
            let selected = std::iter::once(head)
                .chain(definition.aliases.iter().map(String::as_str))
                .find(|name| crate::http::input::get(self.input, &self.qualify(name)).is_some())?;
            let name = tail.map_or_else(|| selected.to_owned(), |tail| format!("{selected}.{tail}"));
            return crate::http::input::get(self.input, &self.qualify(&name));
        }
        crate::http::input::get(self.input, &self.qualify(name))
    }

    fn qualify(&self, name: &str) -> String {
        if self.scope.is_empty() {
            name.to_owned()
        } else {
            format!("{}.{}", self.scope, name)
        }
    }
}

/// A rule supplied by an application or package.
///
/// Ordinary rules skip missing values and blank strings, and skip null on
/// nullable fields. An implicit rule runs even on these empty values.
///
/// ```
/// use laravel::validation::{Field, RuleError, ValidationRule};
///
/// struct Slug;
/// impl ValidationRule for Slug {
///     async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
///         match field.value.and_then(|value| value.as_str()) {
///             Some(value) if value.chars().all(|c| c.is_ascii_lowercase() || c == '-') => Ok(()),
///             _ => Err(RuleError::invalid(format!("The {} field must be a slug.", field.label()))),
///         }
///     }
/// }
///
/// #[derive(serde::Deserialize, laravel::validation::Validate)]
/// struct Article {
///     #[validate(required, Slug)]
///     slug: String,
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a validation rule",
    label = "`{Self}` doesn't implement `ValidationRule`",
    note = "custom rules implement `laravel::validation::ValidationRule`"
)]
pub trait ValidationRule: Send + Sync {
    /// Check a submitted value.
    ///
    /// # Errors
    ///
    /// Return [`RuleError::invalid`] for a field message. Other errors can use
    /// `?` and abort validation through the normal exception handler.
    fn validate(&self, field: &Field<'_>) -> impl Future<Output = Result<(), RuleError>> + Send;

    /// Whether the rule runs on missing, blank, and nullable null values.
    fn implicit(&self) -> bool {
        false
    }
}

#[derive(Debug)]
enum Each {
    Typed(fn() -> Rules),
    Values(Vec<Rule>),
}

#[derive(Debug, Default)]
struct Definition {
    rules: Vec<Rule>,
    nullable: bool,
    aliases: Vec<String>,
    each: Option<Each>,
    nested: Option<fn() -> Rules>,
    nullable_items: bool,
    presentation: Presentation,
    item_presentation: Presentation,
}

/// Rules by input field, using dotted paths for nested fields and array items.
///
/// ```
/// # async fn example() {
/// use laravel::validation::{Rule, Rules};
/// use serde_json::json;
///
/// let rules = Rules::new().field("name", [Rule::Required, Rule::String, Rule::MaxLength(100)]);
/// let input = json!({ "name": "Taylor" });
/// assert!(rules.validate(input.as_object().unwrap()).await.is_ok());
/// # }
/// ```
#[derive(Debug, Default)]
pub struct Rules(IndexMap<String, Definition>);

// Retain selected presentations so decoding failures and replays do not rebuild child rules...
#[derive(Default)]
pub(crate) struct Validation {
    pub errors: InvalidInput,
    pub stopped: Vec<String>,
    presentations: IndexMap<String, Presentation>,
    submitted_paths: IndexMap<String, String>,
}

impl Validation {
    fn remember_presentation(&mut self, path: &str, presentation: &Presentation) {
        if presentation.label.is_some() || !presentation.messages.is_empty() {
            self.presentations.insert(path.to_owned(), presentation.clone());
        }
    }

    pub(crate) fn decoding_message(&self, path: &[String], message: &Message) -> String {
        let path = if path.is_empty() {
            "input".to_owned()
        } else {
            self.submitted_path(&path.join("."))
        };
        message.render(&path, self.presentations.get(&path).unwrap_or(&Presentation::default()))
    }

    // Serde can name the declared field when rejecting a recovery placeholder for an alias...
    pub(crate) fn submitted_path(&self, path: &str) -> String {
        let mut submitted = String::new();
        for segment in path.split('.') {
            if !submitted.is_empty() {
                submitted.push('.');
            }
            submitted.push_str(segment);
            if let Some(alias) = self.submitted_paths.get(&submitted) {
                submitted.clone_from(alias);
            }
        }
        submitted
    }
}

impl Rules {
    /// No rules yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append rules for a field, preserving their order.
    #[must_use]
    pub fn field(mut self, name: impl Into<String>, rules: impl IntoIterator<Item = Rule>) -> Self {
        self.0.entry(name.into()).or_default().rules.extend(rules);
        self
    }

    /// Use a friendly name in messages while preserving the submitted error key.
    ///
    /// ```
    /// # async fn example() {
    /// use laravel::validation::{Rule, Rules, ValidationError};
    /// use serde_json::json;
    /// let rules = Rules::new().field("email", [Rule::Required])
    ///     .label("email", "email address")
    ///     .message("email", "required", "Please enter your :attribute.");
    /// let Err(ValidationError::Invalid(errors)) = rules.validate(json!({}).as_object().unwrap()).await else {
    ///     unreachable!();
    /// };
    /// assert_eq!(errors.errors()["email"], ["Please enter your email address."]);
    /// # }
    /// ```
    #[must_use]
    pub fn label(mut self, name: impl Into<String>, label: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().presentation.label = Some(label.into());
        self
    }

    /// Override a built-in rule or decoding message for one field.
    /// Placeholders include `:attribute`, `:min`, `:max`, `:other`, and `:values`.
    #[must_use]
    pub fn message(mut self, name: impl Into<String>, rule: impl Into<String>, message: impl Into<String>) -> Self {
        self.0
            .entry(name.into())
            .or_default()
            .presentation
            .messages
            .insert(rule.into(), message.into());
        self
    }

    /// Use a friendly name for each list entry, independently of the collection label.
    #[must_use]
    pub fn item_label(mut self, name: impl Into<String>, label: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().item_presentation.label = Some(label.into());
        self
    }

    /// Override a built-in message for each list entry. `:index` is zero based;
    /// `:position` is one based. Both use the first numeric segment of the input path.
    ///
    /// ```
    /// # async fn example() {
    /// use laravel::validation::{Rule, Rules, ValidationError};
    /// use serde_json::json;
    /// let rules = Rules::new().each_value("tags", [Rule::Required])
    ///     .item_label("tags", "tag")
    ///     .item_message("tags", "required", "Tag #:position cannot be blank.");
    /// let Err(ValidationError::Invalid(errors)) = rules.validate(json!({"tags": [""]}).as_object().unwrap()).await else {
    ///     unreachable!();
    /// };
    /// assert_eq!(errors.errors()["tags.0"], ["Tag #1 cannot be blank."]);
    /// # }
    /// ```
    #[must_use]
    pub fn item_message(
        mut self,
        name: impl Into<String>,
        rule: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        self.0
            .entry(name.into())
            .or_default()
            .item_presentation
            .messages
            .insert(rule.into(), message.into());
        self
    }

    // Resolve presentation lazily, including submitted aliases and sparse list keys...
    fn label_for(&self, path: &str) -> Option<String> {
        for (name, definition) in &self.0 {
            for name in std::iter::once(name).chain(definition.aliases.iter()) {
                if path == name {
                    return definition.presentation.label.clone();
                }
                let Some(rest) = path.strip_prefix(name).and_then(|rest| rest.strip_prefix('.')) else {
                    continue;
                };
                if let Some(nested) = definition.nested {
                    return nested().label_for(rest);
                }
                if let Some(each) = &definition.each {
                    let (index, child) = rest
                        .split_once('.')
                        .map_or((rest, None), |(index, child)| (index, Some(child)));
                    if index.parse::<usize>().is_err() {
                        continue;
                    }
                    return match (each, child) {
                        (_, None) => definition.item_presentation.label.clone(),
                        (Each::Typed(rules), Some(child)) => rules().label_for(child),
                        _ => None,
                    };
                }
            }
        }
        None
    }

    /// Allow null for a field, skipping its non-implicit rules for null input.
    #[must_use]
    pub fn nullable(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().nullable = true;
        self
    }

    /// Accept another input name, as with serde's `alias`. The primary name wins.
    #[must_use]
    pub fn alias(mut self, name: impl Into<String>, alias: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().aliases.push(alias.into());
        self
    }

    /// Validate a submitted object with its type's rules, building them lazily.
    ///
    /// Missing objects are left to decoding or a parent `required` rule.
    /// Nullable objects skip their children when null.
    ///
    /// ```
    /// # async fn example() {
    /// use laravel::validation::{Rules, Validate, ValidationError};
    /// use serde_json::json;
    /// #[derive(Validate)]
    /// struct Address { #[validate(required)] city: String }
    /// let rules = Rules::new().nested::<Address>("address");
    /// let input = json!({"address": {}});
    /// let Err(ValidationError::Invalid(errors)) = rules.validate(input.as_object().unwrap()).await else {
    ///     unreachable!();
    /// };
    /// assert!(errors.errors().contains_key("address.city"));
    /// # }
    /// ```
    #[must_use]
    pub fn nested<T: Validate>(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().nested = Some(T::rules);
        self
    }

    /// Validate every object in a list with the item type's rules.
    ///
    /// Item rules are built lazily, allowing recursive input types.
    ///
    /// ```
    /// # async fn example() {
    /// use laravel::validation::{Rules, Validate, ValidationError};
    /// use serde_json::json;
    /// #[derive(Validate)]
    /// struct Item {
    ///     #[validate(required, max_length = 2)]
    ///     name: String,
    /// }
    /// let rules = Rules::new().each::<Item>("items");
    /// let input = json!({"items": [{"name": "long"}]});
    /// let Err(ValidationError::Invalid(errors)) = rules.validate(input.as_object().unwrap()).await else {
    ///     unreachable!();
    /// };
    /// assert!(errors.errors().contains_key("items.0.name"));
    /// # }
    /// ```
    #[must_use]
    pub fn each<T: Validate>(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().each = Some(Each::Typed(T::rules));
        self
    }

    /// Apply rules to every value in a list, in declaration order.
    ///
    /// ```
    /// # async fn example() {
    /// use laravel::validation::{Rule, Rules, ValidationError};
    /// use serde_json::json;
    /// let rules = Rules::new().each_value("tags", [Rule::Required, Rule::String, Rule::MaxLength(20)]);
    /// let input = json!({"tags": ["rust", ""]});
    /// let Err(ValidationError::Invalid(errors)) = rules.validate(input.as_object().unwrap()).await else {
    ///     unreachable!();
    /// };
    /// assert!(errors.errors().contains_key("tags.1"));
    /// # }
    /// ```
    #[must_use]
    pub fn each_value(mut self, name: impl Into<String>, rules: impl IntoIterator<Item = Rule>) -> Self {
        self.0.entry(name.into()).or_default().each = Some(Each::Values(rules.into_iter().collect()));
        self
    }

    /// Allow null list entries, skipping their non-implicit rules.
    #[must_use]
    pub fn nullable_items(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().nullable_items = true;
        self
    }

    /// Validate normalized input, collecting errors across fields and entries.
    ///
    /// Missing fields and blank strings skip non-implicit rules.
    /// Present null values require `nullable` to skip them.
    /// A failing built-in required rule stops the remaining validation of that field.
    /// [`Rule::Bail`] stops on any rule failure for that field, including children.
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError::Invalid`] for failed fields, and
    /// [`ValidationError::Failed`] when a custom rule's check fails, which aborts
    /// validation. Unlike [`Request::validate`], field errors don't capture old
    /// input for a form redirect.
    pub async fn validate(&self, input: &Map<String, Value>) -> Result<(), ValidationError> {
        let errors = self
            .validate_input(input)
            .await
            .map_err(ValidationError::Failed)?
            .errors;
        if errors.is_empty() {
            Ok(())
        } else {
            Err(ValidationError::Invalid(errors))
        }
    }

    // Failed requirements and bail tell the decoder merge which child errors to suppress...
    pub(crate) async fn validate_input(&self, input: &Map<String, Value>) -> crate::Result<Validation> {
        let mut validation = Validation::default();
        self.validate_object(input, "", input, &mut validation).await?;
        Ok(validation)
    }

    async fn validate_object(
        &self,
        object: &Map<String, Value>,
        prefix: &str,
        input: &Map<String, Value>,
        validation: &mut Validation,
    ) -> crate::Result<()> {
        for (declared_name, definition) in &self.0 {
            let (name, value) = std::iter::once(declared_name)
                .chain(definition.aliases.iter())
                .find_map(|name| crate::http::input::get(object, name).map(|value| (name, Some(value))))
                .unwrap_or((declared_name, None));
            let path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}.{name}")
            };
            if name != declared_name {
                let declared_path = if prefix.is_empty() {
                    declared_name.clone()
                } else {
                    format!("{prefix}.{declared_name}")
                };
                validation.submitted_paths.insert(declared_path, path.clone());
            }
            validation.remember_presentation(&path, &definition.presentation);

            let field = Field {
                name: &path,
                value,
                input,
                scope: prefix,
                rules: self,
                presentation: &definition.presentation,
            };
            if !validate_rules(&definition.rules, definition.nullable, &field, validation).await? {
                continue;
            }
            let Some(value) = value else { continue };
            if value.is_null() && definition.nullable {
                continue;
            }

            if let Some(rules) = definition.nested {
                match value {
                    Value::Object(object) => {
                        Box::pin(rules().validate_object(object, &path, input, validation)).await?
                    }
                    _ => add_error(&mut validation.errors, &path, field.message(&shape_message(value))),
                }
            }

            let Some(each) = &definition.each else { continue };
            let entries: Vec<(String, &Value)> = match value {
                Value::Array(items) => items
                    .iter()
                    .enumerate()
                    .map(|(i, value)| (i.to_string(), value))
                    .collect(),
                Value::Object(items) if items.keys().all(|key| key.parse::<usize>().is_ok()) => {
                    items.iter().map(|(key, value)| (key.clone(), value)).collect()
                }
                _ => {
                    add_error(&mut validation.errors, &path, field.message(&shape_message(value)));
                    continue;
                }
            };
            // Build once per submitted list, not while declaring a recursive schema...
            let rules = match each {
                Each::Typed(rules) if !entries.is_empty() => Some(rules()),
                _ => None,
            };
            for (key, value) in entries {
                let path = format!("{path}.{key}");
                validation.remember_presentation(&path, &definition.item_presentation);

                if matches!(each, Each::Typed(_)) && value.is_null() && definition.nullable_items {
                    continue;
                }
                match each {
                    Each::Typed(_) => match value {
                        Value::Object(object) => {
                            Box::pin(
                                rules
                                    .as_ref()
                                    .expect("nonempty list")
                                    .validate_object(object, &path, input, validation),
                            )
                            .await?
                        }
                        _ => add_error(
                            &mut validation.errors,
                            &path,
                            shape_message(value).render(&path, &definition.item_presentation),
                        ),
                    },
                    Each::Values(rules) => {
                        validate_rules(
                            rules,
                            definition.nullable_items,
                            &Field {
                                name: &path,
                                value: Some(value),
                                input,
                                scope: prefix,
                                rules: self,
                                presentation: &definition.item_presentation,
                            },
                            validation,
                        )
                        .await?;
                    }
                }
            }
        }
        Ok(())
    }
}

fn shape_message(value: &Value) -> Message {
    Message::new(if value.is_null() { "required" } else { "array" })
}

// Failed requirements and bail stop this field and its children...
async fn validate_rules(
    rules: &[Rule],
    nullable: bool,
    field: &Field<'_>,
    validation: &mut Validation,
) -> crate::Result<bool> {
    let bail = rules.iter().any(|rule| matches!(rule, Rule::Bail));
    for rule in rules {
        let implicit = rule.implicit();
        if !implicit
            && (field.value.is_none()
                || field
                    .value
                    .is_some_and(|value| (nullable && value.is_null()) || value.as_str().is_some_and(blank)))
        {
            continue;
        }
        match rule.validate(field).await {
            Ok(()) => {}
            Err(RuleError::Invalid(message)) => {
                add_error(&mut validation.errors, field.name, message);
                if bail || rule.stops_on_failure() {
                    validation.stopped.push(field.name.to_owned());
                    return Ok(false);
                }
            }
            Err(RuleError::Failed(error)) => return Err(error),
        }
    }
    Ok(true)
}

fn add_error(errors: &mut InvalidInput, path: &str, message: String) {
    if !errors
        .errors()
        .get(path)
        .is_some_and(|messages| messages.contains(&message))
    {
        errors.add(path, message);
    }
}

// Blank input uses this ASCII set rather than broader Unicode whitespace...
fn blank(value: &str) -> bool {
    value.trim_matches([' ', '\t', '\n', '\r', '\0', '\u{b}']).is_empty()
}

fn filled(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::String(value)) => !blank(value),
        Some(Value::Array(value)) => !value.is_empty(),
        Some(Value::Object(value)) => !value.is_empty(),
        Some(_) => true,
    }
}

/// Request input decoded and validated before the handler runs.
///
/// Take this as the handler's last argument because it reads the body.
/// Invalid JSON/API input returns `422`; browser forms redirect back with
/// errors and old input. For custom form rendering, use [`Request::validate`]
/// explicitly and catch its errors to return your form fragment with `422`.
#[derive(Debug)]
pub struct Valid<T>(pub T);

impl<S, T> FromRequest<S> for Valid<T>
where
    S: Send + Sync,
    T: DeserializeOwned + Validate,
{
    type Rejection = crate::Error;

    async fn from_request(request: http::Request<Body>, state: &S) -> crate::Result<Self> {
        let request = Request::from_request(request, state).await?;
        Ok(Self(request.validate().await?))
    }
}

pub(crate) fn old_input(input: &Map<String, Value>) -> Map<String, Value> {
    let mut input = input.clone();
    for name in ["password", "password_confirmation", "current_password"] {
        input.remove(name);
    }
    input
}
