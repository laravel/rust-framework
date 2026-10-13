# Validation

- [Typed Input](#typed-input)
- [Validation Responses](#validation-responses)
- [Validating in a Handler](#validating-in-a-handler)
- [Rules](#rules)
- [Conditional Rules](#conditional-rules)
- [Custom Messages and Labels](#custom-messages-and-labels)
- [Custom Rules](#custom-rules)
- [Asynchronous Checks](#async-rules)
- [Stopping on a Field's First Failure](#bail)
- [Nested Objects](#nested-objects)
- [Validating Lists](#validating-lists)
- [Collection Keys](#collection-keys)
- [Errors and Old Input](#errors-and-old-input)
- [Testing](#testing)

<a name="typed-input"></a>
## Typed Input

Declare a form's input as a Rust struct, derive `Deserialize` and `Validate`, and take `Valid<T>` as the handler's last argument:

```rust
use laravel::validation::{Valid, Validate};
use serde::Deserialize;

#[derive(Deserialize, Validate)]
struct NewUser {
    #[validate(required, max_length = 100)]
    name: String,
    #[validate(max_length = 100)]
    nickname: Option<String>,
}

pub async fn store(Valid(user): Valid<NewUser>) -> laravel::Result<Redirect> {
    // Store the user...
    Redirect::route(users::index, ())
}
```

The handler receives input that fits both the type and its rules. A `String` field already requires string input; there is no need to repeat `string` in its annotation. `Option<T>` accepts missing or null input, and supplies Laravel Classic's `nullable` behavior. Adding `required` still rejects missing, null and empty values.

The returned input contains the struct's declared fields, including fields without rule annotations. Serde ignores other submitted keys by default; use `#[serde(deny_unknown_fields)]` to reject them. Fields declared as maps or `serde_json::Value` retain their contents.

Input comes from the query string and request body, as with [`Request`](requests.md). The application's input middleware runs first, so trimming and empty-string conversion apply before validation. Rules inspect the submitted values, before serde defaults can replace missing fields. Decoding errors and rule errors are collected together: an invalid type in one field does not hide a length error in another.

The derive supports named structs, serde `rename`, `rename_all`, `alias`, defaults and skipped fields. It recognizes `String` and `Option` in the field's type syntax. For type aliases or serde transformations such as `flatten` and `deserialize_with`, implement `Validate` yourself. Literal dots in serde field names are not supported by the derive; dots in rule paths identify nested fields. Add bare `#[validate]` to a nested object or typed list to apply the child type's own rules. Declaring a nested field alone only checks its decoded shape.

<a name="validation-responses"></a>
## Validation Responses

When validation fails:

- JSON requests and routes in the `api` group receive `422` with `message` and `errors`, where each field has an array of messages.
- Browser forms in the `web` group redirect back with errors and old input in the session. Password fields are excluded from old input.
- Inertia forms use the same redirect and session errors. The next page receives its `errors` prop; redirects after `PUT`, `PATCH` and `DELETE` become `303` responses. Errors survive an asset-version reload.

An invalid JSON/API request receives a response like this:

```json
{
    "message": "The name field is required. (and 1 more error)",
    "errors": {
        "name": ["The name field is required."],
        "items.0.name": ["The items.0.name field is required."]
    }
}
```

Each field can have multiple messages. Nested fields use dotted keys, such as `items.0.name` for the first item's name. The top-level `message` contains the first error and a count of the remaining messages.

Routes without a session receive `422` instead of a form redirect. Use explicit validation when the handler needs to render a custom form response with its errors.

<a name="validating-in-a-handler"></a>
## Validating in a Handler

Call `request.validate::<T>().await` when the handler needs to catch validation errors. Using `?` gives the same responses as `Valid<T>`:

```rust
let user: NewUser = request.validate().await?;
```

To return a custom form response, catch the errors and return the form's view or fragment with `422`:

```rust
use laravel::validation::ValidationError;

let user = match request.validate::<NewUser>().await {
    Ok(user) => user,
    Err(ValidationError::Invalid(errors)) => {
        return Ok(Response::new((
            StatusCode::UNPROCESSABLE_ENTITY,
            view("users.create", data! { name => request.string("name") })
                .with_errors(errors)
                .fragment("form"),
        )));
    }
    Err(ValidationError::Failed(error)) => return Err(error),
};

// Store the user...
```

The form's template can use the submitted `name` and `errors.name[0]`. The framework cannot choose the application's form view or the data it needs, so rendering stays in the handler.

`Request::validate` returns `Result<T, ValidationError>`. `Invalid` contains field errors; `Failed` contains an operational error, such as a database outage during an async rule. Returning either error with `?` converts it into the underlying framework error: field errors keep the normal JSON or redirect response, and operational errors reach the exception handler unchanged.

To handle a particular operational failure yourself, match `ValidationError::Failed(error)` with an `error.is::<YourError>()` guard. Other failures can still be returned. Failure arms that return exit the handler; the success value remains available below the match.

For dynamic rules or explicit nested paths, implement the same trait the derive implements:

```rust
use laravel::validation::{Rule, Rules, Validate};

impl Validate for NewUser {
    fn rules() -> Rules {
        Rules::new()
            .field("name", [Rule::Required, Rule::String, Rule::MaxLength(100)])
            .field("nickname", [Rule::String, Rule::MaxLength(100)])
            .nullable("nickname")
    }
}
```

Use this implementation instead of deriving `Validate`. Field paths use dot notation, such as `address.city` and `items.0.name`. `Rules::validate(input).await` checks a normalized JSON object directly and returns the same `ValidationError` as `request.validate()`; it does not decode a type or capture input for an automatic form redirect.

<a name="rules"></a>
## Rules

The built-in rules are:

| Attribute | Builder rule | Behavior |
| --- | --- | --- |
| `bail` | `Rule::Bail` | Stop this field after its first rule failure; other fields continue. |
| `required` | `Rule::Required` | Present and nonempty: missing, null, blank strings and empty collections fail; `0` and `false` pass |
| `string` | `Rule::String` | A string, without converting numbers or booleans to text |
| `max_length = 100` | `Rule::MaxLength(100)` | A string of at most 100 Unicode scalar values |
| `min_items = 1` | `Rule::MinItems(1)` | At least this many array or object entries |
| `max_items = 10` | `Rule::MaxItems(10)` | At most this many array or object entries |
| `list` | `Rule::List` | Consecutive keys starting at zero, in submitted order |
| `allowed_keys("theme", "locale")` | `Rule::allowed_keys(["theme", "locale"])` | Only the configured literal keys may appear |
| `required_keys("theme")` | `Rule::required_keys(["theme"])` | Every configured literal key exists, regardless of its value |
| `contains("editor", "reviewer")` | `Rule::contains(["editor", "reviewer"])` | Every configured value appears in the collection |
| `doesnt_contain("admin", "root")` | `Rule::doesnt_contain(["admin", "root"])` | None of the configured values appear in the collection |
| `distinct` | `Rule::Distinct` | Strictly distinct submitted values throughout a collection |
| `required_if("delivery", "ship")` | `Rule::required_if("delivery", "ship")` | A nonempty value when another field matches |
| `required_with("phone", "contact_name")` | `Rule::required_with(["phone", "contact_name"])` | A nonempty value when any named field is nonempty |
| `prohibited_if("delivery", "pickup")` | `Rule::prohibited_if("delivery", "pickup")` | An empty or absent value when another field matches |
| `confirmed` | `Rule::Confirmed` | The same submitted value in `<name>_confirmation` |

### Text and Choices

| Attribute | Builder rule | Behavior |
| --- | --- | --- |
| `min_length = 3` | `Rule::MinLength(3)` | A string of at least 3 Unicode scalar values |
| `ascii` | `Rule::Ascii` | ASCII characters, including control characters |
| `alpha` | `Rule::Alpha` | Unicode letters and combining marks |
| `alpha_num` | `Rule::AlphaNum` | Unicode letters, marks and numbers |
| `alpha_dash` | `Rule::AlphaDash` | Letters, marks, numbers, dashes and underscores |
| `lowercase` | `Rule::Lowercase` | Unchanged by Unicode lowercasing |
| `uppercase` | `Rule::Uppercase` | Unchanged by Unicode uppercasing |
| `starts_with("pre", "alt")` | `Rule::starts_with(["pre", "alt"])` | At least one configured prefix |
| `ends_with(".jpg", ".png")` | `Rule::ends_with([".jpg", ".png"])` | At least one configured suffix |
| `doesnt_start_with("_")` | `Rule::doesnt_start_with(["_"])` | None of the configured prefixes |
| `doesnt_end_with(".exe")` | `Rule::doesnt_end_with([".exe"])` | None of the configured suffixes |
| `one_of("draft", "published")` | `Rule::one_of(["draft", "published"])` | One of the configured choices |
| `not_one_of("admin", "root")` | `Rule::not_one_of(["admin", "root"])` | None of the configured choices |
| `same("password")` | `Rule::same("password")` | Strictly equal to the referenced submitted value |
| `different("username")` | `Rule::different("username")` | Different from the referenced submitted value; a missing reference passes |
| `digits = 3` | `Rule::Digits(3)` | Exactly 3 ASCII digits |
| `digits_between(2, 4)` | `Rule::DigitsBetween(2, 4)` | Between 2 and 4 ASCII digits, inclusively |
| `min_digits = 3` | `Rule::MinDigits(3)` | At least 3 ASCII digits |
| `max_digits = 6` | `Rule::MaxDigits(6)` | At most 6 ASCII digits |

`alpha`, `alpha_num` and `alpha_dash` accept Unicode characters by default. Combine them with `ascii` when an identifier should use ASCII only. Punctuation and digits alone satisfy both `lowercase` and `uppercase`; these rules check casing rather than requiring letters.

`one_of` and `not_one_of` correspond to Laravel Classic's `in` and `not_in` rules. Choice parameters are strings. Both rules compare a scalar's text representation against those choices: `one_of("1")` accepts both a string `"1"` and an integer `1`. A typed `String` field still rejects numeric input. Choices apply to scalar values; use `each(one_of("draft", "published"))` to check a typed list. Empty prefix and suffix parameters never match. Digit rules count ASCII digits, without signs, decimal points or whitespace; string fields preserve leading zeroes.

`same` and `different` do not coerce values. Strings and numbers differ, as do integers and floating point values. Object comparisons include key order, as in Laravel Classic. JSON arrays and objects remain distinct shapes in Omega.

### Numeric Bounds

| Attribute | Builder rule | Behavior |
| --- | --- | --- |
| `min_value = 1` | `Rule::min_value(1)` | Numeric value greater than or equal to the bound |
| `max_value = 100` | `Rule::max_value(100)` | Numeric value less than or equal to the bound |
| `between(-0.5, 5.0)` | `Rule::between(-0.5, 5.0)` | Numeric value within the inclusive interval |

These rules measure numbers rather than string length or collection size. They accept JSON numbers and finite numeric strings, including signed values, fractions and scientific notation. Booleans and collections fail with the `numeric` message. Missing values and blank strings follow ordinary-rule behavior; `Option<T>` supplies nullable handling.

Comparisons preserve the submitted decimal digits, including large integers, JSON numbers and fractional numeric strings, without converting them to floating point. JSON numbers retain their original decimal representation. Comparisons use original input, so a numeric string is checked before decoding it into a Rust float. Floating-point bounds use Rust's decimal display representation. Scientific exponents must fit `i64`.

The Rust field type still controls decoding. A quantity declared as `u32` rejects negative or fractional input even when it falls within the declared bounds. Use a string field when the application needs to retain decimal text exactly. For decimal-place checks and numeric increments, use the [decimal and multiple rules](#decimal-places-and-multiples).

```rust
use laravel::validation::Validate;
use serde::Deserialize;

#[derive(Deserialize, Validate)]
struct Order {
    #[validate(required, min_value = 1, max_value = 100)]
    quantity: u32,
    #[validate(between(0.0, 5.0))]
    rating: Option<f64>,
    #[validate(max_value = 18446744073709551615)]
    serial: u64,
}
```

Attributes accept integer and finite float literals, including negatives. Unsuffixed integer bounds preserve values up to `u128::MAX` or down to `i128::MIN`; explicit Rust numeric suffixes also work. Manual builders accept Rust numeric primitives through `validation::Number`, or use `Rule::MinValue(1.into())` and `Rule::MaxValue(100.into())`. Reversed intervals and nonfinite manual bounds fail validation without panicking.

These rules support labels, `each(...)`, `bail` and custom message keys `min_value`, `max_value` and `between`. Non-numeric values use `numeric`. Messages follow Laravel Classic's numeric branches. Unlike Classic's overloaded `min`, `max` and `between`, no separate `numeric` rule is needed to select numeric measurement.

<a name="decimal-places-and-multiples"></a>
### Decimal Places and Multiples

| Attribute | Builder rule | Behavior |
| --- | --- | --- |
| `decimal(2)` | `Rule::decimal(2)` | A numeric value with exactly two written decimal places |
| `decimal(2, 4)` | `Rule::decimal_between(2, 4)` | A numeric value with between two and four written decimal places, inclusively |
| `multiple_of = 0.01` | `Rule::multiple_of(0.01)` | An exact numeric multiple of the configured divisor |

```rust
use laravel::validation::Validate;
use serde::Deserialize;

#[derive(Deserialize, Validate)]
struct NewProduct {
    #[validate(required, decimal(2))]
    price: String,
    #[validate(required, multiple_of = 12)]
    quantity: u32,
    #[validate(decimal(2, 4))]
    measurement: Option<String>,
}
```

`decimal(2)` checks the written digits after the decimal point. Strings such as `"12.00"` and `"12.50"` pass; `"12"`, `"12.5"` and `"12.500"` fail. Plain numeric text may have a sign, leading zeroes or an omitted integer part, such as `"-.50"`. Digits are ASCII. Scientific notation fails this rule. `decimal(0)` allows integers and a trailing decimal point such as `"12."`. Add a numeric bound such as `min_value = 0` when negative values should fail too.

Rules check normalized input before decoding into the struct. A `String` price preserves its decimal text in the handler. HTML forms submit strings, and JSON clients may send `{"price":"12.00"}` or `{"price":12.00}`: both preserve two decimal places and pass `decimal(2)`. A JSON number constructed from a Rust or JavaScript float has only the digits its serializer writes; prefer decimal strings when controlling scale. The same form string can pass its rule and then decode into an `f64` field, but that handler receives an approximate numeric value rather than the original spelling.

Use `laravel::numeric::Decimal` (BigDecimal) for exact amounts directly in a validated struct, whether or not the application uses a database. Omega's request decoder preserves form strings, quoted JSON decimals and numeric JSON decimals for ordinary fields, including `Option<Decimal>`, collections and nested structs. Decimal serializes back to a JSON string, protecting precision in clients. Use quoted decimal strings with Serde's `untagged`/`flatten` buffering or direct `serde_json` deserialization: those paths can convert numeric input through floating point before Decimal sees it. See [database decimal storage](database.md#dates-timestamps-and-decimals) for native precision/scale limits and SQLite's TEXT requirement.

`multiple_of` checks the numeric value using exact decimal arithmetic. For amounts expressible in cents, `multiple_of = 0.01` accepts `"12"`, `"12.5"`, `"12.50"` and `"12.500"`, while rejecting `"12.345"`. It supports signed values and scientific notation, following the finite numeric input domain of the bounds rules. Cases such as `0.9` with divisor `0.3` and large integer strings are checked without floating-point division. Floating-point divisor literals use their Rust decimal display representation; unsuffixed integer literals preserve `i128`/`u128` precision.

Negative divisors are allowed. Zero input is a multiple of every finite nonzero divisor; zero or nonfinite divisors fail validation without panicking. The derive rejects reversed decimal ranges and malformed arguments at compile time. Reversed ranges in manual builders fail validation. Neither rule rewrites input, and the Rust type still controls decoding.

Both rules support labels, `each(...)`, `bail`, custom messages and nullable input. Missing values and blank strings skip ordinary rules; add `required` when they must fail. Their message keys remain `decimal` and `multiple_of`, including for nonnumeric submitted values. Default messages follow Laravel Classic: “The price field must have 2 decimal places.” and “The quantity field must be a multiple of 12.” `:decimal` is the exact count or range such as `2-4`; `:value` is the divisor. Use `messages(decimal = "The :attribute needs :decimal decimal places.")` or declare the same override inside `each(...)`.

### Comparing Numeric Fields

| Attribute | Builder rule | Behavior |
| --- | --- | --- |
| `gt("minimum")` | `Rule::gt("minimum")` | Greater than the referenced number |
| `gte("minimum")` | `Rule::gte("minimum")` | Greater than or equal to the referenced number |
| `lt("price")` | `Rule::lt("price")` | Less than the referenced number |
| `lte("price")` | `Rule::lte("price")` | Less than or equal to the referenced number |

```rust
use laravel::validation::Validate;
use serde::Deserialize;

#[derive(Deserialize, Validate)]
struct PriceRange {
    #[validate(required, min_value = 0, label = "minimum price")]
    minimum: u64,
    #[validate(required, gte("minimum"), label = "maximum price")]
    maximum: u64,
    #[validate(lte("maximum"))]
    discount: Option<f64>,
}
```

These rules use the same precise decimal comparisons as numeric bounds. Both submitted values must be numbers or finite numeric strings; strings are measured numerically rather than by their length. Missing values and blank strings on the field being validated follow ordinary-rule behavior, and `Option<T>` supplies nullable handling. A submitted nonnumeric value fails with `numeric`. A missing, null, blank or nonnumeric reference fails the comparison, including when the referenced field is nullable. Add `required` to a reference when it must be submitted.

References are input paths relative to the declaring object, as with [conditional rules](#conditional-rules). Inside a typed list, `"minimum"` refers to that entry's minimum. Dotted paths such as `"limits.floor"` address children, and declared fields resolve their serde aliases with the primary name taking precedence. In scalar `each(...)` rules, references use the list's enclosing object. The derive checks reference syntax, including rejecting wildcards; it does not check that the referenced field exists. A numeric-looking reference such as `"10"` always names an input field; it is never interpreted as an inline bound. Use `min_value`, `max_value` or `between` for literal limits.

Default messages follow Laravel Classic's numeric wording, such as “The maximum price field must be greater than or equal to 10.” `:value` contains the referenced number, or its friendly label when the reference is invalid or absent; `:other` always contains its friendly label. For example, `messages(gte = "The :attribute must be at least :other (:value).")` works alongside labels, `bail` and `each(...)`. The message keys are `gt`, `gte`, `lt` and `lte`; nonnumeric submitted values use `numeric`.

### Calendar Dates

| Attribute | Builder rule | Behavior |
| --- | --- | --- |
| `date` | `Rule::Date` | A real calendar date in `YYYY-MM-DD`, with a year from `0001` through `9999` |
| `date_equals("starts_on")` | `Rule::date_equals("starts_on")` | A calendar date equal to the referenced date, or a timestamp representing the same instant |
| `after("starts_on")` | `Rule::after("starts_on")` | A calendar date strictly after the referenced date |
| `after_or_equal("starts_on")` | `Rule::after_or_equal("starts_on")` | A calendar date on or after the referenced date |
| `before("ends_on")` | `Rule::before("ends_on")` | A calendar date strictly before the referenced date |
| `before_or_equal("ends_on")` | `Rule::before_or_equal("ends_on")` | A calendar date on or before the referenced date |

```rust
use laravel::time::civil::Date;
use laravel::validation::{Valid, Validate};
use serde::Deserialize;

#[derive(Deserialize, Validate)]
struct Booking {
    #[validate(required, date, label = "arrival date")]
    starts_on: Date,
    #[validate(required, date, after_or_equal("starts_on"), label = "departure date")]
    ends_on: Date,
}

async fn store(Valid(booking): Valid<Booking>) -> String {
    format!("Booking starts in {}", booking.starts_on.year())
}
```

An HTML `<input type="date" name="starts_on">` submits a string such as `2024-02-29`. Rules check that submitted text, then Serde uses Jiff's `Deserialize` implementation to build a `Date`. The handler receives a typed date, and serialization produces a calendar date string again. `laravel::time` re-exports Jiff, so this example needs no separate dependency. Use `String` instead when the handler needs the submitted text, or `Option<Date>` for nullable dates.

Parsing requires ASCII digits, a four-digit positive year, two-digit month and day, and a real Gregorian calendar date. Leap years are checked; `2024-02-29` passes while `2023-02-29` and `2024-04-31` fail. Rules operate on normalized input. Relative dates, alternate formats, timestamps and time zones are not accepted by `date`. Use [`datetime`](#date-times) for timestamps or [`date_format`](#date-formats) for alternate formats.

Comparisons accept two calendar dates or two [timestamps](#date-times), even without a separate format rule. Mixing the kinds fails: a calendar date has no time or offset from which to determine an instant. References use the [same object-relative paths](#conditional-rules) as other field comparisons, including declared serde aliases and dotted paths. References in typed list entries stay within that entry; scalar `each(...)` rules use the list's enclosing object. Missing, null or malformed references fail the comparison, including when the referenced field is nullable. Parameters always name fields, never literal dates or expressions such as `"tomorrow"`.

Default messages follow Laravel Classic's wording, such as “The departure date field must be a date after or equal to arrival date.” `:date` and `:other` contain the referenced field's friendly label, or its referenced path with underscores replaced by spaces when no label is declared. Use `messages(after_or_equal = "The :attribute must be on or after :date.")` to customize a comparison. Invalid submitted dates use the `date` key, including on comparison rules. Labels, `bail`, nullable entries and custom messages inside `each(...)` work as with other rules. Identical date errors from multiple rules on one field are reported once.

<a name="date-times"></a>
### Date-Times

`datetime`, or `Rule::DateTime` in a builder, requires an RFC 3339 timestamp with seconds and an explicit UTC offset. Use [`laravel::time::Timestamp`](time.md) to receive a typed instant:

```rust
use laravel::time::Timestamp;
use laravel::validation::{Valid, Validate};
use serde::Deserialize;

#[derive(Deserialize, Validate)]
struct Appointment {
    #[validate(required, datetime, label = "start time")]
    starts_at: Timestamp,
    #[validate(bail, required, datetime, after_or_equal("starts_at"), label = "end time")]
    ends_at: Timestamp,
}

async fn store(Valid(appointment): Valid<Appointment>) -> String {
    format!("Appointment starts at {}", appointment.starts_at)
}
```

Accepted input has the form `YYYY-MM-DDTHH:MM:SSZ` or `YYYY-MM-DDTHH:MM:SS+05:30`, optionally with one through nine fractional digits after the seconds. For example, `2024-02-29T09:30:00.123456789-05:00` passes. Years use four ASCII digits, including `0000`; the calendar date must be real, hours are `00`–`23`, and minutes and seconds are `00`–`59`. Offsets are `Z` or signed `HH:MM`, with hours below 24 and minutes below 60. Lowercase `t` and `z` are accepted, as is `-00:00`. The resulting instant must fit Jiff's supported timestamp range.

Offset-less local times, spaces in place of `T`, named time-zone annotations, Unix numbers and alternate date formats fail. Leap seconds and fractions longer than nine digits are rejected. An HTML `<input type="datetime-local">` submits no offset, so its value needs an explicit offset before it can satisfy `datetime`. Validation does not choose a time zone for the application.

Rules check normalized submitted text before Serde decodes it. A `Timestamp` serializes in UTC with `Z`, preserving nanosecond precision; a `String` field keeps its submitted offset and text. Use `Option<Timestamp>` for nullable input, or `each(datetime)` for scalar lists. Jiff's own parser accepts a wider range of representations; `datetime` enforces this input contract.

The `date_equals`, `after`, `after_or_equal`, `before` and `before_or_equal` rules compare timestamps as instants at nanosecond precision. `2024-02-29T09:30:00-05:00` and `2024-02-29T14:30:00Z` are equal, so equality and inclusive comparisons pass and strict comparisons fail. References, aliases, labels and list scopes work as described for calendar dates.

The format message key is `datetime`, with Laravel Classic's date wording: “The start time field must be a valid date.” Customize it with `messages(datetime = "The :attribute needs a timestamp with an offset.")`, including inside `each(...)`. Comparisons retain their existing keys and wording; malformed submitted values on a comparison use `date`. Add `bail` before a format rule and comparison when only the first failure should be shown, as in the example above.

<a name="date-formats"></a>
### Date Formats

`date_format(...)` checks text against one or more Jiff strftime formats. Formats use percent directives, such as `%Y` for the year, `%m` for the month and `%d` for the day:

```rust
use laravel::time::civil::Date;
use laravel::validation::Validate;
use serde::Deserialize;

#[derive(Deserialize, Validate)]
struct Profile {
    #[validate(required, date_format("%d/%m/%Y", "%Y-%m-%d"))]
    birthday: String,
    #[validate(date_format("%H:%M"))]
    reminder: Option<String>,
    #[validate(date_format("%Y-%m-%dT%H:%M"))]
    local_meeting: Option<String>,
}

// After validation, parse an alternate format explicitly:
let birthday = Date::strptime("%d/%m/%Y", "29/02/2024")?;
```

Input must describe a real calendar date or a time with an hour, and must round-trip to exactly the same text using its format. Thus `%d/%m/%Y` rejects `29/02/2023` and `1/02/2024`. When a format includes both date and time, both must be valid. Request normalization happens first. A local time does not select a timezone or determine an instant.

Formats are checked at compile time in the derive. Manual rules use the fallible `Rule::date_format(["%d/%m/%Y", "%Y-%m-%d"])?` builder. Incomplete dates such as `%Y-%m`, literal-only formats, and format-only directives such as `%Z` are rejected. Use numeric offsets for formatted timestamps and the separate `timezone` rule for named zones. See [Jiff's strftime reference](https://docs.rs/jiff/latest/jiff/fmt/strtime/index.html) for directives.

This rule validates text; it does not change Serde's decoding format. Keep alternate-format fields as `String` and parse them afterward with Jiff. `date_equals` and before/after comparisons still require canonical calendar dates or RFC 3339 timestamps; they do not infer formats from `date_format`. Usually choose `date_format` instead of combining it with `date` or `datetime`.

The default message is “The birthday field must match the format %d/%m/%Y, %Y-%m-%d.” The `:format` placeholder lists all accepted formats. Customize it with `messages(date_format = "Use day/month/year for :attribute.")`. Nullable fields, labels, `bail` and `each(date_format(...))` work as with other rules.

### Timezones

`timezone`, or `Rule::Timezone`, requires a name in the IANA timezone database Jiff reads, such as `America/Chicago`, `Europe/Paris` or `UTC`. Jiff reads the system's copy of the database, falling back to its bundled copy when the system has none. Database aliases such as `US/Central` and case-insensitive names are accepted. Numeric offsets and POSIX timezone expressions fail. The rule does not rewrite submitted names or restrict them by country or region.

```rust
#[derive(serde::Deserialize, laravel::validation::Validate)]
struct Preferences {
    #[validate(required, timezone)]
    timezone: String,
}
```

Use the name with `laravel::time::tz::TimeZone::get(&preferences.timezone)` when a handler needs a timezone. The default message is “The timezone field must be a valid timezone.” Lists can use `each(timezone)`.

### Formats

| Attribute | Builder rule | Behavior |
| --- | --- | --- |
| `email` | `Rule::Email` | A single email address, including international local parts and domains |
| `url` | `Rule::Url` | An absolute HTTP or HTTPS URL with an explicit scheme and host |
| `url("https")` | `Rule::url(["https"])` | An absolute URL using one of the configured schemes, with a host |
| `hex_color` | `Rule::HexColor` | A `#` followed by 3, 4, 6 or 8 hexadecimal digits |
| `ip` | `Rule::Ip` | An IPv4 or IPv6 address |
| `ipv4` | `Rule::Ipv4` | An IPv4 address |
| `ipv6` | `Rule::Ipv6` | An IPv6 address |
| `mac_address` | `Rule::MacAddress` | Six hexadecimal pairs separated by colons or hyphens, or three dotted groups |
| `json` | `Rule::Json` | Valid JSON text, including scalar JSON such as `null` or `12` |
| `uuid` | `Rule::Uuid` | A canonical hexadecimal UUID; nil and max UUIDs also pass |
| `uuid = 7` | `Rule::uuid(7)` | A canonical UUID of the specified version, from 1 through 8; 0 requires nil |
| `ulid` | `Rule::Ulid` | A canonical ULID, case-insensitively |
| `base64` | `Rule::Base64` | Canonical padded Base64, without whitespace or URL-safe substitutions |

Use `required` when an empty format field should fail. Ordinary format rules skip missing values and blank strings. `json` validates a string's contents, without replacing the string with parsed JSON.

UUID and ULID fields can be `String`, preserving the normalized submitted text, or `uuid::Uuid` and `ulid::Ulid`, receiving parsed values. IP fields can use `std::net::IpAddr`, `Ipv4Addr` or `Ipv6Addr`; Serde supports these standard library types directly. For identifier types, add `uuid = { version = "1", features = ["serde"] }` or `ulid = { version = "1", features = ["serde"] }` to your application's dependencies.

```rust
use laravel::validation::Validate;
use serde::Deserialize;

#[derive(Deserialize, Validate)]
struct CreateEndpoint {
    #[validate(required, uuid = 7)]
    account_id: uuid::Uuid,
    #[validate(required, ulid)]
    request_id: ulid::Ulid,
    #[validate(required, ip)]
    address: std::net::IpAddr,
    #[validate(ipv4)]
    fallback: Option<std::net::Ipv4Addr>,
}
```

Rules check submitted text before typed decoding. UUIDs always need the 36-character hyphenated format, without braces or a URN prefix, even though the UUID parser accepts those alternatives. Bare `uuid` checks the format without requiring a particular version or variant. `uuid = 1` through `uuid = 8` also require the RFC variant; `uuid = 0` accepts only the all-zero nil UUID. Invalid version literals fail compilation; unsupported versions in manual builders fail validation. All variants use the `uuid` message key. Parsed UUIDs serialize in lowercase, ULIDs in uppercase, and IP addresses in their standard display format; choose `String` to preserve the submitted spelling. These rules support `each(...)`, nullable fields, labels, custom messages and `bail`.

`email` checks mailbox syntax and validates domain names through IDNA. Plus addressing, quoted local parts and Unicode addresses are accepted. Display names (`Taylor <taylor@example.com>`), comments, bracketed IP domain literals, trailing domain dots and control characters are rejected. A single-label domain such as `localhost` is allowed; there is no list of permitted top-level domains. The local part is limited to 64 UTF-8 bytes, and the complete address to 254 bytes after converting the domain to ASCII for checking.

`url` allows HTTP and HTTPS by default. `url("https", "wss")` replaces those defaults with a case-insensitive scheme list. URLs need an explicit `scheme://` and a host; relative paths and `mailto:` addresses fail. Ports, localhost, IPv4, IPv6, credentials and international domains are supported. Whitespace, control characters, backslashes, malformed percent escapes and missing or extra slashes before the host are rejected instead of repaired by the parser. Percent-encoded spaces such as `%20` are accepted.

Neither rule rewrites the submitted string. Email case and Unicode, URL casing, explicit ports and path segments remain as submitted. These rules check syntax without performing DNS, mailbox or HTTP checks. Use an async custom rule for service checks. Missing and blank values follow ordinary-rule behavior; add `required` when necessary. `Option<T>` remains nullable, and both rules support `each(...)`, labels, `bail` and `messages(email = "...", url = "...")`.

```rust
use laravel::validation::Validate;
use serde::Deserialize;

#[derive(Deserialize, Validate)]
struct Contact {
    #[validate(required, email)]
    email: String,
    #[validate(url)]
    website: Option<String>,
    #[validate(url("https"), messages(url = "Please enter an HTTPS callback URL."))]
    callback: String,
}
```

### Regular Expressions

| Attribute | Builder rule | Behavior |
| --- | --- | --- |
| `regex = r"\A[A-Z]+\z"` | `Rule::regex(r"\A[A-Z]+\z")?` | Submitted string or numeric text matches the pattern |
| `not_regex = r"(?i)admin|root"` | `Rule::not_regex(r"(?i)admin|root")?` | Submitted string or numeric text does not match the pattern |

```rust
use laravel::validation::Validate;
use serde::Deserialize;

#[derive(Deserialize, Validate)]
struct Product {
    #[validate(required, regex = r"\A[A-Z]{3}-[0-9]{4}\z")]
    code: String,
    #[validate(not_regex = r"(?i)admin|root")]
    username: Option<String>,
    #[validate(each(required, regex = r"\A\p{L}+\z", messages(regex = "Tag :position needs letters.")))]
    tags: Vec<String>,
}
```

Patterns use the [Rust regex syntax](https://docs.rs/regex/latest/regex/#syntax), without PHP delimiters such as `/.../`. Matching searches anywhere in the text by default; use `\A` and `\z` to require the entire value. Inline flags such as `(?i)` enable case-insensitive matching. Unicode classes are supported; look-around and backreferences are not. Rust's `$` does not allow a final newline unless multiline mode is enabled, unlike PCRE's default `$` behavior. Numeric input is checked using the same scalar text conversion as the digit and prefix rules. Booleans and collections fail both rules, including `not_regex`.

Derive attributes require string literals, check patterns during compilation and reuse a compiled pattern across requests. Manual builders return `Result<Rule, regex::Error>`; an invalid pattern is a configuration error when constructing the rule, rather than a submitted-input validation error. Retain or clone a manual rule to reuse its compiled pattern. An already compiled `regex::Regex` can be passed to `Rule::Regex` or `Rule::NotRegex` directly.

Both rules support nullable fields, `each(...)`, `bail`, labels and `messages(regex = "...", not_regex = "...")`. Ordinary presence semantics apply: missing and blank values skip these rules, and nullable null values skip them too. Their default message is Laravel Classic's “The :attribute field format is invalid.”

### Presence and Acceptance

| Attribute | Builder rule | Behavior |
| --- | --- | --- |
| `filled` | `Rule::Filled` | Nonempty if submitted; absence passes |
| `present` | `Rule::Present` | Submitted, even if null or empty |
| `missing` | `Rule::Missing` | Absent; even a submitted null fails |
| `prohibited` | `Rule::Prohibited` | Absent or empty |
| `accepted` | `Rule::Accepted` | `"yes"`, `"on"`, `"1"`, `1`, `true` or `"true"` |
| `declined` | `Rule::Declined` | `"no"`, `"off"`, `"0"`, `0`, `false` or `"false"` |
| `accepted_if("delivery", "ship")` | `Rule::accepted_if("delivery", "ship")` | Accepted when the reference matches |
| `declined_if("delivery", "ship")` | `Rule::declined_if("delivery", "ship")` | Declined when the reference matches |
| `required_unless("delivery", "pickup")` | `Rule::required_unless("delivery", "pickup")` | Nonempty unless the reference matches |
| `required_with_all("phone", "email")` | `Rule::required_with_all(["phone", "email"])` | Nonempty when all references are nonempty |
| `required_without("phone", "email")` | `Rule::required_without(["phone", "email"])` | Nonempty when any reference is empty or absent |
| `required_without_all("phone", "email")` | `Rule::required_without_all(["phone", "email"])` | Nonempty when all references are empty or absent |
| `required_if_accepted("terms")` | `Rule::required_if_accepted("terms")` | Nonempty when the reference is accepted |
| `required_if_declined("terms")` | `Rule::required_if_declined("terms")` | Nonempty when the reference is declined |
| `present_if("delivery", "ship")` | `Rule::present_if("delivery", "ship")` | Submitted when the reference matches |
| `present_unless("delivery", "pickup")` | `Rule::present_unless("delivery", "pickup")` | Submitted unless the reference matches |
| `present_with("phone", "email")` | `Rule::present_with(["phone", "email"])` | Submitted when any reference is submitted |
| `present_with_all("phone", "email")` | `Rule::present_with_all(["phone", "email"])` | Submitted when all references are submitted |
| `missing_if("delivery", "pickup")` | `Rule::missing_if("delivery", "pickup")` | Absent when the reference matches |
| `missing_unless("delivery", "ship")` | `Rule::missing_unless("delivery", "ship")` | Absent unless the reference matches |
| `missing_with("phone", "email")` | `Rule::missing_with(["phone", "email"])` | Absent when any reference is submitted |
| `missing_with_all("phone", "email")` | `Rule::missing_with_all(["phone", "email"])` | Absent when all references are submitted |
| `prohibited_unless("delivery", "ship")` | `Rule::prohibited_unless("delivery", "ship")` | Empty unless the reference matches |
| `prohibited_if_accepted("terms")` | `Rule::prohibited_if_accepted("terms")` | Empty when the reference is accepted |
| `prohibited_if_declined("terms")` | `Rule::prohibited_if_declined("terms")` | Empty when the reference is declined |
| `prohibits("phone", "email")` | `Rule::prohibits(["phone", "email"])` | References must be empty when this field is nonempty |

Presence checks use the submitted input, before serde defaults or conversions. A submitted null counts as present, while `required` and `filled` reject it. Use `Option<T>` when `present` should accept null. `present_with` and `missing_with` check whether references exist, including null or empty values; the `required_with` family checks whether references are nonempty. Prohibition permits empty values; `missing` requires complete absence.

The acceptance rules also run on missing and nullable values when active. Checkbox fields can use `bool`: JSON `true` or form `"on"` satisfies `accepted`, and JSON `false` or form `"off"` satisfies `declined`.

Rules run in their declared order. A failed built-in presence or acceptance rule (`required*`, `present*`, `missing*`, `filled`, `accepted*` or `declined*`) stops the remaining rules and child traversal for that field, while other fields are still checked. Ordinary rules skip missing fields and blank strings, as in Laravel Classic. A present null value is skipped only when the field is nullable.

String lengths count characters with `chars().count()`, matching Laravel Classic's UTF-8 `mb_strlen` behavior for valid string input. Accented characters and emoji are not counted as their UTF-8 bytes; combining characters and multi-code-point emoji may count as several characters. Limits are inclusive.

`min_length` and `max_length` are the string-specific forms of Laravel Classic's `min` and `max` rules. They require string input and report a string error for another type, rather than applying PHP's overloaded numeric, collection and file size behavior. Messages otherwise follow Laravel Classic's defaults, such as “The name field must not be greater than 100 characters.”

<a name="conditional-rules"></a>
## Conditional Rules

Conditional fields generally use `Option<T>` so they can be absent when their condition does not require them:

```rust
use laravel::validation::Validate;
use serde::Deserialize;

#[derive(Deserialize, Validate)]
struct Shipment {
    delivery: String,
    #[validate]
    #[validate(required_if("delivery", "ship"))]
    address: Option<Address>,
    #[validate(prohibited_if("delivery", "pickup"))]
    instructions: Option<String>,
}

#[derive(Deserialize, Validate)]
struct Address {
    #[validate(required)]
    city: String,
    country: String,
    #[validate(required_if("country", "US"))]
    postal_code: Option<String>,
}
```

References are submitted input paths relative to the struct declaring the rule. In `Address`, `"country"` refers to that address's country; in a list of shipments it stays within the same entry. Use primary incoming serde names for references. References to fields declared in the current struct also resolve their serde aliases; the primary submitted name takes precedence. Dotted paths can address children, such as `"address.country"`; references do not expand wildcards. Custom rules can inspect the complete input for dependencies outside the current object.

String comparisons are exact. Boolean and numeric expectations use the request decoder's conversions, so `required_if("enabled", true)` understands a form checkbox's `"on"`, and `required_if("count", 2)` understands a form's `"2"`. Invalid values do not become false or zero for comparison. Other JSON values compare strictly. PHP's general loose comparison behavior is not used.

`required_if` does nothing when the referenced field is missing. Following Laravel Classic, `prohibited_if` treats a missing referenced field as null when comparing against `serde_json::Value::Null`. `required_with` activates for any nonempty referenced value, including zero and false. Conditional requirements run on missing, blank and nullable null input, just like `required`; a failing requirement stops later validation of that field. A prohibited field can be missing or empty, but its Rust type and any other rules still apply.

`confirmed` compares original normalized values strictly with `<submitted_name>_confirmation`, within the same object. For example, `password` is compared with `password_confirmation`. A missing confirmation is read as null, following Laravel Classic. Declare the confirmation as a struct field only if the handler needs it; otherwise it is available for validation and omitted from the decoded struct.

`required_if` and `prohibited_if` each accept one comparison value. Laravel Classic's multiple-value parameters and custom confirmation field names are not available yet.

All value-comparison conditions currently accept one comparison value. The `*_unless` variants use that configured value in their messages, while `*_if` variants use the actual submitted reference value. Except for `required_if`, value-comparison conditions treat a missing reference as null; `required_unless("other", serde_json::Value::Null)` therefore permits a missing reference.

These rules validate submitted data; they do not remove fields or implement conditional exclusion. A non-optional Rust field must still decode even when a conditional requirement is inactive.

<a name="custom-messages-and-labels"></a>
## Custom Messages and Labels

Use `label` for a friendly field name and `messages(...)` to override particular built-in messages:

```rust
#[derive(Deserialize, Validate)]
struct NewUser {
    #[validate(
        required,
        max_length = 100,
        label = "email address",
        messages(
            required = "Please enter your :attribute.",
            max_length = "Your :attribute must be :max characters or fewer."
        )
    )]
    email: String,
}
```

Every built-in rule uses Laravel Classic's default English wording, with the field label substituted. `min_length` / `max_length` use its string messages, and `min_items` / `max_items` use its array messages. Rust-specific decoding failures such as `finite` and `character` keep their own descriptive messages. Labels change message text; error keys keep the submitted field names, including serde aliases and original list indices. Conditional rules also use the referenced fields' labels.

Collection messages and entry messages have separate scopes. Put collection settings on the field, and scalar entry settings inside `each(...)`:

```rust
#[derive(Deserialize, Validate)]
struct Article {
    #[validate(
        max_items = 10,
        label = "tags",
        messages(max_items = "Choose at most :max :attribute."),
        each(
            required,
            max_length = 20,
            label = "tag",
            messages(
                required = "Tag #:position cannot be blank.",
                max_length = "Your :attribute #:position allows :max characters."
            )
        )
    )]
    tags: Vec<String>,
}
```

A collection error uses the `tags` key; an entry error uses a key such as `tags.7`. Here the blank entry's message would be `Tag #8 cannot be blank.` A collection label or message does not carry into its entries. For lists of structs and nested objects, declare the children's labels and messages on their own struct fields.

| Placeholder | Value |
| --- | --- |
| `:attribute` | Friendly label, or the submitted path with underscores replaced by spaces |
| `:Attribute`, `:ATTRIBUTE` | Label with its first letter capitalized, or all letters uppercase |
| `:min`, `:max`, `:digits` | The rule's limits or digit count, or an integer type's bounds |
| `:other`, `:value` | Referenced field's label and conditional comparison value; `same` / `different` use `:other`. Numeric field comparisons use `:value` for the referenced number, falling back to its label for an invalid or absent reference |
| `:date` | Referenced field's label for date and timestamp comparisons; `:other` provides the same label |
| `:format` | Accepted `date_format` formats joined with `, ` |
| `:values` | Referenced labels joined with ` / ` for presence groups; configured choices joined with `, ` for prefixes, suffixes, choices and `*_unless` |
| `:index`, `:position` | First numeric path segment, zero based or one based |

Sparse lists retain their original keys. In `orders.7.tags.2`, `:index` is `7` and `:position` is `8`, matching Laravel Classic's first-index behavior. Deeper index placeholders and ordinal positions are not available yet. Unknown placeholders remain literal text, as do placeholder-looking text in labels and submitted values.

You can also customize inferred type errors. For example, `messages(string = "Send text.")` works without an explicit `string` rule. Integer, number, boolean, character and collection decoding use `integer`, `numeric`, `boolean`, `character` and `array`; integer bounds use `between`, and overflow when converting a finite number to `f32` uses `finite`. Decoder errors for missing or nonnullable null input use `required`. Explicit rule errors take precedence over decoding errors for the same field. Rejected enum choices use `selected`, other deserialization failures use `invalid`, and unknown fields rejected by serde use `prohibited`.

The derive checks message names and rejects duplicate labels or message keys within a scope. Settings apply to `Valid<T>` and `request.validate::<T>().await`; `request.parse::<T>()` uses the default decoding messages.

For manually declared rules, use the corresponding builders:

```rust
Rules::new()
    .field("email", [Rule::Required, Rule::String, Rule::MaxLength(100)])
    .label("email", "email address")
    .message("email", "required", "Please enter your :attribute.")
    .field("tags", [Rule::MaxItems(10)])
    .message("tags", "max_items", "Choose at most :max tags.")
    .each_value("tags", [Rule::Required, Rule::String])
    .item_label("tags", "tag")
    .item_message("tags", "required", "Tag #:position cannot be blank.");
```

Manual message names are strings and must match a built-in rule or decoding name. Custom `ValidationRule` errors remain literal messages; use `field.label()` when composing them. Translation catalogs and application-wide message overrides are not available yet.

<a name="custom-rules"></a>
## Custom Rules

Applications and packages can implement `ValidationRule` and pass the rule directly to `#[validate(...)]`:

```rust
use laravel::validation::{Field, RuleError, Validate, ValidationRule};
use serde::Deserialize;

struct Slug;

impl ValidationRule for Slug {
    async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
        match field.value.and_then(|value| value.as_str()) {
            Some(value) if value.chars().all(|c| c.is_ascii_lowercase() || c == '-') => Ok(()),
            _ => Err(RuleError::invalid(format!("The {} field must be a slug.", field.label()))),
        }
    }
}

#[derive(Deserialize, Validate)]
struct NewArticle {
    #[validate(required, max_length = 100, Slug)]
    slug: String,
}
```

A custom rule is a Rust expression: a unit struct such as `Slug`, a package path such as `my_package::Slug`, or a configured value such as `my_package::Slug::new().max_length(50)`. There is no registration step or `custom =` prefix. Manual builders wrap a rule with `Rule::custom(Slug)`. A bare lowercase name is never a custom rule: a misspelling such as `requird` fails to compile with a suggestion, and malformed built-in arguments name the expected syntax, such as `max_length = 10`.

`Field` provides `name`, the full submitted path; `value`, the submitted value or `None` if absent; `input`, the complete normalized input; and `scope`, the current object's path. Use `field.get("other")` to look up another field within that object. In a typed list, `name` might be `items.7.slug`; `input` still contains the full request. Rules return `Ok(())` or `Err(RuleError::invalid(message))`, which adds a literal message for that field. Custom rules must implement `Send + Sync`, own their configuration, and return a `Send` future. Write `async fn validate` even for rules that return immediately.

Custom rules follow Laravel Classic's presence behavior: missing fields and blank strings skip ordinary rules, and null skips them on nullable fields. To check these empty values, override `fn implicit(&self) -> bool { true }`. Being implicit controls when a rule runs; it does not make it require a value or stop later rules. Failed built-in presence and acceptance rules stop later rules. Rules are awaited sequentially in declaration order, including inside nested objects and typed lists. They run within the request's application context, so they can resolve services with `laravel::resolve::<Service>()`. Dropping validation drops the current rule future; validation does not spawn background tasks.

<a name="async-rules"></a>
## Asynchronous Checks

Custom rules can await database or external-service checks. For example, an application-owned `Users` service can expose an async `email_exists` method:

```rust
use laravel::validation::{Field, RuleError, ValidationRule};

struct UniqueEmail;

impl ValidationRule for UniqueEmail {
    async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
        let Some(email) = field.value.and_then(|value| value.as_str()) else {
            return Ok(()); // The inferred string rule handles invalid types.
        };
        if laravel::resolve::<Users>().email_exists(email).await? {
            return Err(RuleError::invalid(format!("The {} has already been taken.", field.label())));
        }
        Ok(())
    }
}

#[derive(Deserialize, Validate)]
struct NewUser {
    #[validate(bail, required, max_length = 255, UniqueEmail)]
    email: String,
}
```

Register the service through your application's providers or `with_services`. This example is an application rule; built-in `unique` and `exists` rules are not available yet.

Use `RuleError::invalid` only when the input fails the rule. `?` converts service, database and I/O errors into `RuleError::Failed`, including `laravel::Result` failures, which keep their status, headers and location. These abort validation immediately, even if earlier fields already failed validation. A database outage therefore becomes an operational failure rather than an “email taken” message. `request.validate::<T>().await` returns it as `ValidationError::Failed`; use `?` for the normal exception response, or handle it explicitly as described in [Validating in a Handler](#validating-in-a-handler).

<a name="bail"></a>
## Stopping on a Field's First Failure

Use `bail` to stop later rules on a field after its first failure. It applies regardless of its position in the rule list. Other fields continue validating. Put inexpensive rules before service checks so malformed input avoids unnecessary lookups:

```rust
#[validate(bail, required, max_length = 255, UniqueEmail)]
email: String,
```

Inside `each(...)`, `bail` applies independently to each submitted entry. On a nested object or collection, a failing parent rule with `bail` also skips child validation and child decoding messages. Without `bail`, collection limits continue collecting child errors. Failed built-in presence and acceptance rules already stop their field and children without `bail`. Stopping the whole validator on the first field failure is not available yet.

<a name="nested-objects"></a>
## Nested Objects

Use bare `#[validate]` to apply a nested struct's own rules:

```rust
#[derive(Deserialize, Validate)]
struct Profile {
    #[validate]
    address: Address,
}
```

Given the `Address` type above, errors use paths such as `address.city` and `address.postal_code`. `Option<Address>` permits a missing or null address, and `required` or a conditional requirement overrides that permission. When an object is missing or malformed, validation reports the parent error without running rules on synthetic children. An empty object runs its child rules unless a parent required rule fails first.

Bare `#[validate]` is equivalent to `#[validate(nested)]` for an object. The child type must implement `Validate`; Rust checks this at compilation. Combine the bare attribute with a separate rules attribute when the parent also has requirements:

```rust
#[validate]
#[validate(required)]
address: Option<Address>,
```

The explicit form `#[validate(required, nested)]` also remains supported.

Nested objects can contain lists, and list entries can contain nested objects. Serde renames and aliases keep their submitted paths in the errors. Rules are built lazily for submitted objects; recursive structures using `Option<Box<T>>` work too. Manual builders use `.nested::<Address>("address")`.

<a name="validating-lists"></a>
## Validating Lists

Use bare `#[validate]` on a `Vec<T>` to validate every entry using `T`'s own rules:

```rust
use laravel::validation::Validate;
use serde::Deserialize;

#[derive(Deserialize, Validate)]
struct NewOrder {
    #[validate]
    #[validate(min_items = 1, max_items = 10)]
    items: Vec<OrderItem>,
    #[validate(distinct, each(required, max_length = 50))]
    tags: Vec<String>,
}

#[derive(Deserialize, Validate)]
struct OrderItem {
    #[validate(required, max_length = 100)]
    name: String,
    quantity: u32,
}
```

On `Vec<T>` and `Option<Vec<T>>`, bare `#[validate]` is equivalent to `#[validate(each)]`. Each child type must implement `Validate`. The explicit `each` form remains available when combining traversal with collection rules in one attribute.

For lists of scalar values, put the item rules inside `each(...)`. Custom rule expressions work there too: `#[validate(each(required, my_package::Slug))]`. A `String` item infers the `string` rule. Rules outside `each(...)` apply to the list itself; `required` rejects an empty list. Bare `#[validate]` does not declare scalar item rules; `Vec<String>` uses `each(...)`.

`min_items` and `max_items` constrain the collection itself, independently of its item rules. Counts use the number of submitted entries, so sparse keys do not change the count. These rules also work on typed maps, though `each` currently traverses `Vec` fields only.

Use `contains(...)` to require every configured value and `doesnt_contain(...)` to forbid any configured value. Combine them with counts and item rules:

```rust
use laravel::validation::Validate;
use serde::Deserialize;

#[derive(Deserialize, Validate)]
struct UpdateRoles {
    #[validate(
        required,
        min_items = 2,
        max_items = 5,
        contains("editor", "reviewer"),
        doesnt_contain("admin", "root"),
        distinct,
        each(required)
    )]
    roles: Vec<String>,
}
```

Both membership rules compare whole submitted JSON values strictly, with case-sensitive strings and no type conversion. `contains(1)` matches an integer `1`, but not `"1"` or `1.0`, even when all three could decode into the same numeric field type. Form entries are strings, so use `contains("1")` when requiring that submitted form value. Array and object collections are supported; object **values**, rather than keys, are checked. Nested objects compare without regard to key order; array order and JSON array/object shapes remain significant. Repeating a required value does not demand multiple occurrences.

Parameters can be strings, numbers, booleans or expressions that convert into `serde_json::Value`, such as `contains(serde_json::Value::Null)` or `contains(serde_json::json!({"id": 7}))`. Manual builders accept iterators: `Rule::contains([1, 2])` and `Rule::doesnt_contain(["admin", "root"])`. Derive declarations require at least one parameter; an empty manual parameter list accepts any collection. These are ordinary rules: missing fields, blank strings and nullable nulls skip them; other noncollection values fail.

Failures appear on the collection field. The defaults are `The roles field is missing a required value.` and `The roles field must not contain any of the following: admin, root.` Custom messages use the `contains` and `doesnt_contain` keys; `doesnt_contain` supplies the forbidden list in `:values`, displaying strings directly and other parameters as JSON. Unlike Laravel Classic's loose `contains` comparison, Omega keeps the same strict equality used by `distinct`.

`distinct` checks the collection's original normalized values, using case-sensitive JSON equality. It reports on the collection field, such as `tags`, and matches Laravel Classic's `distinct:strict` comparisons for scalar values. A number `1`, a string `"1"`, and a floating-point number `1.0` are distinct submitted values even if decoding into a numeric type would produce equal results. Repeated null values are duplicates; object key order does not affect equality. For object lists, this compares whole objects rather than selecting an individual property. It does not implement PHP's default loose comparisons or `ignore_case`.

Errors use paths such as `items.2.name` and `tags.3`. Typed lists accept arrays and objects with numeric keys; objects with named keys fail the list's shape check. Bracket form fields work too: `items[7][name]` keeps the submitted key in `items.7.name`, even though decoding produces a `Vec`. Rules and decoding errors across all entries are collected together. Malformed list containers or object entries report an error at their own path without running rules on synthetic child values.

Add `list` when the submitted keys must be consecutive, starting at zero, in that order:

```rust
#[validate(list, each(required))]
tags: Vec<String>,
```

JSON arrays and `tags[]=first&tags[]=second` pass. Numeric-key objects and indexed form fields also pass when their keys are exactly `0`, `1`, and so on in submitted order. Sparse keys, reversed keys and noncanonical keys such as `"00"` fail. The rule checks the original keys before decoding into a `Vec`; it does not sort or renumber them. Empty arrays and empty objects pass, matching Laravel Classic's empty-list behavior; combine with `required` or `min_items` to reject empty lists. `list` also works inside `each(...)` for lists containing further collections.

`Option<Vec<T>>` accepts a missing or null list. `Vec<Option<T>>` accepts null entries, skipping their ordinary rules; `each(required, ...)` still rejects null scalar entries. Item structs can contain further lists with `each`, including recursive types. Item schemas are built lazily, so declaring a recursive type's rules does not recurse forever.

Manual rule builders use `.each::<OrderItem>("items")` for object entries and `.each_value("tags", [Rule::Required, Rule::String])` for scalar entries. Use `.nullable("items")` for a nullable list and `.nullable_items("items")` for nullable entries. `each` recognizes `Vec` in the field's type syntax; type aliases need a manual implementation.

<a name="collection-keys"></a>
## Collection Keys

Use `allowed_keys(...)` to reject unexpected keys and `required_keys(...)` to require specific entries:

```rust
use std::collections::BTreeMap;
use laravel::validation::Validate;
use serde::Deserialize;

#[derive(Deserialize, Validate)]
struct UpdatePreferences {
    #[validate(
        required,
        allowed_keys("theme", "locale"),
        required_keys("theme")
    )]
    preferences: BTreeMap<String, String>,
}
```

`{"preferences":{"theme":"dark"}}` passes. Adding an `admin` key fails `allowed_keys`; providing only `locale` fails `required_keys`. Allowed keys do not all have to appear. Required keys check presence, so a key with a null or blank value satisfies that rule; the declared value type and other rules still validate its value. Both rules check original submitted keys, including inside typed objects before serde ignores unknown fields. Combine them with bare `#[validate]` or `nested` to run a child struct's rules too.

Key parameters are literal strings. `"a.b"`, `"*"`, commas and empty strings have no path or wildcard meaning and require no escaping. JSON objects use their exact key names; JSON arrays use indices such as `"0"` and `"1"`. Aliases are also literal submitted names: an allowlist must include each spelling it accepts. Manual builders use `Rule::allowed_keys(["theme", "locale"])` and `Rule::required_keys(["theme"])`.

These are ordinary rules, so missing fields, blank strings and nullable nulls skip them. Despite its name, `required_keys` does not require the field itself to be submitted; add `required` for that. Derive declarations require at least one key. Empty manual allowlists accept only empty collections; empty manual requirement lists accept any collection. Noncollection values fail either rule.

Failures use the collection field's label and submitted path. Defaults are `The preferences field must only contain the following keys: theme, locale.` and `The preferences field must contain entries for: theme.` Custom messages use `allowed_keys` and `required_keys`; both supply the configured keys in `:values`. `allowed_keys` also supplies unexpected keys in `:unexpected`, in submitted order, or an empty string for noncollection input. Keys inserted into messages remain literal text, even if they look like placeholders.

<a name="errors-and-old-input"></a>
## Errors and Old Input

Errors use `InvalidInput`, a map of each field's messages. Create your own and redirect back when a handler rejects input after its declarative rules pass:

```rust
use laravel::validation::InvalidInput;

let errors = InvalidInput::new().with("name", "This name is already in use.");
return Ok(Redirect::back().with_errors(errors).with_input(request.all()));
```

Views receive flashed errors as `errors`. A view's explicit `with_errors` takes precedence. Inertia receives the first message per field by default, following its own error-prop conventions.

MiniJinja templates read old input with `old`, optionally supplying a default:

```html
<input name="name" value="{{ old('name', '') }}">
{% if errors.name %}<p>{{ errors.name[0] }}</p>{% endif %}
```

Rust handlers can use `request.old("name")`, and other view engines `template.session()` and `session.old("name")`, which return `Option<serde_json::Value>` and understand dotted paths. They return `None` when the field was absent or the request has no session. Reading old input does not consume it. Old input and errors last for the next request. The top-level `password`, `password_confirmation` and `current_password` fields are never flashed by validation or `Redirect::with_input`, following Laravel Classic's defaults. Uploaded files are not part of the flashed input.

<a name="testing"></a>
## Testing

Use the application's [test client](testing.md) to check validation:

```rust
app.post("/users")
    .json(&json!({ "name": "" }))
    .await
    .assert_status(422)
    .assert_invalid(&["name"])
    .assert_invalid_messages(&[("name", "required")])
    .assert_valid(&["nickname"]);
```

`assert_invalid(&[])` checks that at least one field failed. `assert_invalid_messages` checks what the errors say: each field must have an error containing its text, as PHP Laravel's `assertInvalid(['name' => 'required'])` does. `assert_valid(&[])` checks that there are no validation errors. These assertions check JSON errors and session errors; `assert_session_has_errors(&["name"])` specifically checks the session. Field names are literal dotted paths.

Built-in database rules, wildcard path expansion, map-entry rule traversal, conditional exclusion, named error bags for framework redirects, translations and application-wide message overrides are not implemented in this slice. Inertia's existing `validator` and `garde` error conversions remain available for applications that validate Rust values with those crates.
