use std::fmt;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use super::decoded::{Decoded, Project, ProjectContext};
use super::{Rules, Validate};
use crate::format::Formatter;
use crate::http::input::InputValue;
use crate::numeric::Decimal;

pub(super) const LOCALIZED_DECIMAL_NEWTYPE: &str = "laravel::validation::LocalizedDecimal";

/// A decimal submitted using the current locale's symbols and grouping conventions.
///
/// Use [`Decimal`] for canonical strings from `<input type="number">` or JavaScript clients.
/// In German, localized `"1.500"` means `1500`, while canonical `"1.500"` means the decimal
/// `1.500`; localized `"1.5"` is invalid. ASCII digits and the locale's selected digits are
/// accepted, but separators must follow the locale. Presentation grouping options do not
/// change parsing. Thai locales using Latin digits additionally accept Thai digits (`๐–๙`),
/// including mixed Thai/ASCII input; another selected system, such as `th-u-nu-arab`, does not
/// receive this additional acceptance.
///
/// Use this type on forms that collect localized text. Strings use [`crate::lang::locale`]; JSON numbers keep
/// their canonical decimal interpretation. The locale must be selected before decoding input.
/// Serialization always produces a canonical decimal string, independent of locale.
///
/// ```no_run
/// use laravel::validation::LocalizedDecimal;
/// #[laravel::input]
/// #[validate(anyone)]
/// struct Invoice {
///     #[validate(required, decimal(2), min_value(0))]
///     amount: LocalizedDecimal,
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct LocalizedDecimal(Decimal);

impl LocalizedDecimal {
    /// Returns the exact canonical decimal.
    #[must_use]
    pub fn into_inner(self) -> Decimal {
        self.0
    }
}

impl From<Decimal> for LocalizedDecimal {
    fn from(value: Decimal) -> Self {
        Self(value)
    }
}

impl AsRef<Decimal> for LocalizedDecimal {
    fn as_ref(&self) -> &Decimal {
        &self.0
    }
}

impl<'de> Deserialize<'de> for LocalizedDecimal {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct LocalizedVisitor;
        impl<'de> Visitor<'de> for LocalizedVisitor {
            type Value = LocalizedDecimal;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a localized decimal string or a JSON number")
            }
            // The framework's decoder validates the original input and supplies exact canonical
            // text here. It never routes a JSON number through a floating-point visitor.
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                value.parse().map(LocalizedDecimal).map_err(E::custom)
            }
            fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
                self.visit_str(&value)
            }
            fn visit_newtype_struct<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
                deserializer.deserialize_any(SubmittedDecimal)
            }
        }
        deserializer.deserialize_newtype_struct(LOCALIZED_DECIMAL_NEWTYPE, LocalizedVisitor)
    }
}

impl Project for LocalizedDecimal {
    fn project<'a>(&'a self, _: Option<&'a InputValue>, _: &str, _: &ProjectContext) -> Decoded<'a> {
        Decoded::LocalizedDecimal(self.0.clone())
    }
}

impl Validate for LocalizedDecimal {
    fn declared_rules() -> Rules {
        Rules::new()
    }
    fn __schema() -> super::Schema {
        super::Schema::Values(Vec::new())
    }
}

// Use a visitor rather than buffering into serde_json::Value: Value recognizes its private
// number-map representation before Decimal can apply the framework's untrusted-object guard.
struct SubmittedDecimal;

impl<'de> Visitor<'de> for SubmittedDecimal {
    type Value = LocalizedDecimal;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a localized decimal string or a JSON number")
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<Self::Value, E> {
        Formatter::current()
            .and_then(|f| f.parse_number(text))
            .map(LocalizedDecimal)
            .map_err(E::custom)
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
        Ok(LocalizedDecimal(Decimal::from(value)))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
        Ok(LocalizedDecimal(Decimal::from(value)))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
        Decimal::try_from(value).map(LocalizedDecimal).map_err(E::custom)
    }

    fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        Decimal::deserialize(de::value::MapAccessDeserializer::new(map)).map(LocalizedDecimal)
    }
}
