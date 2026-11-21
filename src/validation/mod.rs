//! Validation for the input that requests submit.
//!
//! Every form and API endpoint receives input you can't trust. This module lets you describe that
//! input as a struct with rules on its fields, derive [`Validate`] for it, and take [`Valid<T>`] in a
//! handler, which runs the handler only when the input passes. Failed input gets a `422` for JSON
//! requests and a redirect back with errors and old input for browser forms. [`Rule`] lists the
//! built-in rules, [`ValidationRule`] lets you write your own, and [`Rules`] builds rules at runtime.
//! The [validation guide](https://github.com/laravel/rust-framework/blob/1.x/docs/validation.md)
//! walks through each step.
//!
//! ```no_run
//! use laravel::validation::{Valid, Validate};
//! use serde::Deserialize;
//!
//! #[derive(Deserialize, Validate)]
//! #[validate(anyone)]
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
//!
//! # Input
//!
//! [`Valid`] reads the query string and the request body, after input middleware such as
//! `TrimStrings` and `ConvertEmptyStringsToNull` have run. Rules inspect the submitted values before
//! serde defaults fill in missing fields, so `accepted` on a `#[serde(default)]` checkbox fails when
//! the box is unchecked. Decoding errors and rule errors are reported together, so a bad type in one
//! field doesn't hide a rule error in another. Validation stops once 1,000 fields have failed, so the
//! errors for a huge list of bad items name only the first items.
//!
//! The derive supports named structs and serde's `rename`, `rename_all`, `alias`, `default`, and
//! `skip`. It recognizes `String`, `Option`, `Vec`, [`Sometimes`], and [`Password`](crate::hash::Password)
//! fields by their written type, so type aliases, `flatten`, and `deserialize_with` need a manual
//! [`Validate`] implementation. Field names can't contain dots, which mean nesting in rule paths. Serde's
//! `untagged` and `flatten` buffering may convert numbers through floating point before a
//! [`Decimal`](crate::numeric::Decimal) field sees them, so send quoted decimal strings on those paths.
//!
//! # Field references
//!
//! Rules that name another field, such as `required_if`, `gte`, and `after`, resolve it relative to
//! the object that declares the rule, so in a list of objects they stay within the same entry.
//! Dotted names reach into children, and wildcards don't expand. In `#[validate(...)]`, name fields
//! by their Rust names: the derive resolves each name to the field's input name, after serde renames,
//! and a name that isn't a field of the struct doesn't compile. [`Rules`] built by hand name fields
//! by their input names. `required_if` does
//! nothing when the referenced field is missing, while other value conditions treat a missing
//! reference as null. Numeric and date comparisons fail when the reference is missing, null, or
//! malformed.
//!
//! # Old input
//!
//! When a failed validation or [`invalid!`] redirects back, old input leaves out the top-level
//! `password`, `password_confirmation`, and `current_password` fields, uploaded files, and every
//! `Password` field of the validated type at any depth, together with its `_confirmation` field.
//! [`Redirect::with_input`](crate::http::Redirect::with_input) doesn't know the validated type, so it
//! leaves out only the named fields.
//!
//! # Rules that read the request
//!
//! These rules read the request:
//!
//! - `unique` with `ignore = user` or `ignore = route::<Team>("team")`.
//! - `unique` and `exists` with a `filter` that reads `route::<Project>("project")`.
//! - `current_password`.
//! - The file rules.
//!
//! [`Rules::validate`] has no request, so these rules fail there with a `500`. `ignore = user` and
//! `current_password` read the session guard's user, so on a route with neither a session nor a
//! request guard they fail with a `500` that names the fix.

#[cfg(feature = "database")]
mod database;

#[doc(hidden)]
pub use laravel_http::validation::invalid;
#[cfg(feature = "database")]
pub(crate) use laravel_http::validation::*;
#[doc(inline)]
pub use laravel_http::validation::{
    Field, IntoRules, InvalidInput, Message, Number, Rule, RuleError, RuleValue, Rules, Sometimes, Valid, ValidRequest,
    Validate, ValidatesRequest, ValidationError, ValidationRule, regex,
};

#[doc(hidden)]
#[cfg(feature = "database")]
pub use self::database::{__exists_field, __unique_field, DatabaseColumns};
#[cfg(feature = "database")]
pub use self::database::{DatabaseRules, Exists, Unique};

#[doc(hidden)]
pub mod __private {
    pub use laravel_http::validation::__private::{Children, UnvalidatedChildren, ValidatedChildren, serde, value};

    #[cfg(feature = "database")]
    pub use super::database::{RouteCondition, route_key};
}
