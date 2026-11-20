use std::borrow::Cow;
use std::cmp::Ordering;
use std::sync::Arc;

use futures_util::{FutureExt, future::BoxFuture};

use serde_json::Value;

use super::{Field, Number, RuleError, ValidationRule};

/// A built-in or custom input validation rule.
///
/// Build rules with the constructors, such as [`Rule::required`] and [`Rule::max_length`].
///
/// Each `#[validate(..)]` attribute has a constructor of the same name, and an attribute's list
/// of values is an array in the constructor. These constructors differ from their attributes:
///
/// - `decimal(2, 4)` is [`Rule::decimal_between`].
/// - Bare `url` is `Rule::url(["http", "https"])`, and bare `uuid` is `Rule::uuid(None)`.
/// - [`Rule::regex`], [`Rule::not_regex`], and [`Rule::date_format`] return a `Result`, because a
///   pattern can be invalid. The attributes check patterns at compile time.
/// - With a table name, `exists("categories", "id")` is `Rule::exists_in::<i64>("categories", "id")`,
///   which names the field's type, and `unique("posts", "slug")` is
///   `Rule::unique_in::<String>("posts", "slug")`.
///
/// ```
/// use laravel::validation::{Rule, Rules};
/// let rules = Rules::new()
///     .field("username", [Rule::required(), Rule::ascii(), Rule::alpha_dash(), Rule::min_length(3)])
///     .field("terms", [Rule::accepted()])
///     .nullable("address")
///     .field("address", [Rule::required_unless("delivery", "pickup")])
///     .field("delivery", [Rule::one_of(["ship", "pickup"])]);
/// ```
#[derive(Clone, Debug)]
pub struct Rule(Kind);

/// An infallible JSON operand for conditional and membership rules.
#[derive(Clone, Debug)]
pub struct RuleValue(Value);

impl RuleValue {
    pub(super) fn into_json(self) -> Value {
        self.0
    }
}

macro_rules! rule_values {
    ($($type:ty),+ $(,)?) => { $(
        impl From<$type> for RuleValue {
            fn from(value: $type) -> Self {
                Self(value.into())
            }
        }
    )+ };
}

rule_values!(
    (), bool, i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize, f32, f64,
    String, Value, serde_json::Number, serde_json::Map<String, Value>,
);

impl<T: Clone + Into<RuleValue>> From<&T> for RuleValue {
    fn from(value: &T) -> Self {
        value.clone().into()
    }
}

impl From<&str> for RuleValue {
    fn from(value: &str) -> Self {
        Self(value.into())
    }
}

impl From<Cow<'_, str>> for RuleValue {
    fn from(value: Cow<'_, str>) -> Self {
        Self(value.into())
    }
}

impl<T: Into<RuleValue>> From<Vec<T>> for RuleValue {
    fn from(values: Vec<T>) -> Self {
        Self(Value::Array(values.into_iter().map(|value| value.into().0).collect()))
    }
}

impl<T: Into<RuleValue>, const N: usize> From<[T; N]> for RuleValue {
    fn from(values: [T; N]) -> Self {
        Self(Value::Array(values.into_iter().map(|value| value.into().0).collect()))
    }
}

impl<T: Clone + Into<RuleValue>> From<&[T]> for RuleValue {
    fn from(values: &[T]) -> Self {
        Self(Value::Array(
            values.iter().map(|value| RuleValue::from(value).0).collect(),
        ))
    }
}

impl<T: Into<RuleValue>> From<Option<T>> for RuleValue {
    fn from(value: Option<T>) -> Self {
        Self(value.map_or(Value::Null, |value| value.into().0))
    }
}

#[derive(Clone, Debug)]
enum Kind {
    Bail,
    Custom(CustomRule),

    Required,
    Filled,
    Present,
    Missing,
    Prohibited,
    Accepted,
    Declined,
    Prohibits(Vec<String>),
    RequiredIf {
        field: String,
        value: Value,
    },
    AcceptedIf {
        field: String,
        value: Value,
    },
    DeclinedIf {
        field: String,
        value: Value,
    },
    PresentIf {
        field: String,
        value: Value,
    },
    MissingIf {
        field: String,
        value: Value,
    },
    ProhibitedIf {
        field: String,
        value: Value,
    },
    RequiredUnless {
        field: String,
        value: Value,
    },
    PresentUnless {
        field: String,
        value: Value,
    },
    MissingUnless {
        field: String,
        value: Value,
    },
    ProhibitedUnless {
        field: String,
        value: Value,
    },
    RequiredIfAccepted(String),
    RequiredIfDeclined(String),
    ProhibitedIfAccepted(String),
    ProhibitedIfDeclined(String),
    RequiredWith(Vec<String>),
    RequiredWithAll(Vec<String>),
    RequiredWithout(Vec<String>),
    RequiredWithoutAll(Vec<String>),
    PresentWith(Vec<String>),
    PresentWithAll(Vec<String>),
    MissingWith(Vec<String>),
    MissingWithAll(Vec<String>),

    String,
    StringType,
    Password,
    /// A rule the field's type implies, such as `uuid` for a `Uuid` field, whose message the
    /// field's `invalid` message may word.
    FromType(Box<Kind>),
    MinLength(usize),
    MaxLength(usize),
    Ascii,
    Alpha,
    AlphaNum,
    AlphaDash,
    Lowercase,
    Uppercase,
    Email,
    UrlSchemes(Vec<String>),
    HexColor,
    Ip,
    Ipv4,
    Ipv6,
    MacAddress,
    Json,
    Uuid(Option<u8>),
    Ulid,
    Regex(regex::Regex),
    NotRegex(regex::Regex),
    Base64,
    Digits(usize),
    DigitsBetween(usize, usize),
    MinDigits(usize),
    MaxDigits(usize),
    OneOf(Vec<String>),
    NotOneOf(Vec<String>),
    StartsWith(Vec<String>),
    DoesntStartWith(Vec<String>),
    EndsWith(Vec<String>),
    DoesntEndWith(Vec<String>),
    Same(String),
    Different(String),
    Confirmed,
    CurrentPassword,
    #[cfg(feature = "database")]
    Unique(super::Unique),
    #[cfg(feature = "database")]
    Exists(super::Exists),

    MinValue(Number),
    MaxValue(Number),
    Between {
        min: Number,
        max: Number,
    },
    Gt(String),
    Gte(String),
    Lt(String),
    Lte(String),
    Decimal(usize),
    DecimalBetween(usize, usize),
    MultipleOf(Number),

    Date,
    DateTime,
    Timezone,
    /// [`Rule::date_format`] checks the formats before use. This variant doesn't.
    DateFormat(Vec<String>),
    DateEquals(String),
    After(String),
    AfterOrEqual(String),
    AfterToday,
    TodayOrAfter,
    BeforeToday,
    TodayOrBefore,
    Before(String),
    BeforeOrEqual(String),

    MinItems(usize),
    MaxItems(usize),
    List,
    AllowedKeys(Vec<String>),
    RequiredKeys(Vec<String>),
    Contains(Vec<Value>),
    DoesntContain(Vec<Value>),
    Distinct,

    File,
    Image,
    Mimes(Vec<String>),
    Extensions(Vec<String>),
    MinKilobytes(usize),
    MaxKilobytes(usize),
}

impl Rule {
    /// Stop this field and its children after its first validation failure.
    /// Its position in the rule list doesn't affect when it takes effect.
    #[must_use]
    pub const fn bail() -> Self {
        Self(Kind::Bail)
    }

    /// Require a string without converting numbers or booleans to text.
    #[must_use]
    pub const fn string() -> Self {
        Self(Kind::String)
    }

    /// Require at least this many Unicode scalar values in a string.
    #[must_use]
    pub const fn min_length(min: usize) -> Self {
        Self(Kind::MinLength(min))
    }

    /// Allow at most this many Unicode scalar values in a string.
    #[must_use]
    pub const fn max_length(max: usize) -> Self {
        Self(Kind::MaxLength(max))
    }

    /// Require a scalar whose text representation is one of these choices.
    pub fn one_of(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(Kind::OneOf(values.into_iter().map(Into::into).collect()))
    }

    /// Reject scalars whose text representation is one of these choices.
    pub fn not_one_of(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(Kind::NotOneOf(values.into_iter().map(Into::into).collect()))
    }

    /// Require the same submitted value in `<name>_confirmation`, such as `password_confirmation`
    /// for `password`. Values compare without converting types.
    #[must_use]
    pub const fn confirmed() -> Self {
        Self(Kind::Confirmed)
    }

    /// Require the same submitted value as another field, compared without converting types, so
    /// `1` and `"1"` differ. A missing field counts as null.
    pub fn same(field: impl Into<String>) -> Self {
        Self(Kind::Same(field.into()))
    }

    /// Require a different submitted value from another field. Passes when the other field is
    /// missing.
    pub fn different(field: impl Into<String>) -> Self {
        Self(Kind::Different(field.into()))
    }

    /// Require a string containing only Unicode letters and combining marks.
    #[must_use]
    pub const fn alpha() -> Self {
        Self(Kind::Alpha)
    }

    /// Require a string or number made of Unicode letters, marks, or numbers.
    #[must_use]
    pub const fn alpha_num() -> Self {
        Self(Kind::AlphaNum)
    }

    /// Require a string or number made of Unicode letters, marks, numbers, dashes, or underscores.
    #[must_use]
    pub const fn alpha_dash() -> Self {
        Self(Kind::AlphaDash)
    }

    /// Require a string containing only ASCII characters, including control characters.
    #[must_use]
    pub const fn ascii() -> Self {
        Self(Kind::Ascii)
    }

    /// Require a string that Unicode lowercasing leaves unchanged.
    #[must_use]
    pub const fn lowercase() -> Self {
        Self(Kind::Lowercase)
    }

    /// Require a string that Unicode uppercasing leaves unchanged.
    #[must_use]
    pub const fn uppercase() -> Self {
        Self(Kind::Uppercase)
    }

    /// Require one of these prefixes.
    pub fn starts_with(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(Kind::StartsWith(values.into_iter().map(Into::into).collect()))
    }

    /// Require one of these suffixes.
    pub fn ends_with(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(Kind::EndsWith(values.into_iter().map(Into::into).collect()))
    }

    /// Reject these prefixes.
    pub fn doesnt_start_with(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(Kind::DoesntStartWith(values.into_iter().map(Into::into).collect()))
    }

    /// Reject these suffixes.
    pub fn doesnt_end_with(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(Kind::DoesntEndWith(values.into_iter().map(Into::into).collect()))
    }

    /// Require exactly this many ASCII digits.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("pin", [Rule::digits(4)]);
    /// ```
    #[must_use]
    pub const fn digits(count: usize) -> Self {
        Self(Kind::Digits(count))
    }

    /// Require an inclusive range of ASCII digit counts. Reversed ranges fail validation.
    #[must_use]
    pub const fn digits_between(min: usize, max: usize) -> Self {
        Self(Kind::DigitsBetween(min, max))
    }

    /// Require at least this many ASCII digits.
    #[must_use]
    pub const fn min_digits(min: usize) -> Self {
        Self(Kind::MinDigits(min))
    }

    /// Allow at most this many ASCII digits.
    #[must_use]
    pub const fn max_digits(max: usize) -> Self {
        Self(Kind::MaxDigits(max))
    }

    /// Require a number greater than or equal to the bound. The value may be a JSON number or a
    /// numeric string. Anything else fails with the `numeric` message.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("quantity", [Rule::min_value(1)]);
    /// ```
    pub fn min_value(min: impl Into<Number>) -> Self {
        Self(Kind::MinValue(min.into()))
    }

    /// Require a number less than or equal to the bound. The value may be a JSON number or a numeric
    /// string. Anything else fails with the `numeric` message.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("count", [Rule::max_value(u64::MAX)]);
    /// ```
    pub fn max_value(max: impl Into<Number>) -> Self {
        Self(Kind::MaxValue(max.into()))
    }

    /// Require a number within an inclusive interval.
    ///
    /// The value follows [`Rule::min_value`]. Reversed intervals and nonfinite bounds fail validation
    /// without panicking.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("rating", [Rule::between(0.0, 5.0)]);
    /// ```
    pub fn between(min: impl Into<Number>, max: impl Into<Number>) -> Self {
        Self(Kind::Between {
            min: min.into(),
            max: max.into(),
        })
    }

    /// Require a number greater than another submitted field.
    ///
    /// References are relative to the current object. Missing, null, or nonnumeric
    /// references fail the comparison. A nonnumeric value fails with the `numeric` message. Both
    /// values compare by their submitted decimal digits, without rounding.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("maximum", [Rule::gt("minimum")]);
    /// ```
    pub fn gt(field: impl Into<String>) -> Self {
        Self(Kind::Gt(field.into()))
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
        Self(Kind::Gte(field.into()))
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
        Self(Kind::Lt(field.into()))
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
        Self(Kind::Lte(field.into()))
    }

    /// Require exactly this many written decimal places in a numeric value.
    ///
    /// Numeric strings keep their trailing zeros, so `"1.50"` has two places. A leading sign is
    /// allowed, and scientific notation fails. JSON numbers count the places of their decoded value.
    /// The rule doesn't change the input.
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
        Self(Kind::Decimal(places))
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
        Self(Kind::DecimalBetween(min, max))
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
        Self(Kind::MultipleOf(divisor.into()))
    }

    /// Require a real calendar date in `YYYY-MM-DD`, with a year from 0001 through 9999.
    ///
    /// The rule checks submitted text. Serde can then decode it into a Jiff date.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules, Validate};
    /// #[derive(serde::Deserialize, Validate)]
    /// struct Booking {
    ///     #[validate(required, date)]
    ///     starts_on: laravel::time::civil::Date,
    /// }
    /// let rules = Rules::new().field("starts_on", [Rule::required(), Rule::date()]);
    /// ```
    #[must_use]
    pub const fn date() -> Self {
        Self(Kind::Date)
    }

    /// Require an RFC 3339 timestamp with seconds and an explicit UTC offset.
    ///
    /// The rule accepts four-digit years and up to nine fractional second digits, within Jiff's timestamp range.
    /// Leap seconds are rejected. Serde can decode the text into a Jiff timestamp.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules, Validate};
    /// #[derive(serde::Deserialize, Validate)]
    /// struct Appointment {
    ///     #[validate(required, datetime)]
    ///     starts_at: laravel::time::Timestamp,
    /// }
    /// let rules = Rules::new().field("starts_at", [Rule::required(), Rule::datetime()]);
    /// ```
    #[must_use]
    pub const fn datetime() -> Self {
        Self(Kind::DateTime)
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
        Ok(Self(Kind::DateFormat(formats)))
    }

    /// Require an IANA timezone name in Jiff's database. That's the system's database, or the bundled
    /// copy when the system has none. The rule accepts aliases and `UTC`. Numeric offsets and POSIX
    /// timezone expressions fail.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("timezone", [Rule::required(), Rule::timezone()]);
    /// ```
    #[must_use]
    pub const fn timezone() -> Self {
        Self(Kind::Timezone)
    }

    /// Require a date or timestamp after another submitted field of the same kind.
    ///
    /// Both values must be calendar dates accepted by [`Rule::date`] or timestamps
    /// accepted by [`Rule::datetime`]. Timestamps compare instants at nanosecond precision.
    /// A calendar date compared with a timestamp fails. A value that's neither fails with the `date`
    /// message. References are relative to the current object. Missing, null, or malformed
    /// references fail the comparison. Arguments always name fields, never literal dates.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("ends_on", [Rule::after("starts_on")]);
    /// ```
    pub fn after(field: impl Into<String>) -> Self {
        Self(Kind::After(field.into()))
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
        Self(Kind::AfterOrEqual(field.into()))
    }

    /// Require a date after today. Today is the current date in UTC, as
    /// [`laravel::time::today`](crate::time::today) returns it. A timestamp accepted by
    /// [`Rule::datetime`] compares by its date in UTC. A value that's neither fails with the
    /// `date` message.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("starts_on", [Rule::after_today()]);
    /// ```
    #[must_use]
    pub const fn after_today() -> Self {
        Self(Kind::AfterToday)
    }

    /// Require today's date or a later one, compared as [`Rule::after_today`] compares.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("starts_on", [Rule::today_or_after()]);
    /// ```
    #[must_use]
    pub const fn today_or_after() -> Self {
        Self(Kind::TodayOrAfter)
    }

    /// Require a date before today, compared as [`Rule::after_today`] compares.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("born_on", [Rule::before_today()]);
    /// ```
    #[must_use]
    pub const fn before_today() -> Self {
        Self(Kind::BeforeToday)
    }

    /// Require today's date or an earlier one, compared as [`Rule::after_today`] compares.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("paid_on", [Rule::today_or_before()]);
    /// ```
    #[must_use]
    pub const fn today_or_before() -> Self {
        Self(Kind::TodayOrBefore)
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
        Self(Kind::Before(field.into()))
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
        Self(Kind::BeforeOrEqual(field.into()))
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
        Self(Kind::DateEquals(field.into()))
    }

    /// Require a single email address, including international local parts and domains.
    ///
    /// Display names, comments, domain literals and control characters are rejected.
    /// The local part permits 64 UTF-8 bytes. The full address permits 254 bytes
    /// after the rule converts its domain to ASCII for checking. The rule doesn't change the input.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("email", [Rule::required(), Rule::email()]);
    /// ```
    #[must_use]
    pub const fn email() -> Self {
        Self(Kind::Email)
    }

    /// Require an absolute URL with one of the configured schemes and a host.
    ///
    /// Scheme comparisons are case-insensitive. An empty list accepts no URLs.
    /// The rule doesn't change the submitted string or repair malformed syntax.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new()
    ///     .field("website", [Rule::url(["http", "https"])])
    ///     .field("callback", [Rule::url(["https"])]);
    /// ```
    pub fn url(schemes: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(Kind::UrlSchemes(schemes.into_iter().map(Into::into).collect()))
    }

    /// Require a canonical UUID of this version, from 1 through 8, or 0 for nil. `None` accepts any
    /// version, including the nil and max UUIDs. Other version numbers fail validation without
    /// panicking.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules, Validate};
    /// #[derive(serde::Deserialize, Validate)]
    /// struct Account {
    ///     #[validate(required, uuid = 7)]
    ///     id: uuid::Uuid,
    /// }
    /// let rules = Rules::new()
    ///     .field("id", [Rule::required(), Rule::uuid(7)])
    ///     .field("parent_id", [Rule::uuid(None)]);
    /// ```
    #[must_use]
    pub fn uuid(version: impl Into<Option<u8>>) -> Self {
        Self(Kind::Uuid(version.into()))
    }

    /// Require a canonical ULID, case-insensitively.
    #[must_use]
    pub const fn ulid() -> Self {
        Self(Kind::Ulid)
    }

    /// Require an IPv4 or IPv6 address.
    #[must_use]
    pub const fn ip() -> Self {
        Self(Kind::Ip)
    }

    /// Require an IPv4 address.
    #[must_use]
    pub const fn ipv4() -> Self {
        Self(Kind::Ipv4)
    }

    /// Require an IPv6 address.
    #[must_use]
    pub const fn ipv6() -> Self {
        Self(Kind::Ipv6)
    }

    /// Require a MAC address with colon, hyphen, or dotted group separators.
    #[must_use]
    pub const fn mac_address() -> Self {
        Self(Kind::MacAddress)
    }

    /// Require a `#` followed by 3, 4, 6, or 8 hexadecimal digits.
    #[must_use]
    pub const fn hex_color() -> Self {
        Self(Kind::HexColor)
    }

    /// Require valid JSON text, including scalar JSON such as `null` or `12`.
    #[must_use]
    pub const fn json() -> Self {
        Self(Kind::Json)
    }

    /// Require a string in canonical padded Base64 encoding.
    #[must_use]
    pub const fn base64() -> Self {
        Self(Kind::Base64)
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
        regex::Regex::new(pattern.as_ref()).map(Self::from)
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
        regex::Regex::new(pattern.as_ref()).map(|pattern| Self(Kind::NotRegex(pattern)))
    }

    /// Require a present, non-null, nonempty value. Zero and false pass.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("name", [Rule::required(), Rule::string(), Rule::max_length(100)]);
    /// ```
    #[must_use]
    pub const fn required() -> Self {
        Self(Kind::Required)
    }

    /// Require a nonempty value if this field is submitted. Absence passes.
    #[must_use]
    pub const fn filled() -> Self {
        Self(Kind::Filled)
    }

    /// Require this field to be submitted, including null or empty values.
    #[must_use]
    pub const fn present() -> Self {
        Self(Kind::Present)
    }

    /// Require this field to be absent. Even a submitted null fails.
    #[must_use]
    pub const fn missing() -> Self {
        Self(Kind::Missing)
    }

    /// Require an absent or empty value.
    #[must_use]
    pub const fn prohibited() -> Self {
        Self(Kind::Prohibited)
    }

    /// Require `"yes"`, `"on"`, `"1"`, `1`, `true`, or `"true"`.
    #[must_use]
    pub const fn accepted() -> Self {
        Self(Kind::Accepted)
    }

    /// Require `"no"`, `"off"`, `"0"`, `0`, `false`, or `"false"`.
    #[must_use]
    pub const fn declined() -> Self {
        Self(Kind::Declined)
    }

    /// Require a value that no row of the model's table has in `column`, such as an email address
    /// that no other user has. The rule queries the model's connection.
    ///
    /// The rule decodes the submitted value as the column's type and binds it, so form text like
    /// `"42"` matches an integer column. In a derive attribute, the rule decodes the value as the
    /// field's type instead, and a field whose type doesn't compare with the column's type doesn't
    /// compile. If the value doesn't decode, the rule passes, and the field reports its type error. A value the database can't store, such as
    /// a `u64` above `i64::MAX` on PostgreSQL, matches no row, so `unique` passes and `exists` fails
    /// without a query. Text comparisons follow the column's collation.
    ///
    /// In a derive attribute, `unique(User::email, ignore = user)` calls
    /// [`ignore_user`](super::Unique::ignore_user), and `unique(Team::name, ignore = route("team"))`
    /// calls [`ignore_route`](super::Unique::ignore_route) for the column's model. `ignore = user("uuid")`
    /// also calls [`ignore_column`](super::Unique::ignore_column).
    ///
    /// The constructor returns the [`Unique`](super::Unique) builder, so you can choose a row to
    /// skip and filter the rows it checks. To list it with other rules, pass the rules as a tuple.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] pub struct User { pub id: i64, pub email: String }
    /// use laravel::validation::{Rule, Rules};
    ///
    /// let rules = Rules::new().field(
    ///     "email",
    ///     (Rule::required(), Rule::email(), Rule::unique(User::email).ignore_user()),
    /// );
    /// ```
    #[cfg(feature = "database")]
    #[track_caller]
    pub fn unique<M, C>(column: crate::model::Column<M, C>) -> super::Unique
    where
        M: crate::model::Model,
        C: serde::de::DeserializeOwned + Into<crate::db::Value<'static>>,
    {
        super::Unique::new::<C>(M::META.table.to_owned(), column.name().to_owned(), M::META.connection)
    }

    /// [`Rule::unique`] for a field of type `T`, which `#[validate(unique(Model::column))]` writes, so
    /// a field of another type than the column doesn't compile.
    #[doc(hidden)]
    #[cfg(feature = "database")]
    #[track_caller]
    pub fn __unique_field<T, M, C>(column: crate::model::Column<M, C>) -> super::Unique
    where
        M: crate::model::Model,
        T: crate::model::ComparableTo<C> + serde::de::DeserializeOwned + Into<crate::db::Value<'static>>,
    {
        super::Unique::new::<T>(M::META.table.to_owned(), column.name().to_owned(), M::META.connection)
    }

    /// [`Rule::unique`] for a table without a model. Either name may include a schema, as in
    /// `"app.users"`. The rule queries the default connection. `T` is the field's Rust type, which the
    /// rule decodes the submitted value as. It isn't checked against the column's type. A table or
    /// column name that isn't a plain identifier fails validation with a `500`.
    ///
    /// In a derive attribute without a column, as in `unique("posts")`, the column is the field's
    /// Rust name. A serde rename changes only the input name. With a table name, `ignore` names the
    /// route's model, as in `ignore = route::<Team>("team")`.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    ///
    /// let rules = Rules::new().field("email", [Rule::unique_in::<String>("users", "email").ignore_user()]);
    /// ```
    #[cfg(feature = "database")]
    #[track_caller]
    pub fn unique_in<T>(table: impl Into<String>, column: impl Into<String>) -> super::Unique
    where
        T: serde::de::DeserializeOwned + Into<crate::db::Value<'static>>,
    {
        super::Unique::new::<T>(table.into(), column.into(), None)
    }

    /// Require a value that a row of the model's table has in `column`, such as the ID of a
    /// category that exists. The rule queries the model's connection and decodes the value as the
    /// column's type, as for [`Rule::unique`].
    ///
    /// The constructor returns the [`Exists`](super::Exists) builder, so you can filter the rows it
    /// accepts. To list it with other rules, pass the rules as a tuple.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] pub struct Category { pub id: i64 }
    /// use laravel::validation::{Rule, Rules};
    ///
    /// let rules = Rules::new().field("category_id", (Rule::required(), Rule::exists(Category::id)));
    /// ```
    ///
    /// In a derive attribute, a field of another type than the column doesn't compile:
    ///
    /// ```compile_fail
    /// # use laravel::model::model;
    /// # #[model] pub struct Category { pub id: i64 }
    /// #[derive(serde::Deserialize, laravel::validation::Validate)]
    /// struct StorePost {
    ///     #[validate(exists(Category::id))]
    ///     category_id: String,
    /// }
    /// ```
    #[cfg(feature = "database")]
    #[track_caller]
    pub fn exists<M, C>(column: crate::model::Column<M, C>) -> super::Exists
    where
        M: crate::model::Model,
        C: serde::de::DeserializeOwned + Into<crate::db::Value<'static>>,
    {
        super::Exists::new::<C>(M::META.table.to_owned(), column.name().to_owned(), M::META.connection)
    }

    /// [`Rule::exists`] for a field of type `T`, which `#[validate(exists(Model::column))]` writes, so
    /// a field of another type than the column doesn't compile.
    #[doc(hidden)]
    #[cfg(feature = "database")]
    #[track_caller]
    pub fn __exists_field<T, M, C>(column: crate::model::Column<M, C>) -> super::Exists
    where
        M: crate::model::Model,
        T: crate::model::ComparableTo<C> + serde::de::DeserializeOwned + Into<crate::db::Value<'static>>,
    {
        super::Exists::new::<T>(M::META.table.to_owned(), column.name().to_owned(), M::META.connection)
    }

    /// [`Rule::exists`] for a table without a model. Either name may include a schema, as in
    /// `"app.categories"`. The rule queries the default connection, as for [`Rule::unique_in`].
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    ///
    /// let rules = Rules::new().field("category_id", [Rule::exists_in::<i64>("categories", "id")]);
    /// ```
    #[cfg(feature = "database")]
    #[track_caller]
    pub fn exists_in<T>(table: impl Into<String>, column: impl Into<String>) -> super::Exists
    where
        T: serde::de::DeserializeOwned + Into<crate::db::Value<'static>>,
    {
        super::Exists::new::<T>(table.into(), column.into(), None)
    }

    /// Require the logged-in user's password, such as on a form that changes it. Guests fail.
    ///
    /// The rule checks the session guard's user, so it reads the request. Validate it with
    /// [`Valid`](super::Valid), [`Request::validate`](crate::http::Request::validate), or
    /// [`Request::validate_with`](crate::http::Request::validate_with).
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("current_password", [Rule::required(), Rule::current_password()]);
    /// ```
    #[must_use]
    pub const fn current_password() -> Self {
        Self(Kind::CurrentPassword)
    }

    /// Require an uploaded file. The file rules check the request's files under the field's name,
    /// every one of them for a list such as `photos[]`, and an uploaded file counts as a value for
    /// [`Rule::required`] and the other presence rules.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("resume", [Rule::required(), Rule::file(), Rule::max_kilobytes(5120)]);
    /// ```
    #[must_use]
    pub const fn file() -> Self {
        Self(Kind::File)
    }

    /// Require an uploaded JPEG, PNG, GIF, BMP or WebP image. The rule reads the file's content, not its
    /// name. SVG isn't accepted, since it can carry scripts.
    #[must_use]
    pub const fn image() -> Self {
        Self(Kind::Image)
    }

    /// Require an uploaded file whose content is one of these types. Name each type by its
    /// extension, such as `pdf` or `zip`, or by its MIME type, such as `application/pdf`, or a
    /// family of MIME types, such as `video/*`. Names ignore case, and `jpg` and `jpeg` name the
    /// same format. The rule reads the file's content, not its name, so it can't recognize formats
    /// without a signature, such as plain text or CSV. Use [`Rule::extensions`] for those.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("attachment", [Rule::required(), Rule::mimes(["pdf", "image/*"])]);
    /// ```
    pub fn mimes(types: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(Kind::Mimes(types.into_iter().map(Into::into).collect()))
    }

    /// Require an uploaded file whose name on the user's computer has one of these extensions,
    /// ignoring case. The name is the user's choice, so pair it with [`Rule::mimes`] when the
    /// format has a signature.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("contacts", [Rule::required(), Rule::extensions(["csv", "txt"])]);
    /// ```
    pub fn extensions(extensions: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(Kind::Extensions(extensions.into_iter().map(Into::into).collect()))
    }

    /// Require an uploaded file of at least this many kilobytes, of 1,024 bytes each. Every file of a list
    /// must pass.
    #[must_use]
    pub const fn min_kilobytes(min: usize) -> Self {
        Self(Kind::MinKilobytes(min))
    }

    /// Allow an uploaded file of at most this many kilobytes, of 1,024 bytes each. Every file of a list
    /// must pass.
    #[must_use]
    pub const fn max_kilobytes(max: usize) -> Self {
        Self(Kind::MaxKilobytes(max))
    }

    /// Require this field when another field matches a value.
    ///
    /// String values match exactly. Boolean and numeric expectations also
    /// accept input that the request decoder can read as that scalar type, such as `"1"` for `1`.
    /// The rule passes when the other field is missing. The other `_if` and `_unless` rules treat a
    /// missing field as null.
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
    pub fn required_if(field: impl Into<String>, value: impl Into<RuleValue>) -> Self {
        Self(Kind::RequiredIf {
            field: field.into(),
            value: value.into().0,
        })
    }

    /// Require a nonempty value unless another field matches. Comparison follows [`Rule::required_if`].
    pub fn required_unless(field: impl Into<String>, value: impl Into<RuleValue>) -> Self {
        Self(Kind::RequiredUnless {
            field: field.into(),
            value: value.into().0,
        })
    }

    /// Require this field when any of the named fields contains a nonempty value.
    pub fn required_with(fields: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(Kind::RequiredWith(fields.into_iter().map(Into::into).collect()))
    }

    /// Require a nonempty value when all referenced fields are nonempty.
    pub fn required_with_all(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(Kind::RequiredWithAll(values.into_iter().map(Into::into).collect()))
    }

    /// Require a nonempty value when any referenced field is empty or absent.
    pub fn required_without(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(Kind::RequiredWithout(values.into_iter().map(Into::into).collect()))
    }

    /// Require a nonempty value when all referenced fields are empty or absent.
    pub fn required_without_all(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(Kind::RequiredWithoutAll(values.into_iter().map(Into::into).collect()))
    }

    /// Require a nonempty value when another field is accepted.
    pub fn required_if_accepted(field: impl Into<String>) -> Self {
        Self(Kind::RequiredIfAccepted(field.into()))
    }

    /// Require a nonempty value when another field is declined.
    pub fn required_if_declined(field: impl Into<String>) -> Self {
        Self(Kind::RequiredIfDeclined(field.into()))
    }

    /// Reject a nonempty value when another field matches a value.
    /// Comparison follows [`Rule::required_if`].
    pub fn prohibited_if(field: impl Into<String>, value: impl Into<RuleValue>) -> Self {
        Self(Kind::ProhibitedIf {
            field: field.into(),
            value: value.into().0,
        })
    }

    /// Require an empty value unless another field matches. Comparison follows [`Rule::required_if`].
    pub fn prohibited_unless(field: impl Into<String>, value: impl Into<RuleValue>) -> Self {
        Self(Kind::ProhibitedUnless {
            field: field.into(),
            value: value.into().0,
        })
    }

    /// Require an empty value when another field is accepted.
    pub fn prohibited_if_accepted(field: impl Into<String>) -> Self {
        Self(Kind::ProhibitedIfAccepted(field.into()))
    }

    /// Require an empty value when another field is declined.
    pub fn prohibited_if_declined(field: impl Into<String>) -> Self {
        Self(Kind::ProhibitedIfDeclined(field.into()))
    }

    /// Require referenced fields to be empty when this field is nonempty.
    pub fn prohibits(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(Kind::Prohibits(values.into_iter().map(Into::into).collect()))
    }

    /// Require acceptance when another field matches. Comparison follows [`Rule::required_if`].
    pub fn accepted_if(field: impl Into<String>, value: impl Into<RuleValue>) -> Self {
        Self(Kind::AcceptedIf {
            field: field.into(),
            value: value.into().0,
        })
    }

    /// Require decline when another field matches. Comparison follows [`Rule::required_if`].
    pub fn declined_if(field: impl Into<String>, value: impl Into<RuleValue>) -> Self {
        Self(Kind::DeclinedIf {
            field: field.into(),
            value: value.into().0,
        })
    }

    /// Require presence when another field matches. Comparison follows [`Rule::required_if`].
    pub fn present_if(field: impl Into<String>, value: impl Into<RuleValue>) -> Self {
        Self(Kind::PresentIf {
            field: field.into(),
            value: value.into().0,
        })
    }

    /// Require presence unless another field matches. Comparison follows [`Rule::required_if`].
    pub fn present_unless(field: impl Into<String>, value: impl Into<RuleValue>) -> Self {
        Self(Kind::PresentUnless {
            field: field.into(),
            value: value.into().0,
        })
    }

    /// Require presence when any referenced field is submitted.
    pub fn present_with(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(Kind::PresentWith(values.into_iter().map(Into::into).collect()))
    }

    /// Require presence when all referenced fields are submitted.
    pub fn present_with_all(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(Kind::PresentWithAll(values.into_iter().map(Into::into).collect()))
    }

    /// Require absence when another field matches. Comparison follows [`Rule::required_if`].
    pub fn missing_if(field: impl Into<String>, value: impl Into<RuleValue>) -> Self {
        Self(Kind::MissingIf {
            field: field.into(),
            value: value.into().0,
        })
    }

    /// Require absence unless another field matches. Comparison follows [`Rule::required_if`].
    pub fn missing_unless(field: impl Into<String>, value: impl Into<RuleValue>) -> Self {
        Self(Kind::MissingUnless {
            field: field.into(),
            value: value.into().0,
        })
    }

    /// Require absence when any referenced field is submitted.
    pub fn missing_with(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(Kind::MissingWith(values.into_iter().map(Into::into).collect()))
    }

    /// Require absence when all referenced fields are submitted.
    pub fn missing_with_all(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(Kind::MissingWithAll(values.into_iter().map(Into::into).collect()))
    }

    /// Require at least this many entries in an array or object, or this many uploaded files. Other
    /// values fail with the `array` message.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("tags", [Rule::min_items(1), Rule::max_items(10)]);
    /// ```
    #[must_use]
    pub const fn min_items(min: usize) -> Self {
        Self(Kind::MinItems(min))
    }

    /// Allow at most this many entries in an array or object, or this many uploaded files. Other
    /// values fail with the `array` message.
    #[must_use]
    pub const fn max_items(max: usize) -> Self {
        Self(Kind::MaxItems(max))
    }

    /// Require distinct values in a submitted array, or distinct values of an object. Comparison is
    /// case-sensitive and keeps JSON types, so `1`, `1.0`, and `"1"` are all different. Other values
    /// fail with the `array` message.
    #[must_use]
    pub const fn distinct() -> Self {
        Self(Kind::Distinct)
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
    pub fn contains(values: impl IntoIterator<Item = impl Into<RuleValue>>) -> Self {
        Self(Kind::Contains(values.into_iter().map(|value| value.into().0).collect()))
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
    pub fn doesnt_contain(values: impl IntoIterator<Item = impl Into<RuleValue>>) -> Self {
        Self(Kind::DoesntContain(
            values.into_iter().map(|value| value.into().0).collect(),
        ))
    }

    /// Require a collection with consecutive keys starting at zero, in submitted order.
    /// Arrays and empty objects pass. Numeric object keys must use canonical decimal text.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules, Validate};
    /// #[derive(serde::Deserialize, Validate)]
    /// struct Tags {
    ///     #[validate(list, each(required))]
    ///     tags: Vec<String>,
    /// }
    /// let rules = Rules::new().field("tags", [Rule::list()]).each_value("tags", [Rule::required()]);
    /// ```
    #[must_use]
    pub const fn list() -> Self {
        Self(Kind::List)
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
        Self(Kind::AllowedKeys(keys.into_iter().map(Into::into).collect()))
    }

    /// Require these literal keys to exist in a submitted object or array.
    ///
    /// Null and blank values still count as present keys. Comparison follows
    /// [`Rule::allowed_keys`]. An empty requirement list accepts any collection.
    /// This ordinary rule skips missing fields. Use [`Rule::required`] to require the field.
    ///
    /// ```
    /// use laravel::validation::{Rule, Rules};
    /// let rules = Rules::new().field("preferences", [Rule::required(), Rule::required_keys(["theme"])]);
    /// ```
    pub fn required_keys(keys: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(Kind::RequiredKeys(keys.into_iter().map(Into::into).collect()))
    }

    /// Wrap an application or package rule for use in a [`Rules`](super::Rules) builder.
    ///
    /// ```
    /// use laravel::validation::{Field, Rule, RuleError, Rules, ValidationRule};
    /// struct Available;
    /// impl ValidationRule for Available {
    ///     async fn validate(&self, _: &Field<'_>) -> Result<(), RuleError> { Ok(()) }
    /// }
    /// let rules = Rules::new().field("name", [Rule::bail(), Rule::string(), Rule::custom(Available)]);
    /// ```
    pub fn custom(rule: impl ValidationRule + 'static) -> Self {
        Self(Kind::Custom(CustomRule {
            rule: Arc::new(rule),
            name: None,
        }))
    }

    /// Name a custom rule so [`Rules::message`](super::Rules::message) can override its template.
    ///
    /// The rule must reject input with [`Field::reject`] to use the override.
    /// In a derive attribute, write `phone = PhoneNumberRule` to name a rule.
    /// If the rule wraps another custom rule, the outer name takes precedence.
    ///
    /// ```
    /// use laravel::validation::{Field, Rule, RuleError, Rules, ValidationRule};
    /// struct Available;
    /// impl ValidationRule for Available {
    ///     async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
    ///         Err(field.reject("The :attribute is unavailable."))
    ///     }
    /// }
    /// let rules = Rules::new()
    ///     .field("name", [Rule::custom_named("available", Available)])
    ///     .message("name", "available", "Choose another :attribute.");
    /// ```
    pub fn custom_named(name: &'static str, rule: impl ValidationRule + 'static) -> Self {
        Self(Kind::Custom(CustomRule {
            rule: Arc::new(rule),
            name: Some(name),
        }))
    }

    /// The type check the derive gives a `String` field without a `string` rule. It leaves null to
    /// decoding, which reports the non-optional field as required.
    #[doc(hidden)]
    #[must_use]
    pub const fn __string_type() -> Self {
        Self(Kind::StringType)
    }

    /// The check the derive gives a [`Password`](crate::hash::Password) field: a string of at most
    /// [`MAX_PASSWORD_BYTES`](crate::hash::MAX_PASSWORD_BYTES), so the password can be hashed. It marks
    /// the field's input as a password, and leaves null to decoding.
    #[doc(hidden)]
    #[must_use]
    pub const fn __password() -> Self {
        Self(Kind::Password)
    }

    /// The derive's form of a rule that a field's type implies, such as `uuid` for a `Uuid` field.
    /// The field's `invalid` message words the rule's failure, unless the field overrides the rule's
    /// own message.
    #[doc(hidden)]
    #[must_use]
    pub fn __implied_by_type(self) -> Self {
        Self(Kind::FromType(Box::new(self.0)))
    }

    pub(super) const fn is_bail(&self) -> bool {
        matches!(self.0, Kind::Bail)
    }

    /// Whether this is the check the derive gives a [`Password`](crate::hash::Password) field,
    /// which marks the field's input as a password.
    pub(super) const fn is_password(&self) -> bool {
        matches!(self.0, Kind::Password)
    }

    pub(super) const fn queries_database(&self) -> bool {
        match self.0 {
            #[cfg(feature = "database")]
            Kind::Unique(_) | Kind::Exists(_) => true,
            _ => false,
        }
    }

    pub(super) fn stops_on_failure(&self) -> bool {
        !matches!(self, Self(Kind::Custom(_))) && ValidationRule::implicit(self)
    }
}

impl ValidationRule for Rule {
    async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
        self.0.validate(field).await
    }

    fn implicit(&self) -> bool {
        self.0.implicit()
    }
}

#[cfg(feature = "database")]
impl From<super::Unique> for Rule {
    fn from(rule: super::Unique) -> Self {
        Self(Kind::Unique(rule))
    }
}

#[cfg(feature = "database")]
impl From<super::Exists> for Rule {
    fn from(rule: super::Exists) -> Self {
        Self(Kind::Exists(rule))
    }
}

/// Matches the compiled pattern anywhere in the text, as [`Rule::regex`] does, for a [`Regex`]
/// you built yourself, such as with [`RegexBuilder`](regex::RegexBuilder).
///
/// ```
/// use laravel::validation::{Rule, regex::RegexBuilder};
///
/// let pattern = RegexBuilder::new(r"\A[a-z]+\z").size_limit(1 << 16).build()?;
/// let rule = Rule::from(pattern);
/// # Ok::<(), laravel::validation::regex::Error>(())
/// ```
///
/// [`Regex`]: regex::Regex
impl From<regex::Regex> for Rule {
    fn from(pattern: regex::Regex) -> Self {
        Self(Kind::Regex(pattern))
    }
}

impl Kind {
    async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
        use super::messages::Message;
        use super::presence::{
            accepted, all_empty, all_filled, all_present, any_empty, any_filled, any_present, declined, empty, filled,
            missing, present,
        };
        use super::{collections, dates, files, numeric, presence, text};
        let failure = match self {
            Self::Bail => None,
            Self::Custom(rule) => {
                let field = Field {
                    message_key: field.message_key.or(rule.name),
                    ..*field
                };
                return rule.rule.validate(&field).await;
            }
            Self::FromType(rule) => {
                let field = Field {
                    from_type: true,
                    ..*field
                };
                return Box::pin(rule.validate(&field)).await;
            }

            Self::Required => presence::expect(field, "required", filled),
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

            Self::String => (!field.value.is_some_and(Value::is_string)).then(|| Message::rule("string")),
            Self::StringType => text::string_type(field).map(Message::implied_by_type),
            Self::Password => text::string_type(field).or_else(|| text::password(field)),
            Self::MinLength(min) => text::min_length(field, *min),
            Self::MaxLength(max) => text::max_length(field, *max),
            Self::Ascii => text::string(field, "ascii", str::is_ascii),
            Self::Alpha => text::string(field, "alpha", text::alpha),
            Self::AlphaNum => text::string_or_number(field, "alpha_num", text::alpha_num),
            Self::AlphaDash => text::string_or_number(field, "alpha_dash", text::alpha_dash),
            Self::Lowercase => text::string(field, "lowercase", text::lowercase),
            Self::Uppercase => text::string(field, "uppercase", text::uppercase),
            Self::Email => text::string(field, "email", super::addresses::valid_email),
            Self::UrlSchemes(schemes) => text::string(field, "url", |s| super::addresses::valid_url(s, schemes)),
            Self::HexColor => text::string(field, "hex_color", text::hex_color),
            Self::Ip => text::string(field, "ip", text::ip),
            Self::Ipv4 => text::string(field, "ipv4", text::ipv4),
            Self::Ipv6 => text::string(field, "ipv6", text::ipv6),
            Self::MacAddress => text::string(field, "mac_address", text::mac_address),
            Self::Json => text::json(field),
            Self::Uuid(version) => text::string(field, "uuid", |s| text::valid_uuid(s, *version)),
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
            // Erase auth and database futures so callers don't inherit their type depth...
            Self::CurrentPassword => super::passwords::current_password(field).boxed().await?,
            #[cfg(feature = "database")]
            Self::Unique(rule) => rule.check(field).boxed().await?,
            #[cfg(feature = "database")]
            Self::Exists(rule) => rule.check(field).boxed().await?,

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
            Self::AfterToday => dates::against_today(field, "after_today", Ordering::is_gt),
            Self::TodayOrAfter => dates::against_today(field, "today_or_after", Ordering::is_ge),
            Self::BeforeToday => dates::against_today(field, "before_today", Ordering::is_lt),
            Self::TodayOrBefore => dates::against_today(field, "today_or_before", Ordering::is_le),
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

            Self::File => files::file(field)?,
            Self::Image => files::image(field)?,
            Self::Mimes(extensions) => files::mimes(field, extensions)?,
            Self::Extensions(extensions) => files::extensions(field, extensions)?,
            Self::MinKilobytes(min) => files::min_kilobytes(field, *min)?,
            Self::MaxKilobytes(max) => files::max_kilobytes(field, *max)?,
        };
        failure.map_or(Ok(()), |failure| Err(RuleError::invalid(field.message(&failure))))
    }

    fn implicit(&self) -> bool {
        match self {
            Self::Custom(rule) => rule.rule.implicit(),
            Self::FromType(rule) => rule.implicit(),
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
            | Self::CurrentPassword
            | Self::String
            | Self::StringType
            | Self::Password
            | Self::MinLength(_)
            | Self::MaxLength(_)
            | Self::Ascii
            | Self::Alpha
            | Self::AlphaNum
            | Self::AlphaDash
            | Self::Lowercase
            | Self::Uppercase
            | Self::Email
            | Self::UrlSchemes(_)
            | Self::HexColor
            | Self::Ip
            | Self::Ipv4
            | Self::Ipv6
            | Self::MacAddress
            | Self::Json
            | Self::Uuid(_)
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
            | Self::AfterToday
            | Self::TodayOrAfter
            | Self::BeforeToday
            | Self::TodayOrBefore
            | Self::Before(_)
            | Self::BeforeOrEqual(_)
            | Self::MinItems(_)
            | Self::MaxItems(_)
            | Self::List
            | Self::AllowedKeys(_)
            | Self::RequiredKeys(_)
            | Self::Contains(_)
            | Self::DoesntContain(_)
            | Self::Distinct
            | Self::File
            | Self::Image
            | Self::Mimes(_)
            | Self::Extensions(_)
            | Self::MinKilobytes(_)
            | Self::MaxKilobytes(_) => false,
            #[cfg(feature = "database")]
            Self::Unique(_) | Self::Exists(_) => false,
        }
    }
}

#[derive(Clone)]
struct CustomRule {
    rule: Arc<dyn ErasedRule>,
    name: Option<&'static str>,
}

trait ErasedRule: Send + Sync {
    fn validate<'a>(&'a self, field: &'a Field<'_>) -> BoxFuture<'a, Result<(), RuleError>>;
    fn implicit(&self) -> bool;
}

impl<T: ValidationRule + 'static> ErasedRule for T {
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
