//! `laravel::validation`, which the `laravel-rust` package documents.

use std::future::Future;

use axum::body::Body;
use axum::extract::FromRequest;

use indexmap::IndexMap;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::http::Request;

pub(crate) mod invalid_input;
#[doc(inline)]
pub use crate::__invalid as invalid;
pub use invalid_input::InvalidInput;

mod validation_error;
pub use validation_error::ValidationError;

mod addresses;
#[doc(hidden)]
pub use addresses::valid_email;
mod collections;
mod passwords;
pub use laravel_core::validation::Sometimes;
pub use passwords::PasswordRule;
mod dates;
mod files;
#[doc(hidden)]
pub mod messages;
mod numeric;
pub use numeric::Number;
mod presence;
mod request;
mod responses;
mod rules;
mod text;
#[doc(hidden)]
pub mod typed;
pub use messages::Message;
use messages::Presentation;
/// The [regex](https://docs.rs/regex) crate that [`Rule::regex`] uses. Use it to compile a pattern
/// yourself and pass it to `Rule::from`, or to name the error type that `Rule::regex` returns.
pub use regex;
#[doc(hidden)]
pub use rules::DatabaseRule;
pub use rules::{Rule, RuleValue};

mod rule_error;
pub use rule_error::RuleError;

#[doc(hidden)]
pub mod __private {
    //! How the derive applies a field type's own rules when the type implements `Validate`. The
    //! derive calls `(&Children::<T>::NEW).nested(..)`: method lookup tries `Children<T>` before
    //! `&Children<T>`, so `ValidatedChildren` wins when `T: Validate`, and `UnvalidatedChildren`
    //! leaves the rules unchanged for any other type...

    use std::marker::PhantomData;

    use super::{Rules, Validate};

    /// The serde crate that `#[laravel::input]` derives `Deserialize` from.
    pub use serde;

    /// A `contains(..)` argument, as JSON...
    pub fn value(value: impl Into<super::RuleValue>) -> serde_json::Value {
        value.into().into_json()
    }

    #[derive(Debug)]
    pub struct Children<T>(PhantomData<fn() -> T>);

    impl<T> Children<T> {
        pub const NEW: Self = Self(PhantomData);
    }

    pub trait ValidatedChildren {
        fn nested(&self, rules: Rules, name: &'static str) -> Rules;
        fn each(&self, rules: Rules, name: &'static str, nullable_items: bool) -> Rules;
        fn input_path(&self, path: &str) -> String;
    }

    impl<T: Validate> ValidatedChildren for Children<T> {
        fn input_path(&self, path: &str) -> String {
            T::__input_path(path)
        }

        fn nested(&self, rules: Rules, name: &'static str) -> Rules {
            rules.nested::<T>(name)
        }

        fn each(&self, rules: Rules, name: &'static str, nullable_items: bool) -> Rules {
            let rules = rules.each::<T>(name);
            if nullable_items {
                rules.nullable_items(name)
            } else {
                rules
            }
        }
    }

    pub trait UnvalidatedChildren {
        fn nested(&self, rules: Rules, name: &'static str) -> Rules;
        fn each(&self, rules: Rules, name: &'static str, nullable_items: bool) -> Rules;
        fn input_path(&self, path: &str) -> String;
    }

    impl<T> UnvalidatedChildren for &Children<T> {
        fn input_path(&self, path: &str) -> String {
            path.to_owned()
        }

        fn nested(&self, rules: Rules, _: &'static str) -> Rules {
            rules
        }

        fn each(&self, rules: Rules, _: &'static str, _: bool) -> Rules {
            rules
        }
    }
}

/// The rules an input type declares, which run on the submitted values before decoding.
///
/// Derive this trait, or implement it by hand for rules or field paths that the derive can't
/// express. Rules see the submitted values, not serde defaults. To validate a request with the
/// type, also implement [`ValidatesRequest`].
#[diagnostic::on_unimplemented(
    message = "`{Self}` doesn't declare validation rules",
    label = "`{Self}` doesn't implement `Validate`",
    note = "derive it with `#[derive(Deserialize, Validate)]`; scalar fields and lists use rules such as `#[validate(required)]` or `#[validate(each(required))]` instead of a bare `#[validate]`"
)]
pub trait Validate {
    /// Returns the input's rules, in declaration order. A parent type applies these rules to its
    /// nested fields and list fields of this type.
    fn declared_rules() -> Rules;

    /// Returns the name of the form the input's errors belong to: `default`, unless the derive names
    /// another with `#[validate(form = "login")]`. Errors without a form name that a handler returns
    /// after validating the input, such as with [`invalid!`], belong to this form too.
    #[must_use]
    fn form() -> &'static str {
        "default"
    }

    /// Returns whether validation leaves out each top-level field that fails its rules or doesn't
    /// decode, instead of failing the request.
    ///
    /// The default is `false`. `#[validate(lenient)]` on the derived type returns `true`, and
    /// requires every field to be an `Option` or a [`Sometimes`], or to have `#[serde(default)]`.
    /// A field that's left out decodes as `None`, `Missing`, or its default. Rules that read
    /// another field, such as `required_without`, see the value the request sent, even when that
    /// field is left out. Authorization still runs and fails as usual.
    #[must_use]
    fn lenient() -> bool {
        false
    }

    /// The input path of a path of Rust field names, such as `shippingAddress.postalCode` for
    /// `shipping_address.postal_code` in a type with `#[serde(rename_all = "camelCase")]`. The derive
    /// uses it to resolve the fields its rules name. A segment it doesn't know stays as written.
    #[doc(hidden)]
    #[must_use]
    fn __input_path(path: &str) -> String {
        path.to_owned()
    }
}

impl<T: Validate> Validate for Box<T> {
    fn declared_rules() -> Rules {
        T::declared_rules()
    }

    fn form() -> &'static str {
        T::form()
    }

    fn lenient() -> bool {
        T::lenient()
    }

    fn __input_path(path: &str) -> String {
        T::__input_path(path)
    }
}

/// An input type that a request may submit: who may submit it, and the rules to validate it with.
///
/// [`Valid`], [`ValidRequest`], [`Request::validate`], and [`Request::validate_with`] require this
/// trait. The derive implements it from one of these attributes on the type:
///
/// - `#[validate(anyone)]` lets any request submit the input.
/// - `#[validate(authenticated)]` lets any logged-in user submit the input. A guest gets the same
///   response that [`Authenticate`](crate::auth::Authenticate) gives: a redirect to the login page,
///   or a `401`.
/// - `#[validate(authorize(PostPolicy::update, route("post")))]` calls a
///   [policy](crate::auth::policy) method with the records that the route parameters name.
///
/// [`authorize`](Self::authorize) runs first, and when it returns `false`, the request fails with a
/// `403`. Then [`rules`](Self::rules) receives the declared rules and returns the rules to validate
/// with.
///
/// ```no_run
/// use laravel::http::Request;
/// use laravel::validation::{Rules, Validate, ValidatesRequest};
///
/// #[derive(serde::Deserialize, Validate)]
/// struct UpdateTeam {
///     #[validate(required, max_length = 255)]
///     name: String,
/// }
///
/// impl ValidatesRequest for UpdateTeam {
///     async fn authorize(request: &Request) -> laravel::Result<bool> {
///         Ok(request.bearer_token().is_some())
///     }
///
///     async fn rules(request: &Request, rules: Rules) -> laravel::Result<Rules> {
///         let reserved = request.route("team").unwrap_or_default().to_owned();
///
///         Ok(rules.field("name", [laravel::validation::Rule::not_one_of([reserved])]))
///     }
/// }
/// ```
///
/// A handler can't validate a type that doesn't implement this trait, so no input type skips
/// `authorize` by accident:
///
/// ```compile_fail
/// use laravel::validation::{Valid, Validate};
///
/// #[derive(serde::Deserialize, Validate)]
/// struct Contact {
///     #[validate(required)]
///     message: String,
/// }
///
/// async fn store(Valid(contact): Valid<Contact>) -> String {
///     contact.message
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` doesn't say who may submit it",
    label = "`{Self}` doesn't implement `ValidatesRequest`",
    note = "implement `ValidatesRequest` for `{Self}` with `async fn authorize(request: &Request) -> laravel::Result<bool>`, or add `#[validate(authorize(PostPolicy::update))]` to check a policy, or `#[validate(authenticated)]` to let any logged-in user submit it, or `#[validate(anyone)]` to let anyone submit it"
)]
pub trait ValidatesRequest: Validate {
    /// Returns whether the request may submit this input. It runs before validation.
    ///
    /// # Errors
    ///
    /// Returns an error when the check can't run, such as when the user can't be loaded.
    fn authorize(request: &Request) -> impl Future<Output = crate::Result<bool>> + Send;

    /// Returns the rules to validate the request with, given the declared rules. The default
    /// implementation returns the declared rules unchanged.
    ///
    /// # Errors
    ///
    /// Returns an error when the rules can't be built, such as when a database lookup fails.
    fn rules(request: &Request, rules: Rules) -> impl Future<Output = crate::Result<Rules>> + Send {
        let _ = request;
        async { Ok(rules) }
    }
}

/// A submitted field passed to a validation rule.
///
/// A field inside a list uses its submitted keys in its path, such as `users.2.name`. `input` holds
/// the whole input, so a rule can compare the field with other fields.
#[derive(Debug, Clone, Copy)]
pub struct Field<'a> {
    /// The field's dotted path, such as `address.city`.
    pub name: &'a str,
    /// The submitted value, or `None` when the input doesn't have the field.
    pub value: Option<&'a Value>,
    /// The complete input, including fields outside the current list entry.
    pub input: &'a Map<String, Value>,
    /// The dotted path of the object declaring the rule, empty at the root.
    scope: &'a str,
    rules: &'a Rules,
    presentation: &'a Presentation,
    request: Option<&'a Request>,
    message_key: Option<&'a str>,
    /// Whether the rule being checked is one the field's type implies, as for a `Uuid` field.
    from_type: bool,
}

impl<'a> Field<'a> {
    /// Returns the field's label. A field without a label returns its path in words, so
    /// `lastName` and `last_name` both return `last name`. A path with a list index keeps its
    /// spelling, such as `members.0.firstName`.
    #[must_use]
    pub fn label(&self) -> String {
        self.presentation
            .label
            .clone()
            .unwrap_or_else(|| messages::display_name(self.name))
    }

    /// Returns another field's label. `name` resolves relative to the object that declares this
    /// rule, and a serde alias returns the label of the field it belongs to. Like
    /// [`label`](Self::label), a field without a label returns its full path in words.
    pub fn other_label(&self, name: &str) -> String {
        self.rules
            .label_for(name)
            .unwrap_or_else(|| messages::display_name(&self.qualify(name)))
    }

    /// Returns an error that rejects this field with a message template.
    ///
    /// The message fills in `:attribute`, `:index`, and `:position`. To fill in other
    /// placeholders, pass a [`Message`]. Unknown placeholders stay as written. When the field sets
    /// a message override for a named custom rule, the override replaces this template.
    ///
    /// ```
    /// use laravel::validation::{Field, RuleError, ValidationRule};
    ///
    /// struct Slug;
    ///
    /// impl ValidationRule for Slug {
    ///     async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
    ///         Err(field.reject("The :attribute field must be a slug."))
    ///     }
    /// }
    /// ```
    pub fn reject(&self, message: impl Into<Message>) -> RuleError {
        let overridden = self.message_key.and_then(|key| self.presentation.messages.get(key));
        RuleError::invalid(
            message
                .into()
                .render(self.name, self.presentation, overridden.map(String::as_str)),
        )
    }

    fn message(&self, message: &Message) -> String {
        if self.from_type {
            message
                .clone()
                .implied_by_type()
                .render(self.name, self.presentation, None)
        } else {
            message.render(self.name, self.presentation, None)
        }
    }

    /// Returns another field's submitted value, or `None` when it's missing.
    ///
    /// `name` resolves relative to the object that declares this rule, so inside a list entry it
    /// stays within that entry. Use dots to reach nested fields. A declared field also looks up
    /// its serde aliases, and the value under the primary name takes precedence.
    pub fn get(&self, name: &str) -> Option<&'a Value> {
        if let Some(definition) = self.rules.0.get(name) {
            return definition.names(name).find_map(|name| self.lookup(name));
        }
        if let Some((head, tail)) = name.split_once('.')
            && let Some(definition) = self.rules.0.get(head)
        {
            let selected = definition.names(head).find(|name| self.lookup(name).is_some())?;
            return self.lookup(&format!("{selected}.{tail}"));
        }
        self.lookup(name)
    }

    fn lookup(&self, name: &str) -> Option<&'a Value> {
        crate::http::input::get(self.input, &self.qualify(name))
    }

    fn qualify(&self, name: &str) -> String {
        child_path(self.scope, name)
    }

    /// Whether the request has a file under this field's name, which counts as a value.
    fn has_file(&self) -> bool {
        self.request
            .is_some_and(|request| !request.uploads().list(self.name).is_empty())
    }

    /// The request being validated, for rules that read the logged-in user or the route.
    #[doc(hidden)]
    pub fn request(&self, rule: &str) -> crate::Result<&'a Request> {
        self.request.ok_or_else(|| {
            crate::error::fail(format!(
                "the `{rule}` rule needs the request: validate with `Valid` or `request.validate()`"
            ))
        })
    }
}

/// A custom validation rule, written by an application or package.
///
/// A rule doesn't run on missing values, blank strings, or null on a nullable field, unless it's
/// [`implicit`](Self::implicit). An implicit rule runs on those values too, but it doesn't make
/// the field required or stop the field's later rules.
///
/// Validation awaits a field's rules one at a time, in declared order, inside the request's
/// application context, so a rule may resolve services with [`resolve`](crate::resolve).
/// [`Rule::custom`] takes a `'static` rule, so the rule owns its configuration.
///
/// ```
/// use laravel::validation::{Field, RuleError, ValidationRule};
///
/// struct Slug;
///
/// impl ValidationRule for Slug {
///     async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
///         match field.value.and_then(|value| value.as_str()) {
///             Some(value) if value.chars().all(|c| c.is_ascii_lowercase() || c == '-') => Ok(()),
///             _ => Err(field.reject("The :attribute field must be a slug.")),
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
    /// Checks the submitted field.
    ///
    /// # Errors
    ///
    /// Return [`Field::reject`] to reject the field with a message template, or
    /// [`RuleError::invalid`] to reject it with literal text. Any other error, propagated with `?`,
    /// stops validation and reaches the error handler.
    fn validate(&self, field: &Field<'_>) -> impl Future<Output = Result<(), RuleError>> + Send;

    /// Returns whether the rule also runs on missing values, blank strings, and null on nullable
    /// fields. The default implementation returns `false`.
    fn implicit(&self) -> bool {
        false
    }
}

#[derive(Debug)]
enum Children {
    Nested(fn() -> Rules),
    Each(Each),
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
    sometimes: bool,
    aliases: Vec<String>,
    children: Option<Children>,
    keyed: bool,
    nullable_items: bool,
    presentation: Presentation,
    item_presentation: Presentation,
}

impl Definition {
    fn names<'a>(&'a self, declared: &'a str) -> impl Iterator<Item = &'a str> {
        std::iter::once(declared).chain(self.aliases.iter().map(String::as_str))
    }

    /// The first of the declared name and its aliases that `object` has, with its value.
    fn submitted<'a, 'v>(&'a self, declared: &'a str, object: &'v Map<String, Value>) -> Option<(&'a str, &'v Value)> {
        self.names(declared)
            .find_map(|name| crate::http::input::get(object, name).map(|value| (name, value)))
    }

    fn each(&self) -> Option<&Each> {
        match &self.children {
            Some(Children::Each(each)) => Some(each),
            _ => None,
        }
    }

    fn has_item_settings(&self) -> bool {
        self.nullable_items || self.item_presentation.label.is_some() || !self.item_presentation.messages.is_empty()
    }
}

/// A set of rules keyed by input field, with dotted paths for nested fields and list items.
///
/// ```
/// # async fn example() -> laravel::Result<()> {
/// use laravel::validation::{Rule, Rules};
/// use serde_json::json;
///
/// let rules = Rules::new().field("name", [Rule::required(), Rule::string(), Rule::max_length(100)]);
/// let input = serde_json::from_value(json!({ "name": "Taylor" }))?;
///
/// assert!(rules.validate(&input).await.is_ok());
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Default)]
pub struct Rules(IndexMap<String, Definition>);

/// The rules for one field, in a form that [`Rules::field`] and [`Rules::each_value`] accept.
///
/// Pass an array, `Vec`, or iterator of [`Rule`]s, or a tuple that mixes `Rule`s with rule objects
/// such as `Unique` and `Exists`. The `M` parameter tells the two forms apart. Rust infers it, so
/// you never name it.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a list of validation rules",
    label = "expected an array, `Vec`, or tuple of rules",
    note = "write the rules as `[Rule::required(), Rule::email()]`, or as a tuple to mix rule types: `(Rule::required(), Rule::unique(..))`"
)]
pub trait IntoRules<M> {
    /// The rules, in order.
    fn into_rules(self) -> impl Iterator<Item = Rule>;
}

mod rule_list {
    #[derive(Debug)]
    pub enum List {}
    #[derive(Debug)]
    pub enum Tuple {}
}

impl<I: IntoIterator<Item = R>, R: Into<Rule>> IntoRules<(rule_list::List, R)> for I {
    fn into_rules(self) -> impl Iterator<Item = Rule> {
        self.into_iter().map(Into::into)
    }
}

macro_rules! tuple_rules {
    ($($rule:ident),+) => {
        impl<$($rule: Into<Rule>),+> IntoRules<(rule_list::Tuple, $($rule),+)> for ($($rule,)+) {
            fn into_rules(self) -> impl Iterator<Item = Rule> {
                #[expect(non_snake_case, reason = "the bindings reuse the type parameters' names")]
                let ($($rule,)+) = self;
                [$($rule.into()),+].into_iter()
            }
        }
    };
}

tuple_rules!(A, B);
tuple_rules!(A, B, C);
tuple_rules!(A, B, C, D);
tuple_rules!(A, B, C, D, E);
tuple_rules!(A, B, C, D, E, F);
tuple_rules!(A, B, C, D, E, F, G);
tuple_rules!(A, B, C, D, E, F, G, H);
tuple_rules!(A, B, C, D, E, F, G, H, I);
tuple_rules!(A, B, C, D, E, F, G, H, I, J);
tuple_rules!(A, B, C, D, E, F, G, H, I, J, K);
tuple_rules!(A, B, C, D, E, F, G, H, I, J, K, L);

impl Rules {
    /// Returns an empty set of rules.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds rules for a field, after any rules the field already has. Pass an array or `Vec` of
    /// [`Rule`]s, or a tuple to mix them with rule objects such as `Unique`, as in
    /// `(Rule::required(), Rule::unique_in::<String>("users", "email"))`.
    #[must_use]
    pub fn field<M>(mut self, name: impl Into<String>, rules: impl IntoRules<M>) -> Self {
        self.0.entry(name.into()).or_default().rules.extend(rules.into_rules());
        self
    }

    /// Sets the field's label, which messages show for `:attribute`. The errors stay keyed by the
    /// field's path.
    ///
    /// ```
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::validation::{Rule, Rules, ValidationError};
    /// use serde_json::json;
    ///
    /// let rules = Rules::new()
    ///     .field("email", [Rule::required()])
    ///     .label("email", "email address")
    ///     .message("email", "required", "Please enter your :attribute.");
    ///
    /// let input = serde_json::from_value(json!({}))?;
    ///
    /// let Err(ValidationError::Invalid(errors)) = rules.validate(&input).await else {
    ///     unreachable!();
    /// };
    ///
    /// assert_eq!(errors.errors()["email"], ["Please enter your email address."]);
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn label(mut self, name: impl Into<String>, label: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().presentation.label = Some(label.into());
        self
    }

    /// Overrides the message of a built-in rule, a decoding error, or a named custom rule for one
    /// field. `rule` is the rule's name, such as `required` or `max_length`. The available
    /// placeholders include `:attribute`, `:min`, `:max`, `:other`, and `:values`.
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

    /// Sets the label that messages show for each entry of a list field. The list itself keeps its
    /// own [`label`](Self::label).
    #[must_use]
    pub fn item_label(mut self, name: impl Into<String>, label: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().item_presentation.label = Some(label.into());
        self
    }

    /// Overrides the message of a built-in rule or a named custom rule for each entry of a list
    /// field. `:index` is the entry's zero-based index, and `:position` is its one-based position.
    /// Both come from the first numeric segment of the input path.
    ///
    /// ```
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::validation::{Rule, Rules, ValidationError};
    /// use serde_json::json;
    ///
    /// let rules = Rules::new()
    ///     .each_value("tags", [Rule::required()])
    ///     .item_label("tags", "tag")
    ///     .item_message("tags", "required", "Tag #:position cannot be blank.");
    ///
    /// let input = serde_json::from_value(json!({ "tags": [""] }))?;
    ///
    /// let Err(ValidationError::Invalid(errors)) = rules.validate(&input).await else {
    ///     unreachable!();
    /// };
    ///
    /// assert_eq!(errors.errors()["tags.0"], ["Tag #1 cannot be blank."]);
    /// # Ok(())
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

    /// Allows null for a field. When the field is null, its non-implicit rules don't run.
    #[must_use]
    pub fn nullable(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().nullable = true;
        self
    }

    /// Checks a field only when the input has it. When the field is missing, none of its rules run,
    /// including `required`. The derive calls this for a [`Sometimes`] field.
    #[must_use]
    pub fn sometimes(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().sometimes = true;
        self
    }

    /// Accepts another input name for a field, like serde's `alias`. When the input has both
    /// names, the primary name's value is used.
    #[must_use]
    pub fn alias(mut self, name: impl Into<String>, alias: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().aliases.push(alias.into());
        self
    }

    /// Validates a submitted object with the rules of its type, `T`. The rules are built when
    /// validation first needs them. This replaces the field's [`each`](Self::each) or
    /// [`each_value`](Self::each_value) rules.
    ///
    /// The nested rules don't check whether the object is present. Decoding or a `required` rule
    /// on the field reports a missing object. When a nullable object is null, its fields' rules
    /// don't run.
    ///
    /// ```
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::validation::{Rules, Validate, ValidationError};
    /// use serde_json::json;
    ///
    /// #[derive(Validate)]
    /// struct Address {
    ///     #[validate(required)]
    ///     city: String,
    /// }
    ///
    /// let rules = Rules::new().nested::<Address>("address");
    /// let input = serde_json::from_value(json!({ "address": {} }))?;
    ///
    /// let Err(ValidationError::Invalid(errors)) = rules.validate(&input).await else {
    ///     unreachable!();
    /// };
    ///
    /// assert!(errors.errors().contains_key("address.city"));
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn nested<T: Validate>(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().children = Some(Children::Nested(T::declared_rules));
        self
    }

    /// Validates every object in a list with the rules of the item type, `T`. This replaces the
    /// field's [`nested`](Self::nested) or [`each_value`](Self::each_value) rules.
    ///
    /// The item rules are built when validation first needs them, so an input type may contain a
    /// list of itself.
    ///
    /// ```
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::validation::{Rules, Validate, ValidationError};
    /// use serde_json::json;
    ///
    /// #[derive(Validate)]
    /// struct LineItem {
    ///     #[validate(required, max_length = 20)]
    ///     sku: String,
    /// }
    ///
    /// let rules = Rules::new().each::<LineItem>("items");
    /// let input = serde_json::from_value(json!({ "items": [{ "sku": "" }] }))?;
    ///
    /// let Err(ValidationError::Invalid(errors)) = rules.validate(&input).await else {
    ///     unreachable!();
    /// };
    ///
    /// assert!(errors.errors().contains_key("items.0.sku"));
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn each<T: Validate>(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().children = Some(Children::Each(Each::Typed(T::declared_rules)));
        self
    }

    /// Applies rules to every value in a list, in declaration order. This replaces the field's
    /// [`nested`](Self::nested) or [`each`](Self::each) rules.
    ///
    /// ```
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::validation::{Rule, Rules, ValidationError};
    /// use serde_json::json;
    ///
    /// let rules = Rules::new().each_value("tags", [Rule::required(), Rule::string(), Rule::max_length(20)]);
    /// let input = serde_json::from_value(json!({ "tags": ["rust", ""] }))?;
    ///
    /// let Err(ValidationError::Invalid(errors)) = rules.validate(&input).await else {
    ///     unreachable!();
    /// };
    ///
    /// assert!(errors.errors().contains_key("tags.1"));
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn each_value<M>(mut self, name: impl Into<String>, rules: impl IntoRules<M>) -> Self {
        self.0.entry(name.into()).or_default().children =
            Some(Children::Each(Each::Values(rules.into_rules().collect())));
        self
    }

    /// Treats the field as a map, so its [`each`](Self::each) and [`each_value`](Self::each_value)
    /// rules check the value under every key, such as `labels.home`, not only list indexes.
    #[must_use]
    pub fn keyed(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().keyed = true;
        self
    }

    /// Allows null entries in a list field. For a null entry, the entry's non-implicit rules don't
    /// run.
    #[must_use]
    pub fn nullable_items(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().nullable_items = true;
        self
    }

    /// Validates input without a request, collecting the errors of every field and list entry.
    ///
    /// Non-implicit rules don't run on missing fields or blank strings. They run on a submitted
    /// null unless the field is [`nullable`](Self::nullable). When a built-in presence rule such as
    /// `required` fails, the field's remaining rules don't run. With [`Rule::bail`], any failed
    /// rule stops the field's remaining rules, including the rules of its children.
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError::Invalid`] when fields fail. Returns [`ValidationError::Failed`]
    /// when a custom rule's check can't run, which stops validation. It also returns `Failed` when
    /// a field has list entry settings, such as [`item_label`](Self::item_label) or
    /// [`nullable_items`](Self::nullable_items), without [`each`](Self::each) or
    /// [`each_value`](Self::each_value).
    ///
    /// Without a request, the errors don't carry old input for a form redirect, as the errors from
    /// [`Request::validate`] do. Rules that read the request, such as `current_password`, return a
    /// [`ValidationError::Failed`] with a `500`.
    pub async fn validate(&self, input: &Map<String, Value>) -> Result<(), ValidationError> {
        self.validate_input(input, None)
            .await
            .map_err(ValidationError::Failed)?
            .finish(Ok(()))
            .map_err(ValidationError::Invalid)
    }

    pub(crate) async fn validate_input(
        &self,
        input: &Map<String, Value>,
        request: Option<&Request>,
    ) -> crate::Result<Validation> {
        let mut validation = Validation::default();
        self.validate_object(input, "", input, request, &mut validation).await?;
        Ok(validation)
    }

    async fn validate_object(
        &self,
        object: &Map<String, Value>,
        prefix: &str,
        input: &Map<String, Value>,
        request: Option<&Request>,
        validation: &mut Validation,
    ) -> crate::Result<()> {
        for (declared_name, definition) in &self.0 {
            if validation.errors.is_full() {
                return Ok(());
            }
            if definition.has_item_settings() && definition.each().is_none() {
                return Err(crate::error::fail(format!(
                    "the `{declared_name}` field has list entry settings but no `each` or `each_value` rules"
                )));
            }

            let (name, value) = definition
                .submitted(declared_name, object)
                .map_or((declared_name.as_str(), None), |(name, value)| (name, Some(value)));
            let path = child_path(prefix, name);
            if name != declared_name {
                validation
                    .submitted_paths
                    .insert(child_path(prefix, declared_name), path.clone());
            }
            validation.remember_presentation(&path, &definition.presentation);

            let field = Field {
                name: &path,
                value,
                input,
                scope: prefix,
                rules: self,
                presentation: &definition.presentation,
                request,
                message_key: None,
                from_type: false,
            };
            if value.is_none() && definition.sometimes {
                continue;
            }
            if !validate_rules(&definition.rules, definition.nullable, &field, validation).await? {
                continue;
            }
            let Some(value) = value else { continue };
            if value.is_null() && definition.nullable {
                continue;
            }

            let each = match &definition.children {
                None => continue,
                Some(Children::Nested(rules)) => {
                    match value {
                        Value::Object(object) => {
                            Box::pin(rules().validate_object(object, &path, input, request, validation)).await?;
                        }
                        _ => add_error(&mut validation.errors, &path, field.message(&shape_message(value))),
                    }
                    continue;
                }
                Some(Children::Each(each)) => each,
            };
            let Some(entries) = entries(value, definition.keyed) else {
                add_error(&mut validation.errors, &path, field.message(&shape_message(value)));
                continue;
            };
            match each {
                Each::Typed(rules) => {
                    let rules = rules();
                    for (key, value) in entries {
                        if validation.errors.is_full() {
                            return Ok(());
                        }
                        let path = format!("{path}.{key}");
                        validation.remember_presentation(&path, &definition.item_presentation);

                        match value {
                            Value::Null if definition.nullable_items => {}
                            Value::Object(object) => {
                                Box::pin(rules.validate_object(object, &path, input, request, validation)).await?;
                            }
                            _ => add_error(
                                &mut validation.errors,
                                &path,
                                shape_message(value).render(&path, &definition.item_presentation, None),
                            ),
                        }
                    }
                }
                Each::Values(rules) => {
                    for (key, value) in entries {
                        if validation.errors.is_full() {
                            return Ok(());
                        }
                        let path = format!("{path}.{key}");
                        validation.remember_presentation(&path, &definition.item_presentation);

                        let item = Field {
                            name: &path,
                            value: Some(value),
                            input,
                            scope: prefix,
                            rules: self,
                            presentation: &definition.item_presentation,
                            request,
                            message_key: None,
                            from_type: false,
                        };
                        validate_rules(rules, definition.nullable_items, &item, validation).await?;
                    }
                }
            }
        }
        Ok(())
    }

    /// The submitted paths of the input's [`Password`](crate::hash::Password) fields, at any depth,
    /// whether or not their rules pass.
    pub(crate) fn password_paths(&self, input: &Map<String, Value>) -> Vec<String> {
        let mut paths = Vec::new();
        self.collect_password_paths(input, "", &mut paths);
        paths
    }

    fn collect_password_paths(&self, object: &Map<String, Value>, prefix: &str, paths: &mut Vec<String>) {
        for (declared_name, definition) in &self.0 {
            if definition.rules.iter().any(Rule::is_password) {
                for name in definition.names(declared_name) {
                    if crate::http::input::get(object, name).is_some()
                        || crate::http::input::get(object, &format!("{name}_confirmation")).is_some()
                    {
                        paths.push(child_path(prefix, name));
                    }
                }
            }
            let Some((name, value)) = definition.submitted(declared_name, object) else {
                continue;
            };
            let path = child_path(prefix, name);

            let each = match &definition.children {
                None => continue,
                Some(Children::Nested(rules)) => {
                    if let Value::Object(object) = value {
                        rules().collect_password_paths(object, &path, paths);
                    }
                    continue;
                }
                Some(Children::Each(each)) => each,
            };
            let Some(entries) = entries(value, definition.keyed) else {
                continue;
            };
            match each {
                Each::Typed(rules) => {
                    let rules = rules();
                    for (key, value) in entries {
                        if let Value::Object(object) = value {
                            rules.collect_password_paths(object, &format!("{path}.{key}"), paths);
                        }
                    }
                }
                Each::Values(rules) if rules.iter().any(Rule::is_password) => {
                    paths.extend(entries.into_iter().map(|(key, _)| format!("{path}.{key}")));
                }
                Each::Values(_) => {}
            }
        }
    }

    /// Every name of the field that `name` names, by its declared name or an alias.
    fn names<'a>(&'a self, name: &'a str) -> Vec<&'a str> {
        self.0
            .iter()
            .find(|(declared, definition)| definition.names(declared).any(|known| known == name))
            .map_or_else(
                || vec![name],
                |(declared, definition)| definition.names(declared).collect(),
            )
    }

    fn label_for(&self, path: &str) -> Option<String> {
        for (declared_name, definition) in &self.0 {
            for name in definition.names(declared_name) {
                if path == name {
                    return definition.presentation.label.clone();
                }
                let Some(rest) = path.strip_prefix(name).and_then(|rest| rest.strip_prefix('.')) else {
                    continue;
                };
                if let Some(Children::Nested(nested)) = definition.children {
                    return nested().label_for(rest);
                }
                if let Some(each) = definition.each() {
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
}

#[derive(Default)]
pub(crate) struct Validation {
    errors: InvalidInput,
    stopped: Vec<String>,
    presentations: IndexMap<String, Presentation>,
    submitted_paths: IndexMap<String, String>,
}

impl Validation {
    fn remember_presentation(&mut self, path: &str, presentation: &Presentation) {
        if presentation.label.is_some() || !presentation.messages.is_empty() {
            self.presentations.insert(path.to_owned(), presentation.clone());
        }
    }

    /// Reject a path with the `invalid` message, after the rules ran.
    pub(crate) fn reject(&mut self, path: &str) {
        let presentation = self.presentations.get(path).cloned().unwrap_or_default();
        add_error(
            &mut self.errors,
            path,
            Message::rule("invalid").render(path, &presentation, None),
        );
    }

    pub(crate) fn decoding_message(&self, path: &[String], message: &Message) -> String {
        let path = if path.is_empty() {
            "input".to_owned()
        } else {
            self.submitted_path(&path.join("."))
        };
        message.render(
            &path,
            self.presentations.get(&path).unwrap_or(&Presentation::default()),
            None,
        )
    }

    /// The decoded input, or the rule errors joined by decoding errors for fields without rule
    /// errors and outside a field whose rules stopped.
    pub(crate) fn finish<T>(mut self, decoded: Result<T, InvalidInput>) -> Result<T, InvalidInput> {
        let mut errors = std::mem::take(&mut self.errors);
        if let Err(invalid) = &decoded {
            for (field, messages) in invalid.errors() {
                if errors.is_full() {
                    break;
                }
                let field = self.submitted_path(field);
                let has_rule_errors = errors.errors().contains_key(&field);
                let has_stopped_parent = self
                    .stopped
                    .iter()
                    .any(|parent| field.strip_prefix(parent).is_some_and(|rest| rest.starts_with('.')));

                if has_rule_errors || has_stopped_parent {
                    continue;
                }
                for message in messages {
                    errors.add(&field, message);
                }
            }
        }

        match decoded {
            Ok(input) if errors.is_empty() => Ok(input),
            _ => Err(errors),
        }
    }

    /// The input decoded without each top-level field that failed its rules or doesn't decode. A
    /// failed field is left out under every name `rules` gives it, so serde can't read an alias's
    /// value in its place. It fails when the input still doesn't decode with every failed field
    /// left out, and when so many fields failed that validation stopped before checking the rest.
    pub(crate) fn without_failed_fields<T>(
        &self,
        rules: &Rules,
        input: &Map<String, Value>,
        decode: impl Fn(&Map<String, Value>) -> Result<T, InvalidInput>,
    ) -> Result<T, InvalidInput> {
        if self.errors.is_full() {
            return Err(self.errors.clone());
        }
        let fields = |invalid: &InvalidInput| -> Vec<String> {
            let fields = invalid
                .errors()
                .keys()
                .map(|path| path.split('.').next().unwrap_or_default());
            fields.flat_map(|field| rules.names(field)).map(str::to_owned).collect()
        };
        let mut input = input.clone();
        let mut failed = fields(&self.errors);
        loop {
            for field in &failed {
                input.remove(field);
            }
            let invalid = match decode(&input) {
                Ok(decoded) => return Ok(decoded),
                Err(invalid) => invalid,
            };
            failed = fields(&invalid);
            if !failed.iter().any(|field| input.contains_key(field)) {
                return Err(invalid);
            }
        }
    }

    // Serde can name the declared field when rejecting a recovery placeholder for an alias...
    fn submitted_path(&self, path: &str) -> String {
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

fn child_path(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}.{name}")
    }
}

/// The entries that a list's or map's item rules check. A map's entries are an object's values
/// under any key.
fn entries(value: &Value, keyed: bool) -> Option<Vec<(String, &Value)>> {
    match value {
        Value::Object(items) if keyed => Some(items.iter().map(|(key, value)| (key.clone(), value)).collect()),
        Value::Array(_) if keyed => None,
        Value::Array(items) => Some(
            items
                .iter()
                .enumerate()
                .map(|(i, value)| (i.to_string(), value))
                .collect(),
        ),
        Value::Object(items) if items.keys().all(|key| key.parse::<usize>().is_ok()) => {
            Some(items.iter().map(|(key, value)| (key.clone(), value)).collect())
        }
        _ => None,
    }
}

fn shape_message(value: &Value) -> Message {
    Message::rule(if value.is_null() { "required" } else { "array" })
}

async fn validate_rules(
    rules: &[Rule],
    nullable: bool,
    field: &Field<'_>,
    validation: &mut Validation,
) -> crate::Result<bool> {
    let bail = rules.iter().any(Rule::is_bail);
    for rule in rules {
        if !rule.implicit() && skips_ordinary_rules(field.value, nullable) && !field.has_file() {
            continue;
        }
        // As in Laravel Classic, a field that already failed isn't looked up, so it gets one error...
        if rule.queries_database() && validation.errors.errors().contains_key(field.name) {
            continue;
        }
        let messages = rule.failures(field).await?;
        if messages.is_empty() {
            continue;
        }
        for message in messages {
            add_error(&mut validation.errors, field.name, message);
        }
        if bail || rule.stops_on_failure() {
            validation.stopped.push(field.name.to_owned());
            return Ok(false);
        }
    }
    Ok(true)
}

fn skips_ordinary_rules(value: Option<&Value>, nullable: bool) -> bool {
    value.is_none_or(|value| (nullable && value.is_null()) || value.as_str().is_some_and(blank))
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

fn blank(value: &str) -> bool {
    value.trim_matches([' ', '\t', '\n', '\r', '\0', '\u{b}']).is_empty()
}

/// Request input decoded and validated before the handler runs.
///
/// Take `Valid<T>` as the handler's last argument, because it reads the request body. When the
/// input is invalid, a JSON or API request gets a `422` response, and a browser form gets a
/// redirect back with the errors and old input. To render the form yourself instead, call
/// [`Request::validate`] and match its error.
#[derive(Debug)]
pub struct Valid<T: ValidatesRequest>(pub T);

impl<S, T> FromRequest<S> for Valid<T>
where
    S: Send + Sync,
    T: DeserializeOwned + ValidatesRequest,
{
    type Rejection = crate::Error;

    async fn from_request(request: http::Request<Body>, state: &S) -> crate::Result<Self> {
        let request = Request::from_request(request, state).await?;
        Ok(Self(request.validate().await?))
    }
}

/// Validated input together with the request it came from.
///
/// Like [`Valid<T>`], `ValidRequest<T>` validates `T` before the handler runs and reads the request
/// body, so take it as the handler's last argument. It dereferences to `T`, and
/// [`request`](Self::request) returns the request. Use it in a handler that needs both, such as one
/// that also reads the client's IP address.
///
/// ```no_run
/// use laravel::validation::{ValidRequest, Validate};
///
/// #[derive(serde::Deserialize, Validate)]
/// #[validate(anyone)]
/// struct Login {
///     #[validate(required, email)]
///     email: String,
/// }
///
/// async fn login(login: ValidRequest<Login>) -> String {
///     format!("{}|{}", login.email, login.request().ip())
/// }
/// ```
#[derive(Debug)]
pub struct ValidRequest<T: ValidatesRequest> {
    input: T,
    request: Request,
}

impl<T: ValidatesRequest> ValidRequest<T> {
    /// Returns the request the input came from.
    pub const fn request(&self) -> &Request {
        &self.request
    }

    /// Returns the validated input and the request, by value.
    pub fn into_parts(self) -> (T, Request) {
        (self.input, self.request)
    }
}

impl<T: ValidatesRequest> std::ops::Deref for ValidRequest<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.input
    }
}

impl<S, T> FromRequest<S> for ValidRequest<T>
where
    S: Send + Sync,
    T: DeserializeOwned + ValidatesRequest,
{
    type Rejection = crate::Error;

    async fn from_request(request: http::Request<Body>, state: &S) -> crate::Result<Self> {
        let request = Request::from_request(request, state).await?;
        let input = request.validate().await?;

        Ok(Self { input, request })
    }
}
