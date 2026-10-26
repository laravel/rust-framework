use std::cmp::Ordering;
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
#[non_exhaustive]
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
    /// The rule accepts four-digit years and up to nine fractional second digits, within Jiff's timestamp range.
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
    /// Require an IANA timezone name in Jiff's database. That's the system's database, or the bundled
    /// copy when the system has none. The rule accepts aliases and `UTC`. Numeric offsets and POSIX
    /// timezone expressions fail.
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
    /// Arrays and empty objects pass. Numeric object keys must use canonical decimal text.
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
    /// Object keys are compared exactly. Array indices use decimal strings.
    AllowedKeys(Vec<String>),
    /// Require every configured literal collection key to exist, regardless of its value.
    /// The rule doesn't require the field itself to be present. Combine it with [`Rule::Required`].
    RequiredKeys(Vec<String>),
    /// Require every configured value to appear in an array or object's values.
    /// The rule compares submitted JSON strictly and ignores object key order.
    Contains(Vec<Value>),
    /// Reject any configured value appearing in an array or object's values.
    /// The rule compares submitted JSON strictly and ignores object key order.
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
    /// The local part permits 64 UTF-8 bytes. The full address permits 254 bytes
    /// after the rule converts its domain to ASCII for checking. The rule doesn't change the input.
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
    /// Require a canonical UUID of this version, from 1 through 8, or 0 for nil.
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
    #[must_use]
    pub const fn uuid(version: u8) -> Self {
        Self::UuidVersion(version)
    }

    /// Compile a Rust regex that must match submitted string or numeric text.
    /// A match can occur anywhere in the text. Use anchors to require a whole-value match.
    /// Retain or clone the rule to reuse the compiled pattern.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("code", [Rule::regex(r"\A[A-Z]{3}-[0-9]{4}\z")?]);
    /// # Ok::<(), laravel::validation::regex::Error>(())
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
    /// # Ok::<(), laravel::validation::regex::Error>(())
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
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::validation::{Rule, Rules};
    /// use serde_json::json;
    /// let rules = Rules::new().nullable("address")
    ///     .field("address", [Rule::required_if("delivery", "ship")]);
    /// let input = serde_json::from_value(json!({"delivery":"ship"}))?;
    /// assert!(rules.validate(&input).await.is_err());
    /// # Ok(())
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
    /// Numeric strings retain trailing zeroes. Scientific notation is rejected.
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
    #[must_use]
    pub const fn decimal(places: usize) -> Self {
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
    #[must_use]
    pub const fn decimal_between(min: usize, max: usize) -> Self {
        Self::DecimalBetween(min, max)
    }

    /// Require an exact numeric multiple of this divisor, using decimal digits without floating-point division.
    ///
    /// Negative divisors are supported. Zero and nonfinite divisors fail without panicking.
    /// Zero input is a multiple of every finite nonzero divisor.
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
    /// references fail the comparison. Arguments always name fields, never literal dates.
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
    /// Alternate formats don't change serde's decoding. Use a `String` field and parse it afterward.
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
    /// The rule doesn't change the submitted string or repair malformed syntax.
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
    /// This ordinary rule skips missing fields. Use [`Rule::Required`] to require the field.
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

    pub(super) fn stops_on_failure(&self) -> bool {
        !matches!(self, Self::Custom(_)) && ValidationRule::implicit(self)
    }
}

impl ValidationRule for Rule {
    async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
        use super::messages::Message;
        use super::presence::{
            accepted, all_empty, all_filled, all_present, any_empty, any_filled, any_present, declined, empty, filled,
            missing, present,
        };
        use super::{collections, dates, numeric, presence, text};
        let failure = match self {
            Self::Bail => None,
            Self::Custom(rule) => return rule.0.validate(field).await,

            Self::Required => presence::required(field),
            Self::Filled => presence::filled_when_present(field),
            Self::Present => presence::expect(field, "present", present),
            Self::Missing => presence::expect(field, "missing", missing),
            Self::Prohibited => presence::expect(field, "prohibited", empty),
            Self::Accepted => presence::expect(field, "accepted", accepted),
            Self::Declined => presence::expect(field, "declined", declined),
            Self::Prohibits(others) => presence::prohibits(field, others),
            Self::RequiredIf { field: other, value } => presence::required_if(field, other, value),
            Self::AcceptedIf { field: other, value } => {
                presence::if_equals(field, "accepted_if", other, value, accepted)
            }
            Self::DeclinedIf { field: other, value } => {
                presence::if_equals(field, "declined_if", other, value, declined)
            }
            Self::PresentIf { field: other, value } => presence::if_equals(field, "present_if", other, value, present),
            Self::MissingIf { field: other, value } => presence::if_equals(field, "missing_if", other, value, missing),
            Self::ProhibitedIf { field: other, value } => {
                presence::if_equals(field, "prohibited_if", other, value, empty)
            }
            Self::RequiredUnless { field: other, value } => {
                presence::unless_equals(field, "required_unless", "values", other, value, filled)
            }
            Self::PresentUnless { field: other, value } => {
                presence::unless_equals(field, "present_unless", "value", other, value, present)
            }
            Self::MissingUnless { field: other, value } => {
                presence::unless_equals(field, "missing_unless", "value", other, value, missing)
            }
            Self::ProhibitedUnless { field: other, value } => {
                presence::unless_equals(field, "prohibited_unless", "values", other, value, empty)
            }
            Self::RequiredIfAccepted(other) => {
                presence::when_other(field, "required_if_accepted", other, accepted, filled)
            }
            Self::RequiredIfDeclined(other) => {
                presence::when_other(field, "required_if_declined", other, declined, filled)
            }
            Self::ProhibitedIfAccepted(other) => {
                presence::when_other(field, "prohibited_if_accepted", other, accepted, empty)
            }
            Self::ProhibitedIfDeclined(other) => {
                presence::when_other(field, "prohibited_if_declined", other, declined, empty)
            }
            Self::RequiredWith(others) => presence::with_others(field, "required_with", others, any_filled, filled),
            Self::RequiredWithAll(others) => {
                presence::with_others(field, "required_with_all", others, all_filled, filled)
            }
            Self::RequiredWithout(others) => {
                presence::with_others(field, "required_without", others, any_empty, filled)
            }
            Self::RequiredWithoutAll(others) => {
                presence::with_others(field, "required_without_all", others, all_empty, filled)
            }
            Self::PresentWith(others) => presence::with_others(field, "present_with", others, any_present, present),
            Self::PresentWithAll(others) => {
                presence::with_others(field, "present_with_all", others, all_present, present)
            }
            Self::MissingWith(others) => presence::with_others(field, "missing_with", others, any_present, missing),
            Self::MissingWithAll(others) => {
                presence::with_others(field, "missing_with_all", others, all_present, missing)
            }

            Self::String => (!field.value.is_some_and(Value::is_string)).then(|| Message::new("string")),
            Self::MinLength(min) => text::min_length(field, *min),
            Self::MaxLength(max) => text::max_length(field, *max),
            Self::Ascii => text::string(field, "ascii", str::is_ascii),
            Self::Alpha => text::string(field, "alpha", text::alpha),
            Self::AlphaNum => text::string_or_number(field, "alpha_num", text::alpha_num),
            Self::AlphaDash => text::string_or_number(field, "alpha_dash", text::alpha_dash),
            Self::Lowercase => text::string(field, "lowercase", text::lowercase),
            Self::Uppercase => text::string(field, "uppercase", text::uppercase),
            Self::Email => text::string(field, "email", super::addresses::valid_email),
            Self::Url => text::string(field, "url", |s| super::addresses::valid_url(s, &["http", "https"])),
            Self::UrlSchemes(schemes) => text::string(field, "url", |s| super::addresses::valid_url(s, schemes)),
            Self::HexColor => text::string(field, "hex_color", text::hex_color),
            Self::Ip => text::string(field, "ip", text::ip),
            Self::Ipv4 => text::string(field, "ipv4", text::ipv4),
            Self::Ipv6 => text::string(field, "ipv6", text::ipv6),
            Self::MacAddress => text::string(field, "mac_address", text::mac_address),
            Self::Json => text::json(field),
            Self::Uuid => text::string(field, "uuid", |s| text::valid_uuid(s, None)),
            Self::UuidVersion(version) => text::string(field, "uuid", |s| text::valid_uuid(s, Some(*version))),
            Self::Ulid => text::string(field, "ulid", text::ulid),
            Self::Regex(pattern) => text::string_or_number(field, "regex", |s| pattern.is_match(s)),
            Self::NotRegex(pattern) => text::string_or_number(field, "not_regex", |s| !pattern.is_match(s)),
            Self::Base64 => text::string(field, "base64", text::base64),
            Self::Digits(count) => text::digits(field, *count),
            Self::DigitsBetween(min, max) => text::digits_between(field, *min, *max),
            Self::MinDigits(min) => text::min_digits(field, *min),
            Self::MaxDigits(max) => text::max_digits(field, *max),
            Self::OneOf(values) => text::one_of(field, values),
            Self::NotOneOf(values) => text::not_one_of(field, values),
            Self::StartsWith(values) => text::prefix(field, "starts_with", values, true),
            Self::DoesntStartWith(values) => text::prefix(field, "doesnt_start_with", values, false),
            Self::EndsWith(values) => text::suffix(field, "ends_with", values, true),
            Self::DoesntEndWith(values) => text::suffix(field, "doesnt_end_with", values, false),
            Self::Same(other) => text::same(field, other),
            Self::Different(other) => text::different(field, other),
            Self::Confirmed => text::confirmed(field),

            Self::MinValue(min) => numeric::min_value(field, min),
            Self::MaxValue(max) => numeric::max_value(field, max),
            Self::Between { min, max } => numeric::between(field, min, max),
            Self::Gt(other) => numeric::compare(field, other, "gt", Ordering::is_gt),
            Self::Gte(other) => numeric::compare(field, other, "gte", Ordering::is_ge),
            Self::Lt(other) => numeric::compare(field, other, "lt", Ordering::is_lt),
            Self::Lte(other) => numeric::compare(field, other, "lte", Ordering::is_le),
            Self::Decimal(places) => numeric::decimal(field, *places, None),
            Self::DecimalBetween(min, max) => numeric::decimal(field, *min, Some(*max)),
            Self::MultipleOf(divisor) => numeric::multiple_of(field, divisor),

            Self::Date => dates::date(field),
            Self::DateTime => dates::datetime(field),
            Self::Timezone => dates::timezone(field),
            Self::DateFormat(formats) => dates::date_format(field, formats),
            Self::DateEquals(other) => dates::compare(field, other, "date_equals", Ordering::is_eq),
            Self::After(other) => dates::compare(field, other, "after", Ordering::is_gt),
            Self::AfterOrEqual(other) => dates::compare(field, other, "after_or_equal", Ordering::is_ge),
            Self::Before(other) => dates::compare(field, other, "before", Ordering::is_lt),
            Self::BeforeOrEqual(other) => dates::compare(field, other, "before_or_equal", Ordering::is_le),

            Self::MinItems(min) => collections::min_items(field, *min),
            Self::MaxItems(max) => collections::max_items(field, *max),
            Self::List => collections::list(field),
            Self::AllowedKeys(keys) => collections::allowed_keys(field, keys),
            Self::RequiredKeys(keys) => collections::required_keys(field, keys),
            Self::Contains(values) => collections::contains(field, values),
            Self::DoesntContain(values) => collections::doesnt_contain(field, values),
            Self::Distinct => collections::distinct(field),
        };
        failure.map_or(Ok(()), |failure| Err(RuleError::invalid(field.message(&failure))))
    }

    fn implicit(&self) -> bool {
        match self {
            Self::Custom(rule) => rule.0.implicit(),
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
            Self::Bail
            | Self::Prohibited
            | Self::ProhibitedIf { .. }
            | Self::ProhibitedUnless { .. }
            | Self::ProhibitedIfAccepted(_)
            | Self::ProhibitedIfDeclined(_)
            | Self::Prohibits(_)
            | Self::Confirmed
            | Self::String
            | Self::MinLength(_)
            | Self::MaxLength(_)
            | Self::Ascii
            | Self::Alpha
            | Self::AlphaNum
            | Self::AlphaDash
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
            | Self::Digits(_)
            | Self::DigitsBetween(..)
            | Self::MinDigits(_)
            | Self::MaxDigits(_)
            | Self::OneOf(_)
            | Self::NotOneOf(_)
            | Self::StartsWith(_)
            | Self::DoesntStartWith(_)
            | Self::EndsWith(_)
            | Self::DoesntEndWith(_)
            | Self::Same(_)
            | Self::Different(_)
            | Self::MinValue(_)
            | Self::MaxValue(_)
            | Self::Between { .. }
            | Self::Gt(_)
            | Self::Gte(_)
            | Self::Lt(_)
            | Self::Lte(_)
            | Self::Decimal(_)
            | Self::DecimalBetween(..)
            | Self::MultipleOf(_)
            | Self::Date
            | Self::DateTime
            | Self::Timezone
            | Self::DateFormat(_)
            | Self::DateEquals(_)
            | Self::After(_)
            | Self::AfterOrEqual(_)
            | Self::Before(_)
            | Self::BeforeOrEqual(_)
            | Self::MinItems(_)
            | Self::MaxItems(_)
            | Self::List
            | Self::AllowedKeys(_)
            | Self::RequiredKeys(_)
            | Self::Contains(_)
            | Self::DoesntContain(_)
            | Self::Distinct => false,
        }
    }
}

/// The type check the derive gives a `String` field without a `string` rule. It leaves null to
/// decoding, which reports the non-optional field as required.
#[doc(hidden)]
#[derive(Debug)]
pub struct __StringType;

impl ValidationRule for __StringType {
    async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
        match field.value {
            Some(value) if !value.is_null() && !value.is_string() => Err(RuleError::invalid(
                field.message(&super::messages::Message::new("string")),
            )),
            _ => Ok(()),
        }
    }
}

/// The check the derive gives a [`Password`](crate::hash::Password) field: a string of at most
/// [`MAX_PASSWORD_BYTES`](crate::hash::MAX_PASSWORD_BYTES), so the password can be hashed. Like
/// [`__StringType`], it leaves null to decoding.
#[doc(hidden)]
#[derive(Debug)]
pub struct __PasswordType;

impl ValidationRule for __PasswordType {
    async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
        ValidationRule::validate(&__StringType, field).await?;

        match field.value.and_then(serde_json::Value::as_str) {
            Some(password) if password.len() > crate::hash::MAX_PASSWORD_BYTES => Err(RuleError::invalid(
                field.message(
                    &super::messages::Message::new("max_bytes")
                        .with("max", crate::hash::MAX_PASSWORD_BYTES.to_string()),
                ),
            )),
            _ => Ok(()),
        }
    }
}

/// An opaque custom rule, created by [`Rule::custom`].
///
/// Create it with the constructor and a [`ValidationRule`] implementation.
/// `CustomRule` stores the rule behind the built-in rule enum and boxes its
/// async future.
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
