//! `laravel::validation`, which the `laravel-rust` package documents.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet, LinkedList, VecDeque};
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::FromRequest;

use indexmap::{IndexMap, IndexSet};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::http::Request;
pub use crate::http::input::{InputObject, InputValue};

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
mod query;
pub use query::{Lenient, Query, QueryInput};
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

/// How a typed field's submitted values decode, so comparison and membership rules match the
/// values the handler receives rather than raw JSON or form spellings.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ValueKind {
    #[default]
    Raw,
    Numeric,
    Bool,
}

#[doc(hidden)]
#[derive(Debug)]
pub enum Schema {
    /// A struct with named fields and their validation rules.
    Object(Rules),
    /// A list whose every item matches the inner schema.
    List(Box<Self>),
    /// A map whose every entry value matches the inner schema.
    Map(Box<Self>),
    /// A nullable wrapper (`Option<T>`) around an inner schema.
    Nullable(Box<Self>),
    /// Item-level rules followed by an inner schema (such as `each(required)` on `Vec<LineItem>`).
    And(Vec<Rule>, Box<Self>),
    /// Leaf value rules (such as from `each(rule, ...)` or `Rules::each_value`).
    Values(Vec<Rule>),
    /// A [`Password`](crate::hash::Password) leaf, scrubbed from old input and limited to 72 bytes.
    Password,
}

#[doc(hidden)]
pub mod __private {
    //! How the derive applies a field type's own rules when the type implements `Validate`, and
    //! detects typed numeric/boolean fields for comparison and membership parity. The derive calls
    //! `(&Children::<T>::NEW).schema(..)` and `(&KindOf::<T>::NEW).apply(..)`: method lookup tries
    //! `T` before `&T`, so the specialized impl wins when it exists and the fallback leaves the
    //! rules unchanged for any other type...

    use std::borrow::Cow;
    use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet, LinkedList, VecDeque};
    use std::marker::PhantomData;
    use std::num::{
        NonZeroI8, NonZeroI16, NonZeroI32, NonZeroI64, NonZeroI128, NonZeroIsize, NonZeroU8, NonZeroU16, NonZeroU32,
        NonZeroU64, NonZeroU128, NonZeroUsize,
    };
    use std::rc::Rc;
    use std::sync::Arc;

    use indexmap::{IndexMap, IndexSet};

    use super::{Rules, Validate, ValueKind};

    /// The serde crate that `#[laravel::input]` derives `Deserialize` from.
    pub use serde;

    /// A `contains(..)` argument, as JSON...
    pub fn value(value: impl Into<super::RuleValue>) -> serde_json::Value {
        value.into().into_json()
    }

    #[derive(Debug)]
    pub struct Children<T: ?Sized>(PhantomData<fn() -> T>);

    impl<T: ?Sized> Children<T> {
        pub const NEW: Self = Self(PhantomData);
    }

    pub trait ValidatedChildren {
        fn schema(&self, rules: Rules, name: &'static str) -> Rules;
        fn each_schema(&self, rules: Rules, name: &'static str) -> Rules;
    }

    impl<T: Validate + ?Sized> ValidatedChildren for Children<T> {
        fn schema(&self, rules: Rules, name: &'static str) -> Rules {
            rules.nested::<T>(name)
        }

        fn each_schema(&self, rules: Rules, name: &'static str) -> Rules {
            rules.each::<T>(name)
        }
    }

    pub trait UnvalidatedChildren {
        fn schema(&self, rules: Rules, name: &'static str) -> Rules;
        fn each_schema(&self, rules: Rules, name: &'static str) -> Rules;
    }

    impl<T: ?Sized> UnvalidatedChildren for &Children<T> {
        fn schema(&self, rules: Rules, _: &'static str) -> Rules {
            rules
        }

        fn each_schema(&self, rules: Rules, _: &'static str) -> Rules {
            rules
        }
    }

    #[derive(Debug)]
    pub struct KindOf<T: ?Sized>(PhantomData<fn() -> T>);

    impl<T: ?Sized> KindOf<T> {
        pub const NEW: Self = Self(PhantomData);
    }

    pub trait KnownValueKind {
        const VALUE: ValueKind;
        const ITEM: ValueKind = ValueKind::Raw;
    }

    macro_rules! numeric_kind {
        ($($kind:ty),+ $(,)?) => {
            $(
                impl KnownValueKind for $kind {
                    const VALUE: ValueKind = ValueKind::Numeric;
                }
            )+
        };
    }

    numeric_kind!(
        i8,
        i16,
        i32,
        i64,
        i128,
        isize,
        u8,
        u16,
        u32,
        u64,
        u128,
        usize,
        NonZeroI8,
        NonZeroI16,
        NonZeroI32,
        NonZeroI64,
        NonZeroI128,
        NonZeroIsize,
        NonZeroU8,
        NonZeroU16,
        NonZeroU32,
        NonZeroU64,
        NonZeroU128,
        NonZeroUsize,
        f32,
        f64,
        crate::numeric::Decimal,
    );

    impl KnownValueKind for bool {
        const VALUE: ValueKind = ValueKind::Bool;
    }

    impl<T: KnownValueKind> KnownValueKind for Option<T> {
        const VALUE: ValueKind = T::VALUE;
        const ITEM: ValueKind = T::ITEM;
    }

    impl<T: KnownValueKind + ?Sized> KnownValueKind for Box<T> {
        const VALUE: ValueKind = T::VALUE;
        const ITEM: ValueKind = T::ITEM;
    }

    impl<T: KnownValueKind + ?Sized> KnownValueKind for Arc<T> {
        const VALUE: ValueKind = T::VALUE;
        const ITEM: ValueKind = T::ITEM;
    }

    impl<T: KnownValueKind + ?Sized> KnownValueKind for Rc<T> {
        const VALUE: ValueKind = T::VALUE;
        const ITEM: ValueKind = T::ITEM;
    }

    impl<T: KnownValueKind + Clone> KnownValueKind for Cow<'_, T> {
        const VALUE: ValueKind = T::VALUE;
        const ITEM: ValueKind = T::ITEM;
    }

    impl<T: KnownValueKind> KnownValueKind for super::Sometimes<T> {
        const VALUE: ValueKind = T::VALUE;
        const ITEM: ValueKind = T::ITEM;
    }

    impl<T: KnownValueKind> KnownValueKind for [T] {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = T::VALUE;
    }

    impl<T: KnownValueKind, const N: usize> KnownValueKind for [T; N] {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = T::VALUE;
    }

    impl<T: KnownValueKind> KnownValueKind for Vec<T> {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = T::VALUE;
    }

    impl<T: KnownValueKind> KnownValueKind for VecDeque<T> {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = T::VALUE;
    }

    impl<T: KnownValueKind> KnownValueKind for LinkedList<T> {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = T::VALUE;
    }

    impl<T: KnownValueKind, S> KnownValueKind for HashSet<T, S> {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = T::VALUE;
    }

    impl<T: KnownValueKind> KnownValueKind for BTreeSet<T> {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = T::VALUE;
    }

    impl<T: KnownValueKind, S> KnownValueKind for IndexSet<T, S> {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = T::VALUE;
    }

    impl<T: KnownValueKind> KnownValueKind for BinaryHeap<T> {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = T::VALUE;
    }

    impl<K, V: KnownValueKind, S> KnownValueKind for HashMap<K, V, S> {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = V::VALUE;
    }

    impl<K, V: KnownValueKind> KnownValueKind for BTreeMap<K, V> {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = V::VALUE;
    }

    impl<K, V: KnownValueKind, S> KnownValueKind for IndexMap<K, V, S> {
        const VALUE: ValueKind = ValueKind::Raw;
        const ITEM: ValueKind = V::VALUE;
    }

    pub trait TypedKind {
        fn apply(&self, rules: Rules, name: &'static str) -> Rules;
        fn apply_each_item(&self, rules: Rules, name: &'static str) -> Rules;
    }

    impl<T: KnownValueKind + ?Sized> TypedKind for KindOf<T> {
        fn apply(&self, mut rules: Rules, name: &'static str) -> Rules {
            let definition = rules.0.entry(name.to_owned()).or_default();
            definition.value_kind = T::VALUE;
            definition.item_kind = T::ITEM;
            rules
        }

        fn apply_each_item(&self, mut rules: Rules, name: &'static str) -> Rules {
            let definition = rules.0.entry(name.to_owned()).or_default();
            definition.each_item_kind = T::ITEM;
            rules
        }
    }

    pub trait RawKind {
        fn apply(&self, rules: Rules, _: &'static str) -> Rules {
            rules
        }

        fn apply_each_item(&self, rules: Rules, _: &'static str) -> Rules {
            rules
        }
    }

    impl<T: ?Sized> RawKind for &KindOf<T> {}

    /// Collects serde-resolved input segments while walking a struct's typed field navigator.
    #[derive(Debug, Default)]
    pub struct FieldPath(Vec<&'static str>);

    impl FieldPath {
        pub const fn new() -> Self {
            Self(Vec::new())
        }

        pub fn push(&mut self, segment: &'static str) {
            self.0.push(segment);
        }

        pub fn finish(self) -> String {
            self.0.join(".")
        }
    }

    /// Typed cursor for a field of type `T`. `T` only needs [`ValidateFields`] when a rule steps
    /// into one of `T`'s own fields via [`next`](Self::next).
    #[derive(Debug)]
    pub struct FieldNav<T>(PhantomData<fn() -> T>);

    impl<T> FieldNav<T> {
        pub const NEW: Self = Self(PhantomData);

        pub fn next(self) -> T::Fields
        where
            T: ValidateFields,
        {
            T::fields()
        }
    }

    #[diagnostic::on_unimplemented(
        message = "cannot reference a nested field inside `{Self}`",
        label = "`{Self}` doesn't derive `Validate`",
        note = "mark `{Self}` with `#[laravel::input]` or `#[derive(Validate)]` to reference its fields in validation rules"
    )]
    pub trait ValidateFields {
        type Fields;

        fn fields() -> Self::Fields;
    }

    impl<T: ValidateFields> ValidateFields for Option<T> {
        type Fields = T::Fields;

        fn fields() -> Self::Fields {
            T::fields()
        }
    }

    impl<T: ValidateFields> ValidateFields for Box<T> {
        type Fields = T::Fields;

        fn fields() -> Self::Fields {
            T::fields()
        }
    }

    impl<T: ValidateFields> ValidateFields for Arc<T> {
        type Fields = T::Fields;

        fn fields() -> Self::Fields {
            T::fields()
        }
    }

    impl<T: ValidateFields> ValidateFields for Rc<T> {
        type Fields = T::Fields;

        fn fields() -> Self::Fields {
            T::fields()
        }
    }

    impl<T: ValidateFields + Clone> ValidateFields for Cow<'_, T> {
        type Fields = T::Fields;

        fn fields() -> Self::Fields {
            T::fields()
        }
    }

    impl<T: ValidateFields> ValidateFields for super::Sometimes<T> {
        type Fields = T::Fields;

        fn fields() -> Self::Fields {
            T::fields()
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
    /// nested fields, list fields, and map fields of this type.
    fn declared_rules() -> Rules;

    /// Returns the name of the form the input's errors belong to: `default`, unless the derive names
    /// another with `#[validate(form = "login")]`. Errors without a form name that a handler returns
    /// after validating the input, such as with [`invalid!`], belong to this form too.
    #[must_use]
    fn form() -> &'static str {
        "default"
    }

    /// The recursive validation schema of this type. Structs validate as `Schema::Object`, while
    /// container types (`Vec`, `Option`, `Box`, `Sometimes`, `HashMap`, `BTreeMap`, `IndexMap`)
    /// use their inner type's schema.
    #[doc(hidden)]
    fn __schema() -> Schema {
        Schema::Object(Self::declared_rules())
    }
}

impl<T: Validate + ?Sized> Validate for Box<T> {
    fn declared_rules() -> Rules {
        T::declared_rules()
    }

    fn form() -> &'static str {
        T::form()
    }

    fn __schema() -> Schema {
        T::__schema()
    }
}

impl<T: Validate + ?Sized> Validate for Arc<T> {
    fn declared_rules() -> Rules {
        T::declared_rules()
    }

    fn form() -> &'static str {
        T::form()
    }

    fn __schema() -> Schema {
        T::__schema()
    }
}

impl<T: Validate + ?Sized> Validate for Rc<T> {
    fn declared_rules() -> Rules {
        T::declared_rules()
    }

    fn form() -> &'static str {
        T::form()
    }

    fn __schema() -> Schema {
        T::__schema()
    }
}

impl<T: Validate + Clone> Validate for Cow<'_, T> {
    fn declared_rules() -> Rules {
        T::declared_rules()
    }

    fn form() -> &'static str {
        T::form()
    }

    fn __schema() -> Schema {
        T::__schema()
    }
}

impl<T: Validate> Validate for Option<T> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::Nullable(Box::new(T::__schema()))
    }
}

impl<T: Validate> Validate for Sometimes<T> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        T::__schema()
    }
}

impl<T: Validate> Validate for [T] {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::List(Box::new(T::__schema()))
    }
}

impl<T: Validate, const N: usize> Validate for [T; N] {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::List(Box::new(T::__schema()))
    }
}

impl<T: Validate> Validate for Vec<T> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::List(Box::new(T::__schema()))
    }
}

impl<T: Validate> Validate for VecDeque<T> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::List(Box::new(T::__schema()))
    }
}

impl<T: Validate> Validate for LinkedList<T> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::List(Box::new(T::__schema()))
    }
}

impl<T: Validate, S> Validate for HashSet<T, S> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::List(Box::new(T::__schema()))
    }
}

impl<T: Validate> Validate for BTreeSet<T> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::List(Box::new(T::__schema()))
    }
}

impl<T: Validate, S> Validate for IndexSet<T, S> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::List(Box::new(T::__schema()))
    }
}

impl<T: Validate> Validate for BinaryHeap<T> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::List(Box::new(T::__schema()))
    }
}

impl<K, V: Validate, S> Validate for HashMap<K, V, S> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::Map(Box::new(V::__schema()))
    }
}

impl<K, V: Validate> Validate for BTreeMap<K, V> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::Map(Box::new(V::__schema()))
    }
}

impl<K, V: Validate, S> Validate for IndexMap<K, V, S> {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::Map(Box::new(V::__schema()))
    }
}

impl Validate for crate::hash::Password {
    fn declared_rules() -> Rules {
        Rules::new()
    }

    fn __schema() -> Schema {
        Schema::Password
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
///     #[validate(required, max_length(255))]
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
    pub value: Option<&'a InputValue>,
    /// The complete input, including fields outside the current list or map entry.
    pub input: &'a InputObject,
    /// The object declaring this rule (same as `input` at the root), so sibling lookups never
    /// split ancestor map keys on `.`.
    object: &'a InputObject,
    /// This field's key in `object` (for `confirmed`: `{key}_confirmation`), if any.
    key: Option<&'a str>,
    /// The dotted path of `object`, empty at the root.
    scope: &'a str,
    rules: &'a Rules,
    presentation: &'a Presentation,
    request: Option<&'a Request>,
    message_override: Option<&'a str>,
    /// Whether the rule being checked is one the field's type implies, as for a `Uuid` field.
    from_type: bool,
    /// How this field's scalar values decode (`Numeric` / `Bool` / `Raw`).
    value_kind: ValueKind,
    /// How this collection field's item values decode (`Numeric` / `Bool` / `Raw`).
    item_kind: ValueKind,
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
    /// placeholders, pass a [`Message`]. Unknown placeholders stay as written. When the rule has a
    /// custom message attached with [`Rule::message`], that template replaces this one.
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
        RuleError::invalid(
            message
                .into()
                .render(self.name, self.presentation, self.message_override),
        )
    }

    fn message(&self, message: &Message) -> String {
        if self.from_type {
            message
                .clone()
                .implied_by_type()
                .render(self.name, self.presentation, self.message_override)
        } else {
            message.render(self.name, self.presentation, self.message_override)
        }
    }

    /// Returns another field's submitted value, or `None` when it's missing.
    ///
    /// `name` resolves relative to the object that declares this rule, so inside a list or map
    /// entry it stays within that entry without splitting ancestor keys on `.`. Use dots to reach
    /// nested fields. Validation follows declared objects one field at a time, honoring serde
    /// aliases without letting a literal dotted key replace a nested field.
    pub fn get(&self, name: &str) -> Option<&'a InputValue> {
        self.rules.submitted_at(self.object, name)
    }

    pub(super) fn confirmation(&self) -> Option<&'a InputValue> {
        self.key.and_then(|key| self.get(&format!("{key}_confirmation")))
    }

    pub(super) fn other_value_kind(&self, name: &str) -> ValueKind {
        self.rules.kinds_at(name).0
    }

    fn qualify(&self, name: &str) -> String {
        child_path(self.scope, name)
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
    /// Recursive schema of a `Validate` type (`Address`, `Vec<Line>`, `BTreeMap<String, Vec<Line>>`, etc.).
    Schema(fn() -> Schema),
    /// One-level list or map of typed `Validate` items, from [`Rules::each`].
    EachTyped(fn() -> Schema),
}

#[derive(Debug, Default)]
struct Definition {
    rules: Vec<Rule>,
    nullable: bool,
    sometimes: bool,
    aliases: Vec<String>,
    children: Option<Children>,
    each_rules: Option<Vec<Rule>>,
    keyed: bool,
    nullable_items: bool,
    presentation: Presentation,
    item_presentation: Presentation,
    value_kind: ValueKind,
    item_kind: ValueKind,
    each_item_kind: ValueKind,
}

impl Definition {
    fn names<'a>(&'a self, declared: &'a str) -> impl Iterator<Item = &'a str> {
        std::iter::once(declared).chain(self.aliases.iter().map(String::as_str))
    }

    /// The first of the declared name and its aliases that `object` directly contains, with its value.
    fn submitted_direct<'a, 'v>(
        &'a self,
        declared: &'a str,
        object: &'v InputObject,
    ) -> Option<(&'a str, &'v InputValue)> {
        self.names(declared)
            .find_map(|name| object.get(name).map(|value| (name, value)))
    }

    fn has_item_settings(&self) -> bool {
        self.nullable_items || self.item_presentation.label.is_some() || self.item_presentation.invalid.is_some()
    }

    fn resolved_schema(&self) -> Option<Schema> {
        let wrap_collection = |inner: Schema| {
            let inner = if self.nullable_items {
                Schema::Nullable(Box::new(inner))
            } else {
                inner
            };
            if self.keyed {
                Schema::Map(Box::new(inner))
            } else {
                Schema::List(Box::new(inner))
            }
        };

        match (&self.children, &self.each_rules) {
            (None, None) => None,
            (None, Some(rules)) => Some(wrap_collection(Schema::Values(rules.clone()))),
            (Some(Children::EachTyped(schema)), None) => Some(wrap_collection(schema())),
            (Some(Children::EachTyped(schema)), Some(rules)) => {
                let inner = attach_to_item(schema(), rules.clone());
                Some(wrap_collection(inner))
            }
            (Some(Children::Schema(schema)), None) => Some(schema()),
            (Some(Children::Schema(schema)), Some(rules)) => Some(attach_item_rules(schema(), rules.clone())),
        }
    }

    fn is_collection_schema(&self) -> bool {
        self.each_rules.is_some()
            || match &self.children {
                None => false,
                Some(Children::EachTyped(_)) => true,
                Some(Children::Schema(schema)) => schema().is_collection(),
            }
    }
}

fn attach_item_rules(schema: Schema, rules: Vec<Rule>) -> Schema {
    match schema {
        Schema::Nullable(inner) => Schema::Nullable(Box::new(attach_item_rules(*inner, rules))),
        Schema::List(inner) => Schema::List(Box::new(attach_to_item(*inner, rules))),
        Schema::Map(inner) => Schema::Map(Box::new(attach_to_item(*inner, rules))),
        other => attach_to_item(other, rules),
    }
}

fn attach_to_item(schema: Schema, rules: Vec<Rule>) -> Schema {
    if rules.is_empty() {
        return schema;
    }
    match schema {
        Schema::Nullable(inner) => Schema::Nullable(Box::new(attach_to_item(*inner, rules))),
        Schema::And(mut existing, inner) => {
            existing.extend(rules);
            Schema::And(existing, inner)
        }
        Schema::Values(mut existing) => {
            existing.extend(rules);
            Schema::Values(existing)
        }
        inner => Schema::And(rules, Box::new(inner)),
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
    ///     .field("email", [Rule::required().message("Please enter your :attribute.")])
    ///     .label("email", "email address");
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

    /// Replaces the message shown when a value doesn't fit the field's type, such as text for an
    /// integer field or a malformed UUID. Failures of rules declared on the field keep their own
    /// messages.
    #[must_use]
    pub fn invalid(mut self, name: impl Into<String>, message: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().presentation.invalid = Some(message.into());
        self
    }

    /// Sets the label that messages show for each entry of a list or map field. The field itself
    /// keeps its own [`label`](Self::label).
    ///
    /// ```
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::validation::{Rule, Rules, ValidationError};
    /// use serde_json::json;
    ///
    /// let rules = Rules::new()
    ///     .each_value("tags", [Rule::required().message("Tag #:position cannot be blank.")])
    ///     .item_label("tags", "tag");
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
    pub fn item_label(mut self, name: impl Into<String>, label: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().item_presentation.label = Some(label.into());
        self
    }

    /// Replaces the message shown when an entry of a list or map doesn't fit its item type.
    #[must_use]
    pub fn item_invalid(mut self, name: impl Into<String>, message: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().item_presentation.invalid = Some(message.into());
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
    pub fn nested<T: Validate + ?Sized>(mut self, name: impl Into<String>) -> Self {
        let definition = self.0.entry(name.into()).or_default();
        definition.children = Some(Children::Schema(T::__schema));
        definition.each_rules = None;
        self
    }

    /// Validates every object in a list with the rules of the item type, `T`. This replaces the
    /// field's [`nested`](Self::nested) schema and runs alongside any [`each_value`](Self::each_value)
    /// rules on the field.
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
    ///     #[validate(required, max_length(20))]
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
    pub fn each<T: Validate + ?Sized>(mut self, name: impl Into<String>) -> Self {
        self.0.entry(name.into()).or_default().children = Some(Children::EachTyped(T::__schema));
        self
    }

    /// Applies rules to every value in a list, in declaration order. On a typed list or map, these
    /// rules run before each entry's own [`Validate`] schema; on a non-collection [`nested`](Self::nested)
    /// field, this replaces the nested schema.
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
        let definition = self.0.entry(name.into()).or_default();
        if matches!(&definition.children, Some(Children::Schema(schema)) if !schema().is_collection()) {
            definition.children = None;
        }
        definition
            .each_rules
            .get_or_insert_with(Vec::new)
            .extend(rules.into_rules());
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
        let input = crate::http::input::from_json_map(input.clone());
        self.validate_input(&input, None)
            .await
            .map_err(ValidationError::Failed)?
            .finish(Ok(()))
            .map_err(ValidationError::Invalid)
    }

    pub(crate) async fn validate_input(
        &self,
        input: &InputObject,
        request: Option<&Request>,
    ) -> crate::Result<Validation> {
        let mut validation = Validation::default();
        self.validate_object(input, "", input, request, &mut validation).await?;
        Ok(validation)
    }

    async fn validate_object(
        &self,
        object: &InputObject,
        prefix: &str,
        input: &InputObject,
        request: Option<&Request>,
        validation: &mut Validation,
    ) -> crate::Result<()> {
        for (declared_name, definition) in &self.0 {
            if validation.errors.is_full() {
                return Ok(());
            }
            if definition.has_item_settings() && !definition.is_collection_schema() {
                return Err(crate::error::fail(format!(
                    "the `{declared_name}` field has list entry settings but no `each` or `each_value` rules"
                )));
            }

            let (name, value) = self.submitted_for(declared_name, definition, object);
            let name = name.as_ref();
            let path = child_path(prefix, name);
            if name != declared_name {
                validation
                    .submitted_paths
                    .insert(child_path(prefix, declared_name), path.clone());
            }
            validation.remember_presentation(&path, &definition.presentation);

            let (value_kind, item_kind) = if declared_name.contains('.')
                && definition.value_kind == ValueKind::Raw
                && definition.item_kind == ValueKind::Raw
            {
                self.kinds_at(declared_name)
            } else {
                (definition.value_kind, definition.item_kind)
            };

            let field = Field {
                name: &path,
                value,
                input,
                object,
                key: Some(name),
                scope: prefix,
                rules: self,
                presentation: &definition.presentation,
                request,
                message_override: None,
                from_type: false,
                value_kind,
                item_kind,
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

            let Some(schema) = definition.resolved_schema() else {
                continue;
            };
            // A direct `Password` field already ran `Rule::__password()` in `definition.rules`.
            if matches!(schema, Schema::Password) && definition.rules.iter().any(Rule::is_password) {
                continue;
            }

            let context = SchemaContext {
                object,
                scope: prefix,
                rules: self,
                input,
                request,
            };
            schema
                .validate_value(
                    value,
                    &path,
                    Some(name),
                    &definition.presentation,
                    Some(&definition.item_presentation),
                    (value_kind, item_kind),
                    (item_kind, definition.each_item_kind),
                    &context,
                    validation,
                )
                .await?;
        }
        Ok(())
    }

    /// The submitted segment paths of the input's [`Password`](crate::hash::Password) fields, at
    /// any depth, whether or not their rules pass.
    pub(crate) fn password_paths(&self, input: &InputObject) -> Vec<Vec<String>> {
        let mut paths = Vec::new();
        let mut segments = Vec::new();
        self.collect_password_paths(input, &mut segments, &mut paths);
        paths
    }

    fn collect_password_paths(&self, object: &InputObject, segments: &mut Vec<String>, paths: &mut Vec<Vec<String>>) {
        for (declared_name, definition) in &self.0 {
            let schema = definition.resolved_schema();
            let has_password_rule = definition.rules.iter().any(Rule::is_password);
            if has_password_rule || schema.as_ref().is_some_and(Schema::is_password) {
                for name in definition.names(declared_name) {
                    let confirmation = format!("{name}_confirmation");
                    if name.contains('.') {
                        if let Some((resolved, _)) = self
                            .resolve_submitted(object, name)
                            .or_else(|| self.resolve_submitted(object, &confirmation))
                        {
                            let resolved = resolved.strip_suffix("_confirmation").unwrap_or(&resolved);
                            let mut path = segments.clone();
                            push_field_segments(&mut path, resolved);
                            paths.push(path);
                        }
                    } else if object.contains_key(name) || object.contains_key(&confirmation) {
                        let mut path = segments.clone();
                        path.push(name.to_owned());
                        paths.push(path);
                    }
                }
            }
            let (name, Some(value)) = self.submitted_for(declared_name, definition, object) else {
                continue;
            };
            let Some(schema) = schema else {
                continue;
            };
            if matches!(schema, Schema::Password) && has_password_rule {
                continue;
            }

            let saved = segments.len();
            push_field_segments(segments, name.as_ref());
            schema.collect_password_paths(value, segments, paths);
            segments.truncate(saved);
        }
    }

    fn submitted_for<'a, 'v>(
        &self,
        declared_name: &'a str,
        definition: &'a Definition,
        object: &'v InputObject,
    ) -> (Cow<'a, str>, Option<&'v InputValue>) {
        if declared_name.contains('.') {
            definition
                .names(declared_name)
                .find_map(|candidate| self.resolve_submitted(object, candidate))
                .map_or_else(
                    || (Cow::Borrowed(declared_name), None),
                    |(name, value)| (Cow::Owned(name), Some(value)),
                )
        } else {
            definition.submitted_direct(declared_name, object).map_or_else(
                || (Cow::Borrowed(declared_name), None),
                |(name, value)| (Cow::Borrowed(name), Some(value)),
            )
        }
    }

    /// Every name of the field that `name` names, by its declared name or an alias.
    fn names<'a>(&'a self, name: &'a str) -> Vec<&'a str> {
        self.definition(name).map_or_else(
            || vec![name],
            |(declared, definition)| definition.names(declared).collect(),
        )
    }

    fn definition(&self, name: &str) -> Option<(&String, &Definition)> {
        self.0.get_key_value(name).or_else(|| {
            self.0
                .iter()
                .find(|(_, definition)| definition.aliases.iter().any(|alias| alias == name))
        })
    }

    fn submitted_at<'a>(&self, object: &'a InputObject, path: &str) -> Option<&'a InputValue> {
        self.resolve_submitted(object, path).map(|(_, value)| value)
    }

    /// Resolves `path` through declared objects, lists, and maps one segment at a time, honoring
    /// serde aliases and never letting a literal dotted key shadow a nested field.
    fn resolve_submitted<'a>(&self, object: &'a InputObject, path: &str) -> Option<(String, &'a InputValue)> {
        if let Some((head, tail)) = path.split_once('.') {
            return match self.definition(head) {
                Some((declared, definition)) => {
                    let (head_name, value) = definition.submitted_direct(declared, object)?;
                    let (tail_path, value) = match definition.resolved_schema() {
                        Some(schema) => schema.resolve_submitted(value, tail)?,
                        None => (
                            tail.to_owned(),
                            crate::http::input::descend_input(value, tail.split('.'))?,
                        ),
                    };
                    Some((format!("{head_name}.{tail_path}"), value))
                }
                None => {
                    let value = object.get(head)?;
                    let value = crate::http::input::descend_input(value, tail.split('.'))?;
                    Some((path.to_owned(), value))
                }
            };
        }

        match self.definition(path) {
            Some((declared, definition)) => definition
                .submitted_direct(declared, object)
                .map(|(name, value)| (name.to_owned(), value)),
            None => object.get(path).map(|value| (path.to_owned(), value)),
        }
    }

    fn kinds_at(&self, path: &str) -> (ValueKind, ValueKind) {
        if let Some((head, tail)) = path.split_once('.') {
            let Some((_, definition)) = self.definition(head) else {
                return (ValueKind::Raw, ValueKind::Raw);
            };
            return match definition.resolved_schema() {
                Some(schema) => schema.kinds_at(tail, (definition.item_kind, definition.each_item_kind)),
                None => (ValueKind::Raw, ValueKind::Raw),
            };
        }
        self.definition(path)
            .map_or((ValueKind::Raw, ValueKind::Raw), |(_, definition)| {
                (definition.value_kind, definition.item_kind)
            })
    }

    /// Validates and decodes query input, stripping any present lenient top-level field that fails
    /// its rules or decoding and re-validating until the remaining input is valid or only strict
    /// errors remain.
    pub(crate) async fn decode_query<T>(
        &self,
        input: &InputObject,
        request: Option<&Request>,
        lenient: Lenient,
        decode: impl Fn(&InputObject, &dyn Fn(&[String], &Message) -> String) -> Result<T, InvalidInput>,
    ) -> crate::Result<Result<T, InvalidInput>> {
        let mut input = input.clone();
        loop {
            let validation = self.validate_input(&input, request).await?;
            if validation.errors.is_full() {
                return Ok(Err(validation.errors));
            }
            if strip_failed_lenient(&mut input, self, lenient, validation.errors.errors().keys()) {
                continue;
            }

            let decoded = decode(&input, &|path, message| validation.decoding_message(path, message));
            if let Err(invalid) = &decoded
                && strip_failed_lenient(&mut input, self, lenient, invalid.errors().keys())
            {
                continue;
            }

            return Ok(validation.finish(decoded));
        }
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
                if let Some(schema) = definition.resolved_schema()
                    && let Some(label) = schema.label_for(rest, definition.item_presentation.label.as_deref())
                {
                    return Some(label);
                }
            }
        }
        None
    }
}

struct SchemaContext<'a> {
    object: &'a InputObject,
    scope: &'a str,
    rules: &'a Rules,
    input: &'a InputObject,
    request: Option<&'a Request>,
}

impl<'a> SchemaContext<'a> {
    fn field(
        &self,
        name: &'a str,
        value: &'a InputValue,
        key: Option<&'a str>,
        presentation: &'a Presentation,
        kinds: (ValueKind, ValueKind),
    ) -> Field<'a> {
        Field {
            name,
            value: Some(value),
            input: self.input,
            object: self.object,
            key,
            scope: self.scope,
            rules: self.rules,
            presentation,
            request: self.request,
            message_override: None,
            from_type: false,
            value_kind: kinds.0,
            item_kind: kinds.1,
        }
    }
}

impl Schema {
    fn is_collection(&self) -> bool {
        match self {
            Self::List(_) | Self::Map(_) => true,
            Self::Nullable(inner) | Self::And(_, inner) => inner.is_collection(),
            Self::Object(_) | Self::Values(_) | Self::Password => false,
        }
    }

    fn is_password(&self) -> bool {
        match self {
            Self::Password => true,
            Self::Nullable(inner) | Self::And(_, inner) => inner.is_password(),
            Self::Object(_) | Self::List(_) | Self::Map(_) | Self::Values(_) => false,
        }
    }

    #[expect(clippy::too_many_arguments, reason = "recursive schema walker carries field context")]
    fn validate_value<'a>(
        &'a self,
        value: &'a InputValue,
        path: &'a str,
        key: Option<&'a str>,
        presentation: &'a Presentation,
        item_presentation: Option<&'a Presentation>,
        kinds: (ValueKind, ValueKind),
        item_kinds: (ValueKind, ValueKind),
        context: &'a SchemaContext<'a>,
        validation: &'a mut Validation,
    ) -> std::pin::Pin<Box<dyn Future<Output = crate::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            match self {
                Self::Nullable(inner) => {
                    if value.is_null() {
                        if let Self::Values(rules) | Self::And(rules, _) = &**inner {
                            let item = context.field(path, value, key, presentation, kinds);
                            validate_rules(rules, true, &item, validation).await?;
                        }
                        return Ok(());
                    }
                    inner
                        .validate_value(
                            value,
                            path,
                            key,
                            presentation,
                            item_presentation,
                            kinds,
                            item_kinds,
                            context,
                            validation,
                        )
                        .await
                }
                Self::Object(rules) => {
                    match value {
                        InputValue::Object(object) => {
                            rules
                                .validate_object(object, path, context.input, context.request, validation)
                                .await?;
                        }
                        _ => add_error(
                            &mut validation.errors,
                            path,
                            shape_message(value).render(path, presentation, None),
                        ),
                    }
                    Ok(())
                }
                Self::List(inner) | Self::Map(inner) => {
                    let entries = match value {
                        InputValue::Object(items) if matches!(self, Self::Map(_)) => Some(object_entries(items)),
                        _ if matches!(self, Self::List(_)) => list_entries(value),
                        _ => None,
                    };
                    let Some(entries) = entries else {
                        add_error(
                            &mut validation.errors,
                            path,
                            shape_message(value).render(path, presentation, None),
                        );
                        return Ok(());
                    };
                    let default = Presentation::default();
                    let entry_presentation = item_presentation.unwrap_or(&default);
                    for (entry_key, entry_value) in entries {
                        if validation.errors.is_full() {
                            return Ok(());
                        }
                        let entry_path = format!("{path}.{entry_key}");
                        validation.remember_presentation(&entry_path, entry_presentation);
                        inner
                            .validate_value(
                                entry_value,
                                &entry_path,
                                None,
                                entry_presentation,
                                None,
                                item_kinds,
                                (ValueKind::Raw, ValueKind::Raw),
                                context,
                                validation,
                            )
                            .await?;
                    }
                    Ok(())
                }
                Self::And(rules, inner) => {
                    let item = context.field(path, value, key, presentation, kinds);
                    if !validate_rules(rules, false, &item, validation).await? {
                        return Ok(());
                    }
                    if matches!(&**inner, Self::Password) && rules.iter().any(Rule::is_password) {
                        return Ok(());
                    }
                    inner
                        .validate_value(
                            value,
                            path,
                            key,
                            presentation,
                            item_presentation,
                            kinds,
                            item_kinds,
                            context,
                            validation,
                        )
                        .await
                }
                Self::Values(rules) => {
                    let item = context.field(path, value, key, presentation, kinds);
                    validate_rules(rules, false, &item, validation).await?;
                    Ok(())
                }
                Self::Password => {
                    let item = context.field(path, value, key, presentation, kinds);
                    validate_rules(&[Rule::__password()], false, &item, validation).await?;
                    Ok(())
                }
            }
        })
    }

    fn contains_password(&self) -> bool {
        match self {
            Self::Password => true,
            Self::Values(rules) => rules.iter().any(Rule::is_password),
            Self::And(rules, inner) => rules.iter().any(Rule::is_password) || inner.contains_password(),
            Self::Nullable(inner) | Self::List(inner) | Self::Map(inner) => inner.contains_password(),
            Self::Object(_) => false,
        }
    }

    fn collect_password_paths(&self, value: &InputValue, segments: &mut Vec<String>, paths: &mut Vec<Vec<String>>) {
        match self {
            Self::Nullable(inner) => {
                if !value.is_null() {
                    inner.collect_password_paths(value, segments, paths);
                }
            }
            Self::Object(rules) => {
                if let InputValue::Object(object) = value {
                    rules.collect_password_paths(object, segments, paths);
                }
            }
            Self::List(inner) | Self::Map(inner) => {
                let entries = match value {
                    InputValue::Array(items) if matches!(self, Self::List(_)) => Some(array_entries(items)),
                    InputValue::Object(items) => Some(object_entries(items)),
                    _ => None,
                };
                match entries {
                    Some(entries) => {
                        for (key, item) in entries {
                            segments.push(key);
                            inner.collect_password_paths(item, segments, paths);
                            segments.pop();
                        }
                    }
                    None if inner.contains_password() => paths.push(segments.clone()),
                    None => {}
                }
            }
            Self::And(rules, inner) => {
                let has_password_rule = rules.iter().any(Rule::is_password);
                if has_password_rule {
                    paths.push(segments.clone());
                }
                if !(matches!(&**inner, Self::Password) && has_password_rule) {
                    inner.collect_password_paths(value, segments, paths);
                }
            }
            Self::Values(rules) => {
                if rules.iter().any(Rule::is_password) {
                    paths.push(segments.clone());
                }
            }
            Self::Password => {
                paths.push(segments.clone());
            }
        }
    }

    fn resolve_submitted<'a>(&self, value: &'a InputValue, path: &str) -> Option<(String, &'a InputValue)> {
        match self {
            Self::Nullable(inner) => {
                if value.is_null() {
                    return None;
                }
                inner.resolve_submitted(value, path)
            }
            Self::Object(rules) => {
                let InputValue::Object(object) = value else { return None };
                rules.resolve_submitted(object, path)
            }
            Self::List(inner) => {
                let (index, tail) = path
                    .split_once('.')
                    .map_or((path, None), |(index, tail)| (index, Some(tail)));
                let item = list_item(value, index)?;
                match tail {
                    None => Some((index.to_owned(), item)),
                    Some(tail) => {
                        let (tail_path, value) = inner.resolve_submitted(item, tail)?;
                        Some((format!("{index}.{tail_path}"), value))
                    }
                }
            }
            Self::Map(inner) => {
                let (key, tail) = path
                    .split_once('.')
                    .map_or((path, None), |(key, tail)| (key, Some(tail)));
                let InputValue::Object(object) = value else { return None };
                let item = object.get(key)?;
                match tail {
                    None => Some((key.to_owned(), item)),
                    Some(tail) => {
                        let (tail_path, value) = inner.resolve_submitted(item, tail)?;
                        Some((format!("{key}.{tail_path}"), value))
                    }
                }
            }
            Self::And(_, inner) => inner.resolve_submitted(value, path),
            Self::Values(_) => crate::http::input::descend_input(value, path.split('.')).map(|v| (path.to_owned(), v)),
            Self::Password => None,
        }
    }

    fn kinds_at(&self, path: &str, item_kinds: (ValueKind, ValueKind)) -> (ValueKind, ValueKind) {
        match self {
            Self::Nullable(inner) | Self::And(_, inner) => inner.kinds_at(path, item_kinds),
            Self::Object(rules) => rules.kinds_at(path),
            Self::List(inner) => {
                let (index, tail) = path
                    .split_once('.')
                    .map_or((path, None), |(index, tail)| (index, Some(tail)));
                if !is_list_index(index) {
                    return (ValueKind::Raw, ValueKind::Raw);
                }
                match tail {
                    None => item_kinds,
                    Some(tail) => inner.kinds_at(tail, (ValueKind::Raw, ValueKind::Raw)),
                }
            }
            Self::Map(inner) => {
                let (_key, tail) = path
                    .split_once('.')
                    .map_or((path, None), |(key, tail)| (key, Some(tail)));
                match tail {
                    None => item_kinds,
                    Some(tail) => inner.kinds_at(tail, (ValueKind::Raw, ValueKind::Raw)),
                }
            }
            Self::Values(_) | Self::Password => (ValueKind::Raw, ValueKind::Raw),
        }
    }

    fn label_for(&self, path: &str, item_label: Option<&str>) -> Option<String> {
        match self {
            Self::Nullable(inner) | Self::And(_, inner) => inner.label_for(path, item_label),
            Self::Object(rules) => rules.label_for(path),
            Self::List(inner) => {
                let (index, child) = path
                    .split_once('.')
                    .map_or((path, None), |(index, child)| (index, Some(child)));
                if !is_list_index(index) {
                    return None;
                }
                match child {
                    None => item_label.map(str::to_owned),
                    Some(child) => inner.label_for(child, None),
                }
            }
            Self::Map(inner) => {
                let (_key, child) = path
                    .split_once('.')
                    .map_or((path, None), |(key, child)| (key, Some(child)));
                match child {
                    None => item_label.map(str::to_owned),
                    Some(child) => inner.label_for(child, None),
                }
            }
            Self::Values(_) | Self::Password => None,
        }
    }
}

fn push_field_segments(segments: &mut Vec<String>, name: &str) {
    if name.contains('.') {
        segments.extend(name.split('.').map(str::to_owned));
    } else {
        segments.push(name.to_owned());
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
        if presentation.label.is_some() || presentation.invalid.is_some() {
            self.presentations.insert(path.to_owned(), presentation.clone());
        }
    }

    /// Reject a segment path with the `invalid` message, after the rules ran.
    pub(crate) fn reject(&mut self, segments: &[String]) {
        let path = segments.join(".");
        let presentation = self.presentations.get(&path).cloned().unwrap_or_default();
        add_error(
            &mut self.errors,
            &path,
            Message::rule("invalid").render(&path, &presentation, None),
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

fn strip_failed_lenient<'a>(
    input: &mut InputObject,
    rules: &Rules,
    lenient: Lenient,
    paths: impl Iterator<Item = &'a String>,
) -> bool {
    let mut removed = false;
    for path in paths {
        let root = path.split('.').next().unwrap_or_default();
        if lenient.contains(rules, root) {
            for name in rules.names(root) {
                if input.shift_remove(name).is_some() {
                    removed = true;
                }
            }
        }
    }
    removed
}

fn child_path(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}.{name}")
    }
}

/// Whether `key` is a canonical base-10 non-negative list index (no leading zeros or signs).
pub(super) fn is_list_index(key: &str) -> bool {
    match key.as_bytes() {
        [b'0'] => true,
        [b'1'..=b'9', rest @ ..] if rest.iter().all(u8::is_ascii_digit) => key.parse::<usize>().is_ok(),
        _ => false,
    }
}

fn list_item<'a>(value: &'a InputValue, index: &str) -> Option<&'a InputValue> {
    if !is_list_index(index) {
        return None;
    }
    match value {
        InputValue::Array(items) => items.get(index.parse::<usize>().ok()?),
        InputValue::Object(items) if items.keys().all(|key| is_list_index(key)) => items.get(index),
        _ => None,
    }
}

/// The entries that a list's item rules check: an array, or an object whose keys are all canonical
/// list indexes.
fn list_entries(value: &InputValue) -> Option<Vec<(String, &InputValue)>> {
    match value {
        InputValue::Array(items) => Some(array_entries(items)),
        InputValue::Object(items) if items.keys().all(|key| is_list_index(key)) => Some(object_entries(items)),
        _ => None,
    }
}

fn array_entries(items: &[InputValue]) -> Vec<(String, &InputValue)> {
    items
        .iter()
        .enumerate()
        .map(|(index, item)| (index.to_string(), item))
        .collect()
}

fn object_entries(items: &InputObject) -> Vec<(String, &InputValue)> {
    items.iter().map(|(key, value)| (key.clone(), value)).collect()
}

fn shape_message(value: &InputValue) -> Message {
    if value.is_null() {
        Message::rule("required")
    } else {
        Message::rule("array").implied_by_type()
    }
}

async fn validate_rules(
    rules: &[Rule],
    nullable: bool,
    field: &Field<'_>,
    validation: &mut Validation,
) -> crate::Result<bool> {
    let bail = rules.iter().any(Rule::is_bail);
    for rule in rules {
        if !rule.implicit() && skips_ordinary_rules(field.value, nullable) {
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

fn skips_ordinary_rules(value: Option<&InputValue>, nullable: bool) -> bool {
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
