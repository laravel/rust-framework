use std::borrow::Cow;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use futures_util::future::BoxFuture;

use serde_json::Value;

use super::{Field, Number, RuleError, ValidationRule};

/// A built-in or custom input validation rule.
///
/// ```
/// use laravel::validation::{Rule, Rules};
/// let rules = Rules::new()
///     .field("username", [Rule::Required, Rule::Ascii, Rule::AlphaDash, Rule::MinLength(3)])
///     .field("terms", [Rule::Accepted])
///     .nullable("address")
///     .field("address", [Rule::required_unless("delivery", "pickup")])
///     .field("delivery", [Rule::one_of(["ship", "pickup"])]);
/// ```
#[derive(Clone, Debug)]
pub enum Rule {
    /// Stop this field and its children after its first validation failure.
    /// Its position in the rule list does not affect when it takes effect.
    Bail,
    /// Require a present, non-null, nonempty value. Zero and false are valid.
    Required,
    /// Require a string without coercing other values.
    String,
    /// Limit a string's Unicode scalar count, inclusively.
    MaxLength(usize),
    /// Require a number greater than or equal to this bound.
    MinValue(Number),
    /// Require a number less than or equal to this bound.
    MaxValue(Number),
    /// Require a number within an inclusive interval.
    Between {
        /// The lower numeric bound.
        min: Number,
        /// The upper numeric bound.
        max: Number,
    },
    /// Require exactly this many written decimal places in a numeric value.
    ///
    /// Prefer [`Rule::decimal`] to construct this rule.
    Decimal(usize),
    /// Require a number of written decimal places in this inclusive range.
    ///
    /// Prefer [`Rule::decimal_between`] to construct this rule.
    DecimalBetween(usize, usize),
    /// Require an exact multiple of this number. Zero and nonfinite divisors fail validation.
    ///
    /// Prefer [`Rule::multiple_of`] to construct this rule.
    MultipleOf(Number),
    /// Require a number greater than another field, relative to the current object.
    Gt(String),
    /// Require a number greater than or equal to another field, relative to the current object.
    Gte(String),
    /// Require a number less than another field, relative to the current object.
    Lt(String),
    /// Require a number less than or equal to another field, relative to the current object.
    Lte(String),
    /// Require a real calendar date in `YYYY-MM-DD`, with a year from 0001 through 9999.
    ///
    /// The rule checks submitted text. Serde can then decode it into a Jiff date.
    ///
    /// ```
    /// use laravel::validation::Validate;
    /// #[derive(serde::Deserialize, Validate)]
    /// struct Booking {
    ///     #[validate(required, date)]
    ///     starts_on: laravel::time::civil::Date,
    /// }
    /// ```
    Date,
    /// Require an RFC 3339 timestamp with seconds and an explicit UTC offset.
    ///
    /// Accepts four-digit years and up to nine fractional second digits, within Jiff's timestamp range.
    /// Leap seconds are rejected. Serde can decode the text into a Jiff timestamp.
    ///
    /// ```
    /// use laravel::validation::Validate;
    /// #[derive(serde::Deserialize, Validate)]
    /// struct Appointment {
    ///     #[validate(required, datetime)]
    ///     starts_at: laravel::time::Timestamp,
    /// }
    /// ```
    DateTime,
    /// Require an IANA timezone name in Jiff's database: the system's, or the bundled copy without one.
    /// Includes aliases and `UTC`; numeric offsets and POSIX timezone expressions fail.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("timezone", [Rule::Required, Rule::Timezone]);
    /// ```
    Timezone,
    /// Require a date or timestamp equal to another field of the same kind.
    /// Timestamps compare instants at nanosecond precision, regardless of their written offsets.
    DateEquals(String),
    /// Require text matching one of these Jiff strftime formats exactly.
    /// Prefer [`Rule::date_format`] to check the formats before use.
    DateFormat(Vec<String>),
    /// Require a date or timestamp after another field of the same kind, relative to the current object.
    After(String),
    /// Require a date or timestamp on or after another field of the same kind, relative to the current object.
    AfterOrEqual(String),
    /// Require a date or timestamp before another field of the same kind, relative to the current object.
    Before(String),
    /// Require a date or timestamp on or before another field of the same kind, relative to the current object.
    BeforeOrEqual(String),
    /// Require at least this many entries in an array or object.
    MinItems(usize),
    /// Allow at most this many entries in an array or object.
    MaxItems(usize),
    /// Require a collection with consecutive keys starting at zero, in submitted order.
    /// Arrays and empty objects pass; numeric object keys must use canonical decimal text.
    ///
    /// ```
    /// use laravel::validation::Validate;
    /// #[derive(serde::Deserialize, Validate)]
    /// struct Tags {
    ///     #[validate(list, each(required))]
    ///     tags: Vec<String>,
    /// }
    /// ```
    List,
    /// Allow only the configured literal collection keys.
    /// Object keys are compared exactly; array indices use decimal strings.
    AllowedKeys(Vec<String>),
    /// Require every configured literal collection key to exist, regardless of its value.
    /// Does not require the field itself to be present; combine with [`Rule::Required`].
    RequiredKeys(Vec<String>),
    /// Require every configured value to appear in an array or object's values.
    /// Uses strict submitted JSON equality, ignoring object key order.
    Contains(Vec<Value>),
    /// Reject any configured value appearing in an array or object's values.
    /// Uses strict submitted JSON equality, ignoring object key order.
    DoesntContain(Vec<Value>),
    /// Require strictly distinct submitted values in a collection.
    /// Comparison is case-sensitive and does not coerce strings or numbers.
    Distinct,
    /// Require a filled value when another field matches the configured value.
    RequiredIf {
        /// Another input path, relative to the current object.
        field: String,
        /// The value that activates this rule.
        value: Value,
    },
    /// Require a filled value when any of the other fields is filled.
    RequiredWith(Vec<String>),
    /// Reject a filled value when another field matches the configured value.
    ProhibitedIf {
        /// Another input path, relative to the current object.
        field: String,
        /// The value that activates this rule.
        value: Value,
    },
    /// Require the same submitted value in `<name>_confirmation`.
    Confirmed,
    /// Require a nonempty value if this field is submitted.
    Filled,
    /// Require this field to be submitted, including null or empty values.
    Present,
    /// Require this field to be absent.
    Missing,
    /// Require an absent or empty value.
    Prohibited,
    /// Require yes, on, 1, true, or their accepted string representations.
    Accepted,
    /// Require no, off, 0, false, or their declined string representations.
    Declined,
    /// Require a string containing only ASCII bytes.
    Ascii,
    /// Require a string containing only Unicode letters and combining marks.
    Alpha,
    /// Require Unicode letters, marks, numbers, dashes, or underscores.
    AlphaDash,
    /// Require Unicode letters, marks, or numbers.
    AlphaNum,
    /// Require a lowercase string.
    Lowercase,
    /// Require an uppercase string.
    Uppercase,
    /// Require a single email address, including international local parts and domains.
    ///
    /// Display names, comments, domain literals and control characters are rejected.
    /// The local part permits 64 UTF-8 bytes; the full address permits 254 bytes
    /// after converting its domain to ASCII for checking. Input is preserved.
    Email,
    /// Require an absolute HTTP or HTTPS URL with an explicit scheme and host.
    Url,
    /// Require an absolute URL with one of these schemes and a host.
    ///
    /// Prefer [`Rule::url`] to configure the schemes.
    UrlSchemes(Vec<String>),
    /// Require a hexadecimal color with 3, 4, 6, or 8 digits after the hash.
    HexColor,
    /// Require an IPv4 or IPv6 address.
    Ip,
    /// Require an IPv4 address.
    Ipv4,
    /// Require an IPv6 address.
    Ipv6,
    /// Require a MAC address with colon, hyphen, or dotted group separators.
    MacAddress,
    /// Require valid JSON text.
    Json,
    /// Require a canonical UUID, including nil and max UUIDs.
    Uuid,
    /// Require a canonical UUID of this version, from 1 through 8, or 0 for nil.
    /// Invalid version numbers fail validation. Prefer [`Rule::uuid`].
    UuidVersion(u8),
    /// Require a canonical ULID, case-insensitively.
    Ulid,
    /// Require a string or number whose text matches a compiled Rust regex.
    /// Prefer [`Rule::regex`] to compile a pattern.
    Regex(regex::Regex),
    /// Require a string or number whose text does not match a compiled Rust regex.
    /// Prefer [`Rule::not_regex`] to compile a pattern.
    NotRegex(regex::Regex),
    /// Require a string in canonical padded Base64 encoding.
    Base64,
    /// Require at least this many Unicode scalar values in a string.
    MinLength(usize),
    /// Require exactly this many ASCII digits.
    Digits(usize),
    /// Require at least this many ASCII digits.
    MinDigits(usize),
    /// Allow at most this many ASCII digits.
    MaxDigits(usize),
    /// Require a nonempty value when all referenced fields are nonempty.
    RequiredWithAll(Vec<String>),
    /// Require a nonempty value when any referenced field is empty or absent.
    RequiredWithout(Vec<String>),
    /// Require a nonempty value when all referenced fields are empty or absent.
    RequiredWithoutAll(Vec<String>),
    /// Require presence when any referenced field is submitted.
    PresentWith(Vec<String>),
    /// Require presence when all referenced fields are submitted.
    PresentWithAll(Vec<String>),
    /// Require absence when any referenced field is submitted.
    MissingWith(Vec<String>),
    /// Require absence when all referenced fields are submitted.
    MissingWithAll(Vec<String>),
    /// Require referenced fields to be empty when this field is nonempty.
    Prohibits(Vec<String>),
    /// Require one of these prefixes.
    StartsWith(Vec<String>),
    /// Require one of these suffixes.
    EndsWith(Vec<String>),
    /// Reject these prefixes.
    DoesntStartWith(Vec<String>),
    /// Reject these suffixes.
    DoesntEndWith(Vec<String>),
    /// Require a scalar whose text representation is one of these choices.
    OneOf(Vec<String>),
    /// Reject scalars whose text representation is one of these choices.
    NotOneOf(Vec<String>),
    /// Require a nonempty value when another field is accepted.
    RequiredIfAccepted(String),
    /// Require a nonempty value when another field is declined.
    RequiredIfDeclined(String),
    /// Require an empty value when another field is accepted.
    ProhibitedIfAccepted(String),
    /// Require an empty value when another field is declined.
    ProhibitedIfDeclined(String),
    /// Require the same submitted value as another field.
    Same(String),
    /// Require a different submitted value from another field.
    Different(String),
    /// Require acceptance when another field matches.
    AcceptedIf {
        /// Another input path, relative to the current object.
        field: String,
        /// The comparison value.
        value: Value,
    },
    /// Require decline when another field matches.
    DeclinedIf {
        /// Another input path, relative to the current object.
        field: String,
        /// The comparison value.
        value: Value,
    },
    /// Require presence when another field matches.
    PresentIf {
        /// Another input path, relative to the current object.
        field: String,
        /// The comparison value.
        value: Value,
    },
    /// Require presence unless another field matches.
    PresentUnless {
        /// Another input path, relative to the current object.
        field: String,
        /// The comparison value.
        value: Value,
    },
    /// Require absence when another field matches.
    MissingIf {
        /// Another input path, relative to the current object.
        field: String,
        /// The comparison value.
        value: Value,
    },
    /// Require absence unless another field matches.
    MissingUnless {
        /// Another input path, relative to the current object.
        field: String,
        /// The comparison value.
        value: Value,
    },
    /// Require a nonempty value unless another field matches.
    RequiredUnless {
        /// Another input path, relative to the current object.
        field: String,
        /// The comparison value.
        value: Value,
    },
    /// Require an empty value unless another field matches.
    ProhibitedUnless {
        /// Another input path, relative to the current object.
        field: String,
        /// The comparison value.
        value: Value,
    },
    /// Require an inclusive range of ASCII digit counts.
    DigitsBetween(usize, usize),
    /// A rule supplied by an application or package. Use [`Rule::custom`].
    Custom(CustomRule),
}

impl Rule {
    /// Require a canonical UUID of this version (1 through 8), or 0 for nil.
    /// Other version numbers fail validation without panicking.
    ///
    /// ```
    /// use laravel::validation::{Rule, Validate};
    /// #[derive(serde::Deserialize, Validate)]
    /// struct Account {
    ///     #[validate(required, uuid = 7)]
    ///     id: uuid::Uuid,
    /// }
    /// let rule = Rule::uuid(7);
    /// ```
    pub fn uuid(version: u8) -> Self {
        Self::UuidVersion(version)
    }

    /// Compile a Rust regex that must match submitted string or numeric text.
    /// Matches may occur anywhere; use anchors to require a whole-value match.
    /// Retain or clone the rule to reuse the compiled pattern.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("code", [Rule::regex(r"\A[A-Z]{3}-[0-9]{4}\z")?]);
    /// # Ok::<(), regex::Error>(())
    /// ```
    ///
    /// Invalid derive patterns fail compilation:
    ///
    /// ```compile_fail
    /// #[derive(laravel::validation::Validate)]
    /// struct Input {
    ///     #[validate(regex = "[")]
    ///     code: String,
    /// }
    /// ```
    ///
    /// # Errors
    /// Returns the regex compilation error for invalid or unsupported patterns.
    pub fn regex(pattern: impl AsRef<str>) -> Result<Self, regex::Error> {
        regex::Regex::new(pattern.as_ref()).map(Self::Regex)
    }

    /// Compile a Rust regex that must not match submitted string or numeric text.
    /// Non-string, non-numeric values fail even when the pattern does not match.
    ///
    /// ```
    /// use laravel::validation::Rule;
    /// let rule = Rule::not_regex(r"(?i)admin|root")?;
    /// # Ok::<(), regex::Error>(())
    /// ```
    ///
    /// # Errors
    /// Returns the regex compilation error for invalid or unsupported patterns.
    pub fn not_regex(pattern: impl AsRef<str>) -> Result<Self, regex::Error> {
        regex::Regex::new(pattern.as_ref()).map(Self::NotRegex)
    }

    /// Require this field when another field matches a value.
    ///
    /// String values match exactly. Boolean and numeric expectations also
    /// accept input that the request decoder can read as that scalar type.
    ///
    /// ```
    /// # async fn example() {
    /// use laravel::validation::{Rule, Rules};
    /// use serde_json::json;
    /// let rules = Rules::new().nullable("address")
    ///     .field("address", [Rule::required_if("delivery", "ship")]);
    /// assert!(rules.validate(json!({"delivery":"ship"}).as_object().unwrap()).await.is_err());
    /// # }
    /// ```
    pub fn required_if(field: impl Into<String>, value: impl Into<Value>) -> Self {
        Self::RequiredIf {
            field: field.into(),
            value: value.into(),
        }
    }

    /// Require this field when any of the named fields contains a nonempty value.
    pub fn required_with(fields: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::RequiredWith(fields.into_iter().map(Into::into).collect())
    }

    /// Reject a nonempty value when another field matches a value.
    /// Comparison follows [`Rule::required_if`].
    pub fn prohibited_if(field: impl Into<String>, value: impl Into<Value>) -> Self {
        Self::ProhibitedIf {
            field: field.into(),
            value: value.into(),
        }
    }

    /// Require acceptance when another field matches. Comparison follows [`Rule::required_if`].
    pub fn accepted_if(field: impl Into<String>, value: impl Into<Value>) -> Self {
        Self::AcceptedIf {
            field: field.into(),
            value: value.into(),
        }
    }

    /// Require decline when another field matches. Comparison follows [`Rule::required_if`].
    pub fn declined_if(field: impl Into<String>, value: impl Into<Value>) -> Self {
        Self::DeclinedIf {
            field: field.into(),
            value: value.into(),
        }
    }

    /// Require presence when another field matches. Comparison follows [`Rule::required_if`].
    pub fn present_if(field: impl Into<String>, value: impl Into<Value>) -> Self {
        Self::PresentIf {
            field: field.into(),
            value: value.into(),
        }
    }

    /// Require presence unless another field matches. Comparison follows [`Rule::required_if`].
    pub fn present_unless(field: impl Into<String>, value: impl Into<Value>) -> Self {
        Self::PresentUnless {
            field: field.into(),
            value: value.into(),
        }
    }

    /// Require absence when another field matches. Comparison follows [`Rule::required_if`].
    pub fn missing_if(field: impl Into<String>, value: impl Into<Value>) -> Self {
        Self::MissingIf {
            field: field.into(),
            value: value.into(),
        }
    }

    /// Require absence unless another field matches. Comparison follows [`Rule::required_if`].
    pub fn missing_unless(field: impl Into<String>, value: impl Into<Value>) -> Self {
        Self::MissingUnless {
            field: field.into(),
            value: value.into(),
        }
    }

    /// Require a nonempty value unless another field matches. Comparison follows [`Rule::required_if`].
    pub fn required_unless(field: impl Into<String>, value: impl Into<Value>) -> Self {
        Self::RequiredUnless {
            field: field.into(),
            value: value.into(),
        }
    }

    /// Require an empty value unless another field matches. Comparison follows [`Rule::required_if`].
    pub fn prohibited_unless(field: impl Into<String>, value: impl Into<Value>) -> Self {
        Self::ProhibitedUnless {
            field: field.into(),
            value: value.into(),
        }
    }

    /// Require a nonempty value when all referenced fields are nonempty.
    pub fn required_with_all(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::RequiredWithAll(values.into_iter().map(Into::into).collect())
    }

    /// Require a nonempty value when any referenced field is empty or absent.
    pub fn required_without(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::RequiredWithout(values.into_iter().map(Into::into).collect())
    }

    /// Require a nonempty value when all referenced fields are empty or absent.
    pub fn required_without_all(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::RequiredWithoutAll(values.into_iter().map(Into::into).collect())
    }

    /// Require presence when any referenced field is submitted.
    pub fn present_with(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::PresentWith(values.into_iter().map(Into::into).collect())
    }

    /// Require presence when all referenced fields are submitted.
    pub fn present_with_all(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::PresentWithAll(values.into_iter().map(Into::into).collect())
    }

    /// Require absence when any referenced field is submitted.
    pub fn missing_with(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::MissingWith(values.into_iter().map(Into::into).collect())
    }

    /// Require absence when all referenced fields are submitted.
    pub fn missing_with_all(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::MissingWithAll(values.into_iter().map(Into::into).collect())
    }

    /// Require referenced fields to be empty when this field is nonempty.
    pub fn prohibits(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::Prohibits(values.into_iter().map(Into::into).collect())
    }

    /// Require one of these prefixes.
    pub fn starts_with(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::StartsWith(values.into_iter().map(Into::into).collect())
    }

    /// Require one of these suffixes.
    pub fn ends_with(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::EndsWith(values.into_iter().map(Into::into).collect())
    }

    /// Reject these prefixes.
    pub fn doesnt_start_with(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::DoesntStartWith(values.into_iter().map(Into::into).collect())
    }

    /// Reject these suffixes.
    pub fn doesnt_end_with(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::DoesntEndWith(values.into_iter().map(Into::into).collect())
    }

    /// Require a number greater than or equal to the bound.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("quantity", [Rule::min_value(1)]);
    /// ```
    pub fn min_value(min: impl Into<Number>) -> Self {
        Self::MinValue(min.into())
    }

    /// Require a number less than or equal to the bound.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("count", [Rule::max_value(u64::MAX)]);
    /// ```
    pub fn max_value(max: impl Into<Number>) -> Self {
        Self::MaxValue(max.into())
    }

    /// Require a number within an inclusive interval.
    ///
    /// Reversed intervals and nonfinite bounds fail validation without panicking.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("rating", [Rule::between(0.0, 5.0)]);
    /// ```
    pub fn between(min: impl Into<Number>, max: impl Into<Number>) -> Self {
        Self::Between {
            min: min.into(),
            max: max.into(),
        }
    }

    /// Require exactly this many written decimal places in a numeric value.
    ///
    /// Numeric strings retain trailing zeroes. Scientific notation is rejected;
    /// JSON numbers use their decoded representation. The rule does not change the input.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules, Validate};
    /// #[derive(serde::Deserialize, Validate)]
    /// struct Product {
    ///     #[validate(required, decimal(2))]
    ///     price: String,
    /// }
    /// let rules = Rules::new().field("price", [Rule::decimal(2)]);
    /// ```
    pub fn decimal(places: usize) -> Self {
        Self::Decimal(places)
    }

    /// Require an inclusive range of written decimal places. Reversed ranges fail validation.
    ///
    /// Input handling follows [`Rule::decimal`].
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("measurement", [Rule::decimal_between(2, 4)]);
    /// ```
    pub fn decimal_between(min: usize, max: usize) -> Self {
        Self::DecimalBetween(min, max)
    }

    /// Require an exact numeric multiple of this divisor, using decimal digits without floating-point division.
    ///
    /// Negative divisors are supported. Zero and nonfinite divisors fail without panicking;
    /// zero input is a multiple of every finite nonzero divisor.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("price", [Rule::multiple_of(0.01)]);
    /// ```
    pub fn multiple_of(divisor: impl Into<Number>) -> Self {
        Self::MultipleOf(divisor.into())
    }

    /// Require a number greater than another submitted field.
    ///
    /// References are relative to the current object. Missing, null or nonnumeric
    /// references fail the comparison. Both values use their submitted decimal digits.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("maximum", [Rule::gt("minimum")]);
    /// ```
    pub fn gt(field: impl Into<String>) -> Self {
        Self::Gt(field.into())
    }

    /// Require a number greater than or equal to another submitted field.
    ///
    /// Reference resolution and numeric comparison follow [`Rule::gt`].
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("maximum", [Rule::gte("minimum")]);
    /// ```
    pub fn gte(field: impl Into<String>) -> Self {
        Self::Gte(field.into())
    }

    /// Require a number less than another submitted field.
    ///
    /// Reference resolution and numeric comparison follow [`Rule::gt`].
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("discount", [Rule::lt("price")]);
    /// ```
    pub fn lt(field: impl Into<String>) -> Self {
        Self::Lt(field.into())
    }

    /// Require a number less than or equal to another submitted field.
    ///
    /// Reference resolution and numeric comparison follow [`Rule::gt`].
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("discount", [Rule::lte("price")]);
    /// ```
    pub fn lte(field: impl Into<String>) -> Self {
        Self::Lte(field.into())
    }

    /// Require a date or timestamp after another submitted field of the same kind.
    ///
    /// Both values must be calendar dates accepted by [`Rule::Date`] or timestamps
    /// accepted by [`Rule::DateTime`]. Timestamps compare instants at nanosecond precision.
    /// Calendar dates and timestamps cannot be mixed.
    /// References are relative to the current object. Missing, null or malformed
    /// references fail the comparison; arguments always name fields, never literal dates.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("ends_on", [Rule::after("starts_on")]);
    /// ```
    pub fn after(field: impl Into<String>) -> Self {
        Self::After(field.into())
    }

    /// Require a date or timestamp equal to another submitted field of the same kind.
    ///
    /// References follow [`Rule::after`]. Missing, malformed or mixed-kind references fail.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("confirmed_at", [Rule::date_equals("starts_at")]);
    /// ```
    pub fn date_equals(field: impl Into<String>) -> Self {
        Self::DateEquals(field.into())
    }

    /// Require submitted text to match one of these Jiff strftime formats exactly.
    ///
    /// Each format must describe a complete calendar date or a civil time with an hour.
    /// Date and time components are validated, then formatting must reproduce the original text.
    /// Alternate formats do not change serde's decoding; use a `String` field and parse it afterward.
    ///
    /// # Errors
    ///
    /// Returns an error for an empty list, invalid directives, incomplete dates or formats
    /// that cannot be parsed, such as timezone abbreviations (`%Z`).
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("birthday", [Rule::date_format(["%d/%m/%Y", "%Y-%m-%d"])?]);
    /// # Ok::<(), laravel::time::Error>(())
    /// ```
    pub fn date_format(formats: impl IntoIterator<Item = impl Into<String>>) -> Result<Self, jiff::Error> {
        let formats: Vec<String> = formats.into_iter().map(Into::into).collect();
        if formats.is_empty() {
            return Err(jiff::Error::from_args(format_args!(
                "expected at least one date format"
            )));
        }
        for format in &formats {
            let sample = jiff::fmt::strtime::format(format, jiff::Timestamp::UNIX_EPOCH)?;
            super::dates::formatted(format, &sample)?;
        }
        Ok(Self::DateFormat(formats))
    }

    /// Require a date or timestamp on or after another submitted field of the same kind.
    ///
    /// Parsing and reference resolution follow [`Rule::after`].
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("ends_on", [Rule::after_or_equal("starts_on")]);
    /// ```
    pub fn after_or_equal(field: impl Into<String>) -> Self {
        Self::AfterOrEqual(field.into())
    }

    /// Require a date or timestamp before another submitted field of the same kind.
    ///
    /// Parsing and reference resolution follow [`Rule::after`].
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("starts_on", [Rule::before("ends_on")]);
    /// ```
    pub fn before(field: impl Into<String>) -> Self {
        Self::Before(field.into())
    }

    /// Require a date or timestamp on or before another submitted field of the same kind.
    ///
    /// Parsing and reference resolution follow [`Rule::after`].
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("starts_on", [Rule::before_or_equal("ends_on")]);
    /// ```
    pub fn before_or_equal(field: impl Into<String>) -> Self {
        Self::BeforeOrEqual(field.into())
    }

    /// Require an absolute URL with one of the configured schemes and a host.
    ///
    /// Scheme comparisons are case-insensitive. An empty list accepts no URLs.
    /// The submitted string is preserved; malformed syntax is not repaired.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new()
    ///     .field("email", [Rule::Email])
    ///     .field("website", [Rule::Url])
    ///     .field("callback", [Rule::url(["https"])]);
    /// ```
    pub fn url(schemes: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::UrlSchemes(schemes.into_iter().map(Into::into).collect())
    }

    /// Allow only these literal keys in a submitted object or array.
    ///
    /// Keys containing dots or asterisks are ordinary names, not paths or wildcards.
    /// Array indices use canonical decimal strings. An empty allowlist accepts only
    /// empty collections. Custom messages can use `:values` and `:unexpected`.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("preferences", [Rule::allowed_keys(["theme", "locale"])]);
    /// ```
    pub fn allowed_keys(keys: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::AllowedKeys(keys.into_iter().map(Into::into).collect())
    }

    /// Require these literal keys to exist in a submitted object or array.
    ///
    /// Null and blank values still count as present keys. Comparison follows
    /// [`Rule::allowed_keys`]. An empty requirement list accepts any collection.
    /// This ordinary rule skips missing fields; use [`Rule::Required`] to require the field.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("preferences", [Rule::Required, Rule::required_keys(["theme"])]);
    /// ```
    pub fn required_keys(keys: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::RequiredKeys(keys.into_iter().map(Into::into).collect())
    }

    /// Require every configured value to appear in a submitted collection.
    ///
    /// Comparisons are case-sensitive and preserve JSON types: `1`, `1.0` and `"1"`
    /// differ. Object key order is ignored. Duplicate requirements need only one match.
    /// An empty requirement list accepts any array or object.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("roles", [Rule::contains(["editor", "reviewer"])]);
    /// let numbers = Rules::new().field("values", [Rule::contains([1, 2])]);
    /// ```
    pub fn contains(values: impl IntoIterator<Item = impl Into<Value>>) -> Self {
        Self::Contains(values.into_iter().map(Into::into).collect())
    }

    /// Reject any configured value appearing in a submitted collection.
    ///
    /// Comparisons follow [`Rule::contains`]. An empty forbidden list accepts any
    /// array or object. Object keys are not compared.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("roles", [Rule::doesnt_contain(["admin", "root"])]);
    /// ```
    pub fn doesnt_contain(values: impl IntoIterator<Item = impl Into<Value>>) -> Self {
        Self::DoesntContain(values.into_iter().map(Into::into).collect())
    }

    /// Require a scalar whose text representation is one of these choices.
    pub fn one_of(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::OneOf(values.into_iter().map(Into::into).collect())
    }

    /// Reject scalars whose text representation is one of these choices.
    pub fn not_one_of(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::NotOneOf(values.into_iter().map(Into::into).collect())
    }

    /// Require a nonempty value when another field is accepted.
    pub fn required_if_accepted(field: impl Into<String>) -> Self {
        Self::RequiredIfAccepted(field.into())
    }

    /// Require a nonempty value when another field is declined.
    pub fn required_if_declined(field: impl Into<String>) -> Self {
        Self::RequiredIfDeclined(field.into())
    }

    /// Require an empty value when another field is accepted.
    pub fn prohibited_if_accepted(field: impl Into<String>) -> Self {
        Self::ProhibitedIfAccepted(field.into())
    }

    /// Require an empty value when another field is declined.
    pub fn prohibited_if_declined(field: impl Into<String>) -> Self {
        Self::ProhibitedIfDeclined(field.into())
    }

    /// Require the same submitted value as another field.
    pub fn same(field: impl Into<String>) -> Self {
        Self::Same(field.into())
    }

    /// Require a different submitted value from another field.
    pub fn different(field: impl Into<String>) -> Self {
        Self::Different(field.into())
    }

    pub(super) fn stops_on_failure(&self) -> bool {
        !matches!(self, Self::Custom(_)) && ValidationRule::implicit(self)
    }

    /// Wrap an application or package rule for use in a [`super::Rules`] builder.
    ///
    /// ```
    /// use laravel::validation::{Field, Rule, RuleError, Rules, ValidationRule};
    /// struct Available;
    /// impl ValidationRule for Available {
    ///     async fn validate(&self, _: &Field<'_>) -> Result<(), RuleError> { Ok(()) }
    /// }
    /// let rules = Rules::new().field("name", [Rule::Bail, Rule::String, Rule::custom(Available)]);
    /// ```
    pub fn custom(rule: impl ValidationRule + 'static) -> Self {
        Self::Custom(CustomRule(Arc::new(rule)))
    }
}

impl ValidationRule for Rule {
    async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
        use super::messages::Message;
        let failure = match self {
            Self::Bail => None,
            Self::String => (!field.value.is_some_and(Value::is_string)).then(|| Message::new("string")),
            Self::MaxLength(max) => match field.value.and_then(Value::as_str) {
                Some(text) => {
                    (text.chars().count() > *max).then(|| Message::new("max_length").with("max", max.to_string()))
                }
                None => Some(Message::new("string")),
            },
            Self::MinValue(_)
            | Self::MaxValue(_)
            | Self::Between { .. }
            | Self::Gt(_)
            | Self::Gte(_)
            | Self::Lt(_)
            | Self::Lte(_) => self.numeric_failure(field),
            Self::Decimal(places) => self.decimal_failure(field, *places, None),
            Self::DecimalBetween(min, max) => self.decimal_failure(field, *min, Some(*max)),
            Self::MultipleOf(divisor) => self.multiple_failure(field, divisor),
            Self::Date
            | Self::DateTime
            | Self::Timezone
            | Self::DateFormat(_)
            | Self::DateEquals(_)
            | Self::After(_)
            | Self::AfterOrEqual(_)
            | Self::Before(_)
            | Self::BeforeOrEqual(_) => self.date_failure(field),
            Self::MinItems(min) => match collection_len(field.value) {
                Some(len) => (len < *min).then(|| Message::new("min_items").with("min", min.to_string())),
                None => Some(Message::new("array")),
            },
            Self::MaxItems(max) => match collection_len(field.value) {
                Some(len) => (len > *max).then(|| Message::new("max_items").with("max", max.to_string())),
                None => Some(Message::new("array")),
            },
            Self::List => (!match field.value {
                Some(Value::Array(_)) => true,
                Some(Value::Object(items)) => items.keys().enumerate().all(|(index, key)| *key == index.to_string()),
                _ => false,
            })
            .then(|| Message::new("list")),
            Self::AllowedKeys(keys) => {
                let submitted = collection_keys(field.value);
                let unexpected: Vec<_> = submitted
                    .as_ref()
                    .map(|submitted| {
                        submitted
                            .iter()
                            .filter(|key| !keys.iter().any(|allowed| allowed == key.as_ref()))
                            .map(|key| key.as_ref())
                            .collect()
                    })
                    .unwrap_or_default();
                (submitted.is_none() || !unexpected.is_empty()).then(|| {
                    Message::new("allowed_keys")
                        .with("values", keys.join(", "))
                        .with("unexpected", unexpected.join(", "))
                })
            }
            Self::RequiredKeys(keys) => collection_keys(field.value)
                .is_none_or(|submitted| {
                    !keys
                        .iter()
                        .all(|key| submitted.iter().any(|actual| key == actual.as_ref()))
                })
                .then(|| Message::new("required_keys").with("values", keys.join(", "))),
            Self::Contains(values) => collection(field.value)
                .is_none_or(|items| {
                    !values
                        .iter()
                        .all(|value| items.iter().any(|item| JsonKey(item) == JsonKey(value)))
                })
                .then(|| Message::new("contains")),
            Self::DoesntContain(values) => collection(field.value)
                .is_none_or(|items| {
                    values
                        .iter()
                        .any(|value| items.iter().any(|item| JsonKey(item) == JsonKey(value)))
                })
                .then(|| {
                    Message::new("doesnt_contain").with(
                        "values",
                        values
                            .iter()
                            .map(|value| match value {
                                Value::String(value) => value.clone(),
                                _ => value.to_string(),
                            })
                            .collect::<Vec<_>>()
                            .join(", "),
                    )
                }),
            Self::Distinct => match collection(field.value) {
                Some(items) => {
                    let mut seen = HashSet::with_capacity(items.len());
                    items
                        .into_iter()
                        .any(|value| !seen.insert(JsonKey(value)))
                        .then(|| Message::new("distinct"))
                }
                None => Some(Message::new("array")),
            },
            Self::Confirmed => {
                let confirmation = crate::http::input::get(field.input, &format!("{}_confirmation", field.name))
                    .unwrap_or(&Value::Null);
                field
                    .value
                    .is_none_or(|value| JsonKey(value) != JsonKey(confirmation))
                    .then(|| Message::new("confirmed"))
            }
            Self::Required
            | Self::RequiredIf { .. }
            | Self::RequiredWith(_)
            | Self::ProhibitedIf { .. }
            | Self::Filled
            | Self::Present
            | Self::Missing
            | Self::Prohibited
            | Self::Accepted
            | Self::Declined
            | Self::AcceptedIf { .. }
            | Self::DeclinedIf { .. }
            | Self::PresentIf { .. }
            | Self::PresentUnless { .. }
            | Self::MissingIf { .. }
            | Self::MissingUnless { .. }
            | Self::RequiredUnless { .. }
            | Self::ProhibitedUnless { .. }
            | Self::RequiredWithAll(_)
            | Self::RequiredWithout(_)
            | Self::RequiredWithoutAll(_)
            | Self::PresentWith(_)
            | Self::PresentWithAll(_)
            | Self::MissingWith(_)
            | Self::MissingWithAll(_)
            | Self::Prohibits(_)
            | Self::RequiredIfAccepted(_)
            | Self::RequiredIfDeclined(_)
            | Self::ProhibitedIfAccepted(_)
            | Self::ProhibitedIfDeclined(_) => self.presence_failure(field),
            Self::Ascii
            | Self::Alpha
            | Self::AlphaDash
            | Self::AlphaNum
            | Self::Lowercase
            | Self::Uppercase
            | Self::Email
            | Self::Url
            | Self::UrlSchemes(_)
            | Self::HexColor
            | Self::Ip
            | Self::Ipv4
            | Self::Ipv6
            | Self::MacAddress
            | Self::Json
            | Self::Uuid
            | Self::UuidVersion(_)
            | Self::Ulid
            | Self::Regex(_)
            | Self::NotRegex(_)
            | Self::Base64
            | Self::MinLength(_)
            | Self::Digits(_)
            | Self::MinDigits(_)
            | Self::MaxDigits(_)
            | Self::StartsWith(_)
            | Self::EndsWith(_)
            | Self::DoesntStartWith(_)
            | Self::DoesntEndWith(_)
            | Self::OneOf(_)
            | Self::NotOneOf(_)
            | Self::Same(_)
            | Self::Different(_)
            | Self::DigitsBetween(..) => self.text_failure(field),
            Self::Custom(rule) => return rule.0.validate(field).await,
        };
        failure.map_or(Ok(()), |failure| Err(RuleError::invalid(field.message(&failure))))
    }

    fn implicit(&self) -> bool {
        match self {
            Self::Required
            | Self::RequiredIf { .. }
            | Self::RequiredWith(_)
            | Self::Filled
            | Self::Present
            | Self::Missing
            | Self::Accepted
            | Self::Declined
            | Self::AcceptedIf { .. }
            | Self::DeclinedIf { .. }
            | Self::PresentIf { .. }
            | Self::PresentUnless { .. }
            | Self::MissingIf { .. }
            | Self::MissingUnless { .. }
            | Self::RequiredUnless { .. }
            | Self::RequiredWithAll(_)
            | Self::RequiredWithout(_)
            | Self::RequiredWithoutAll(_)
            | Self::PresentWith(_)
            | Self::PresentWithAll(_)
            | Self::MissingWith(_)
            | Self::MissingWithAll(_)
            | Self::RequiredIfAccepted(_)
            | Self::RequiredIfDeclined(_) => true,
            Self::Custom(rule) => rule.0.implicit(),
            _ => false,
        }
    }
}

fn collection_len(value: Option<&Value>) -> Option<usize> {
    match value? {
        Value::Array(items) => Some(items.len()),
        Value::Object(items) => Some(items.len()),
        _ => None,
    }
}

fn collection_keys(value: Option<&Value>) -> Option<Vec<Cow<'_, str>>> {
    match value? {
        Value::Array(items) => Some((0..items.len()).map(|index| Cow::Owned(index.to_string())).collect()),
        Value::Object(items) => Some(items.keys().map(|key| Cow::Borrowed(key.as_str())).collect()),
        _ => None,
    }
}

fn collection(value: Option<&Value>) -> Option<Vec<&Value>> {
    match value? {
        Value::Array(items) => Some(items.iter().collect()),
        Value::Object(items) => Some(items.values().collect()),
        _ => None,
    }
}

pub(super) fn display_value(value: &Value) -> String {
    match value {
        Value::Null => "empty".to_owned(),
        Value::Array(_) | Value::Object(_) => "array".to_owned(),
        Value::String(value) => value.clone(),
        _ => value.to_string(),
    }
}

// Parse only the expected scalar type using form conversions; failed decoding never supplies a recovery value...
pub(super) fn condition_matches(actual: &Value, expected: &Value) -> bool {
    match expected {
        Value::Bool(expected) => crate::http::typed::deserialize::<bool>(actual, &[]).ok() == Some(*expected),
        Value::Number(expected) if expected.is_i64() => {
            crate::http::typed::deserialize::<i64>(actual, &[]).ok() == expected.as_i64()
        }
        Value::Number(expected) if expected.is_u64() => {
            crate::http::typed::deserialize::<u64>(actual, &[]).ok() == expected.as_u64()
        }
        Value::Number(expected) => crate::http::typed::deserialize::<f64>(actual, &[]).ok() == expected.as_f64(),
        _ => actual == expected,
    }
}

// Hash JSON objects independent of their key order, as Value's equality does...
struct JsonKey<'a>(&'a Value);

impl PartialEq for JsonKey<'_> {
    fn eq(&self, other: &Self) -> bool {
        match (self.0, other.0) {
            (Value::Number(left), Value::Number(right)) => super::numeric::same_number(left, right),
            (Value::Array(left), Value::Array(right)) => {
                left.len() == right.len()
                    && left
                        .iter()
                        .zip(right)
                        .all(|(left, right)| JsonKey(left) == JsonKey(right))
            }
            (Value::Object(left), Value::Object(right)) => {
                left.len() == right.len()
                    && left
                        .iter()
                        .all(|(key, value)| right.get(key).is_some_and(|right| JsonKey(value) == JsonKey(right)))
            }
            _ => self.0 == other.0,
        }
    }
}
impl Eq for JsonKey<'_> {}
impl Hash for JsonKey<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self.0 {
            Value::Null => 0_u8.hash(state),
            Value::Bool(value) => {
                1_u8.hash(state);
                value.hash(state);
            }
            Value::Number(value) => {
                2_u8.hash(state);
                value.is_f64().hash(state);
                match super::numeric::Decimal::parse(&value.to_string()) {
                    Some(decimal) => decimal.hash(state),
                    None => value.to_string().hash(state),
                }
            }
            Value::String(value) => {
                3_u8.hash(state);
                value.hash(state);
            }
            Value::Array(values) => {
                4_u8.hash(state);
                values.len().hash(state);
                for value in values {
                    JsonKey(value).hash(state);
                }
            }
            Value::Object(values) => {
                5_u8.hash(state);
                values.len().hash(state);
                let mut entries: Vec<_> = values.iter().collect();
                entries.sort_unstable_by_key(|(key, _)| *key);
                for (key, value) in entries {
                    key.hash(state);
                    JsonKey(value).hash(state);
                }
            }
        }
    }
}

/// An opaque custom rule, created by [`Rule::custom`].
///
/// Use the constructor with a [`ValidationRule`] implementation; it stores
/// the rule and its async future behind the built-in rule enum.
#[derive(Clone)]
pub struct CustomRule(Arc<dyn ErasedRule>);

trait ErasedRule: Send + Sync {
    fn validate<'a>(&'a self, field: &'a Field<'_>) -> BoxFuture<'a, Result<(), RuleError>>;
    fn implicit(&self) -> bool;
}

impl<T: ValidationRule> ErasedRule for T {
    fn validate<'a>(&'a self, field: &'a Field<'_>) -> BoxFuture<'a, Result<(), RuleError>> {
        Box::pin(ValidationRule::validate(self, field))
    }

    fn implicit(&self) -> bool {
        ValidationRule::implicit(self)
    }
}

impl std::fmt::Debug for CustomRule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CustomRule(..)")
    }
}
