# Validation

- [Introduction](#introduction)
- [Typed Input](#typed-input)
- [Validation Responses](#validation-responses)
- [Validating in a Handler](#validating-in-a-handler)
    - [Writing Rules by Hand](#writing-rules-by-hand)
- [Rules](#rules)
    - [Text and Choices](#text-and-choices)
    - [Numeric Bounds](#numeric-bounds)
    - [Decimal Places and Multiples](#decimal-places-and-multiples)
    - [Comparing Numeric Fields](#comparing-numeric-fields)
    - [Calendar Dates](#calendar-dates)
    - [Date-Times](#date-times)
    - [Date Formats](#date-formats)
    - [Timezones](#timezones)
    - [Formats](#formats)
    - [Regular Expressions](#regular-expressions)
    - [Presence and Acceptance](#presence-and-acceptance)
- [Conditional Rules](#conditional-rules)
- [Custom Messages and Labels](#custom-messages-and-labels)
    - [Type Errors](#type-errors)
    - [Manual Rules](#manual-rules)
- [Custom Rules](#custom-rules)
- [Asynchronous Checks](#async-rules)
- [Stopping on a Field's First Failure](#bail)
- [Nested Objects](#nested-objects)
- [Validating Lists](#validating-lists)
    - [Contains and Distinct](#contains-and-distinct)
    - [Requiring a Sequential List](#requiring-a-sequential-list)
- [Collection Keys](#collection-keys)
- [Errors and Old Input](#errors-and-old-input)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

Almost every application needs to check the data its users send. Laravel Omega lets you describe a form's input as a plain Rust struct, annotate its fields with familiar Laravel rules, and receive the validated struct in your handler. When validation fails, the framework sends the right response for you: a `422` JSON error for API clients, or a redirect back to the form with errors and old input for browsers and Inertia.

<a name="typed-input"></a>
## Typed Input

To get started, derive `Deserialize` and `Validate` on a struct and take `Valid<T>` as the handler's last argument:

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

That's it. Your handler only runs once the input fits both the type and its rules.

The field types do some of the work for you. A `String` field already requires string input, so there's no need to add `string`. An `Option<T>` field accepts missing or null input, which gives you Laravel Classic's `nullable` behavior; adding `required` still rejects missing, null and empty values.

A few more things worth knowing:

- Input comes from the query string and request body, as with [`Request`](requests.md). Your input middleware runs first, so trimming and empty-string conversion happen before validation.
- Rules inspect the submitted values, before serde defaults fill in missing fields.
- Decoding errors and rule errors are collected together, so a bad type in one field won't hide a length error in another.
- The struct receives its declared fields, including fields without rules. Serde ignores other submitted keys unless you add `#[serde(deny_unknown_fields)]`. Map and `serde_json::Value` fields keep their contents.

The derive supports named structs and serde's `rename`, `rename_all`, `alias`, `default` and `skip`. It recognizes `String`, `Option` and `Vec` by their written type, so type aliases, `flatten` and `deserialize_with` need a [manual `Validate` implementation](#validating-in-a-handler). Field names containing literal dots aren't supported, since dots in rule paths mean nesting.

<a name="validation-responses"></a>
## Validation Responses

When validation fails, Laravel Omega responds based on the kind of request:

- JSON requests and routes in the `api` group receive a `422` with `message` and `errors`.
- Browser forms in the `web` group redirect back with errors and old input in the session. Password fields are never flashed.
- Inertia forms get the same redirect, and the next page receives the `errors` prop. Redirects after `PUT`, `PATCH` and `DELETE` become `303`s, and errors survive an asset-version reload.
- Browser requests to routes without a session can't be redirected with errors, so they receive the `422` error page instead.

A failed JSON request receives a response like this:

```json
{
    "message": "The name field is required. (and 1 more error)",
    "errors": {
        "name": ["The name field is required."],
        "items.0.name": ["The items.0.name field is required."]
    }
}
```

Each field has an array of messages, and nested fields use dotted keys such as `items.0.name`. The top-level `message` shows the first error and a count of the rest.

<a name="validating-in-a-handler"></a>
## Validating in a Handler

Sometimes you'll want to handle failures yourself. Call `request.validate::<T>().await` instead of using `Valid<T>`. With `?`, you get exactly the same responses:

```rust
let user: NewUser = request.validate().await?;
```

To render a custom form response, such as returning a form fragment with `422`, match on the error:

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

The template can then use the submitted `name` and `errors.name[0]`.

`ValidationError::Invalid` holds the field errors. `ValidationError::Failed` holds an operational error, such as a database outage inside an [async rule](#async-rules). Returned with `?`, field errors produce the normal JSON or redirect response and operational errors reach the exception handler unchanged. To handle one particular operational failure, match `Failed(error)` with an `error.is::<YourError>()` guard.

<a name="writing-rules-by-hand"></a>
### Writing Rules by Hand

When rules need to be dynamic, or you're validating a type the derive can't handle, implement `Validate` yourself instead of deriving it:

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

Field paths use dot notation, such as `address.city` and `items.0.name`. You may also call `Rules::validate(input).await` to check a normalized JSON object directly. It returns the same `ValidationError` as `request.validate()`, but doesn't decode a type or capture input for a form redirect.

<a name="rules"></a>
## Rules

Every rule has a derive attribute and a matching builder for manual `Rules`. Unless noted, rules are "ordinary": they skip missing fields and blank strings, and skip null on nullable fields, just as in Laravel Classic. Add `required` when an empty value should fail. All rules support labels, `each(...)`, `bail` and custom messages using the rule's name as the message key.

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

String lengths count characters (`chars().count()`), like Laravel Classic's `mb_strlen`, so accented letters and emoji aren't counted by their bytes. Combining characters and multi-code-point emoji may count as several. Limits are inclusive. `min_length` and `max_length` are the string forms of Classic's `min` and `max`: they report a string error for other types instead of measuring numbers, collections or files.

<a name="text-and-choices"></a>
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

A few details to keep in mind:

- `alpha`, `alpha_num` and `alpha_dash` accept Unicode. Add `ascii` when an identifier should be ASCII only.
- `lowercase` and `uppercase` check casing, not letters, so punctuation and digits alone pass both.
- `one_of` and `not_one_of` are Classic's `in` and `not_in`. Choices are strings, compared against a scalar's text, so `one_of("1")` accepts `"1"` and `1` (though a `String` field still rejects numbers). Use `each(one_of(...))` for a list.
- Empty prefix and suffix parameters never match.
- Digit rules count ASCII digits without signs, decimal points or whitespace. `String` fields keep leading zeroes.
- `same` and `different` never coerce: strings differ from numbers, and integers from floats. Object comparisons include key order, as in Classic.

<a name="numeric-bounds"></a>
### Numeric Bounds

| Attribute | Builder rule | Behavior |
| --- | --- | --- |
| `min_value = 1` | `Rule::min_value(1)` | Numeric value greater than or equal to the bound |
| `max_value = 100` | `Rule::max_value(100)` | Numeric value less than or equal to the bound |
| `between(-0.5, 5.0)` | `Rule::between(-0.5, 5.0)` | Numeric value within the inclusive interval |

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

These rules measure numbers, not string length or collection size, so unlike Classic's overloaded `min`, `max` and `between` you don't need a separate `numeric` rule. They accept JSON numbers and finite numeric strings, including signs, fractions and scientific notation. Booleans, collections and other non-numeric values fail with the `numeric` message.

Comparisons use exact decimal arithmetic on the submitted digits, so large integers, JSON numbers and fractional strings aren't rounded through floating point.

The Rust type still controls decoding: a `u32` quantity rejects negative or fractional input even inside the bounds. Use a `String` field when you need to keep decimal text exactly.

Attributes accept integer and finite float literals, including negatives and explicit suffixes. Unsuffixed integers keep full `i128`/`u128` precision. Builders accept any Rust numeric primitive through `validation::Number`, such as `Rule::MinValue(1.into())`. Reversed intervals and nonfinite builder bounds fail validation rather than panicking.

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

`decimal` counts the written digits after the decimal point. With `decimal(2)`, `"12.00"` and `"12.50"` pass, while `"12"`, `"12.5"` and `"12.500"` fail. Signs, leading zeroes and an omitted integer part (`"-.50"`) are fine, but scientific notation fails. `decimal(0)` allows integers and a trailing point such as `"12."`. Add `min_value = 0` if negatives should fail too.

JSON numbers keep their written digits, so both `{"price": "12.00"}` and `{"price": 12.00}` pass `decimal(2)`. A number serialized from a JavaScript or Rust float only has the digits its serializer writes, though, so prefer decimal strings when the scale matters. Keep the field a `String` if the handler needs the submitted spelling; an `f64` field receives an approximate value.

For exact amounts, use `laravel::numeric::Decimal` (a `BigDecimal`) directly in the validated struct, with or without a database. The request decoder preserves form strings and quoted or numeric JSON decimals, including in `Option<Decimal>`, collections and nested structs. A `Decimal` serializes back to a JSON string, so clients don't lose precision either. See [database decimal storage](database.md#dates-timestamps-and-decimals) for native precision limits and why SQLite needs a TEXT column.

> [!WARNING]
> Serde's `untagged` and `flatten` buffering, and direct `serde_json` deserialization, may convert numeric input through floating point before `Decimal` sees it. Send quoted decimal strings on those paths.

`multiple_of` uses exact decimal arithmetic, so `0.9` is a multiple of `0.3`. With `multiple_of = 0.01`, `"12"`, `"12.5"` and `"12.500"` pass while `"12.345"` fails. It accepts the same numeric input as the bounds rules. Negative divisors are allowed, and zero input passes for any valid divisor. Zero or nonfinite divisors fail validation without panicking.

Default messages follow Laravel Classic, such as "The price field must have 2 decimal places." and "The quantity field must be a multiple of 12." In custom messages, `:decimal` is the count or range (`2-4`) and `:value` is the divisor. Nonnumeric input keeps the `decimal` and `multiple_of` message keys.

<a name="comparing-numeric-fields"></a>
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

Both values must be numbers or numeric strings, compared with the same exact arithmetic as the bounds rules. A nonnumeric value on the field fails with `numeric`. A missing, null, blank or nonnumeric reference fails the comparison, even when the referenced field is nullable, so add `required` to the reference if it must be sent.

The parameter always names a field, using the [same relative paths as conditional rules](#conditional-rules); even `"10"` is a field name. Use `min_value`, `max_value` or `between` for literal limits. In scalar `each(...)` rules, references resolve from the list's enclosing object.

Messages use Classic's wording, such as "The maximum price field must be greater than or equal to 10." `:value` holds the referenced number (or its label when the reference is invalid) and `:other` holds its label.

<a name="calendar-dates"></a>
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

An HTML `<input type="date">` submits text like `2024-02-29`. The rules check that text, then Serde builds a Jiff `Date` (re-exported as `laravel::time`, so no extra dependency is needed). Use `String` if the handler wants the submitted text, or `Option<Date>` for nullable dates.

`date` requires a real Gregorian date with ASCII digits and a four-digit year, so `2023-02-29` and `2024-04-31` fail. Relative dates, other formats, timestamps and time zones don't pass. Use [`datetime`](#date-times) for timestamps or [`date_format`](#date-formats) for other formats.

The comparison rules compare two calendar dates or two [timestamps](#date-times); mixing them fails, since a date alone isn't an instant. The parameter always names a field, never a literal date or an expression like `"tomorrow"`. References resolve [like other field comparisons](#conditional-rules), and a missing, null or malformed reference fails.

Messages follow Classic, such as "The departure date field must be a date after or equal to arrival date." `:date` and `:other` hold the referenced field's label, or its path with underscores replaced by spaces. An invalid date uses the `date` message key, even on comparison rules, and identical date errors from several rules on one field are reported once.

<a name="date-times"></a>
### Date-Times

`datetime`, or `Rule::DateTime`, requires an RFC 3339 timestamp with seconds and an explicit UTC offset. Pair it with [`laravel::time::Timestamp`](time.md) to receive a typed instant:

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

Valid input looks like `2024-02-29T09:30:00Z` or `2024-02-29T09:30:00.123456789-05:00`, with up to nine fractional digits. Offsets are `Z` or `±HH:MM`. Lowercase `t` and `z` and `-00:00` are accepted. Local times without an offset, a space instead of `T`, named zones, Unix numbers, leap seconds and other formats fail.

> [!NOTE]
> An HTML `<input type="datetime-local">` submits no offset, so it can't satisfy `datetime` on its own. Validation never picks a time zone for you.

A `Timestamp` field serializes in UTC with `Z`; a `String` field keeps the submitted text. Comparison rules compare timestamps as instants, so `2024-02-29T09:30:00-05:00` equals `2024-02-29T14:30:00Z`.

The default message is Classic's "The start time field must be a valid date." under the `datetime` key. Malformed values on a comparison rule use `date`. Add `bail`, as above, to show only the first failure.

<a name="date-formats"></a>
### Date Formats

`date_format(...)` checks text against one or more Jiff strftime formats, such as `%Y` for the year, `%m` for the month and `%d` for the day:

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

Input must be a real date or time and must format back to exactly the same text, so `%d/%m/%Y` rejects both `29/02/2023` and `1/02/2024`. See [Jiff's strftime reference](https://docs.rs/jiff/latest/jiff/fmt/strtime/index.html) for directives.

The derive checks formats at compile time. Builders use the fallible `Rule::date_format(["%d/%m/%Y", "%Y-%m-%d"])?`. Incomplete dates like `%Y-%m`, literal-only formats and directives like `%Z` are rejected. Use numeric offsets in formatted timestamps and the `timezone` rule for named zones.

This rule only validates text; it doesn't change how Serde decodes the field. Keep these fields as `String` and parse them afterward, as shown above. Date comparison rules still expect canonical dates or RFC 3339 timestamps, so you'll usually use `date_format` instead of `date` or `datetime`, not alongside them.

The default message is "The birthday field must match the format %d/%m/%Y, %Y-%m-%d.", with `:format` listing every accepted format.

<a name="timezones"></a>
### Timezones

`timezone`, or `Rule::Timezone`, requires a name from the IANA timezone database, such as `America/Chicago`, `Europe/Paris` or `UTC`. Jiff reads the system's copy of the database, falling back to its bundled copy. Aliases like `US/Central` and any letter case are accepted; numeric offsets and POSIX expressions are not. The submitted name isn't rewritten.

```rust
#[derive(serde::Deserialize, laravel::validation::Validate)]
struct Preferences {
    #[validate(required, timezone)]
    timezone: String,
}
```

Pass the name to `laravel::time::tz::TimeZone::get(&preferences.timezone)` when you need the time zone itself.

<a name="formats"></a>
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

Format rules check the submitted text and never rewrite it. `json` validates a string's contents but leaves it a string.

You may decode identifiers and addresses into typed fields after validation. IP fields can use `std::net::IpAddr`, `Ipv4Addr` or `Ipv6Addr`. For UUIDs and ULIDs, add `uuid = { version = "1", features = ["serde"] }` or `ulid = { version = "1", features = ["serde"] }` to your dependencies:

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

UUIDs must use the 36-character hyphenated form, without braces or a `urn:` prefix. Bare `uuid` doesn't check the version; `uuid = 1` through `uuid = 8` also require the RFC variant, and `uuid = 0` accepts only the nil UUID. Every form uses the `uuid` message key. Parsed UUIDs serialize in lowercase and ULIDs in uppercase, so use `String` if you need the submitted spelling.

`email` checks mailbox syntax and validates the domain through IDNA. Plus addressing, quoted local parts, Unicode and single-label domains like `localhost` are accepted. Display names (`Taylor <taylor@example.com>`), comments, IP domain literals, trailing domain dots and control characters are rejected. The local part may be up to 64 bytes and the whole address up to 254.

`url` allows HTTP and HTTPS by default; `url("https", "wss")` replaces them with your own case-insensitive list. URLs need `scheme://` and a host, so relative paths and `mailto:` fail. Ports, localhost, IP hosts, credentials, international domains and `%20` are fine. Whitespace, backslashes, bad percent escapes and the wrong number of slashes are rejected rather than repaired.

Neither rule performs DNS, mailbox or HTTP checks. Use an [async custom rule](#async-rules) for those.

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

<a name="regular-expressions"></a>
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

Patterns use [Rust regex syntax](https://docs.rs/regex/latest/regex/#syntax) without PHP's `/.../` delimiters. They match anywhere in the text, so anchor with `\A` and `\z` to match the whole value. Inline flags like `(?i)` and Unicode classes work; look-around and backreferences don't. Unlike PCRE, Rust's `$` doesn't allow a trailing newline outside multiline mode. Booleans and collections fail both rules.

The derive compiles patterns at build time and reuses them across requests. Builders return `Result<Rule, regex::Error>`, so a bad pattern is a configuration error, not a validation failure. Keep the built rule around to reuse its compiled pattern, or pass a `regex::Regex` to `Rule::Regex` or `Rule::NotRegex` directly.

<a name="presence-and-acceptance"></a>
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

Presence rules look at the submitted input, before serde defaults. A submitted null counts as present, though `required` and `filled` reject it; use `Option<T>` when `present` should accept null. The `present_with` and `missing_with` rules ask whether references exist at all, while the `required_with` family asks whether they're nonempty. `prohibited` permits empty values, but `missing` requires complete absence.

Unlike ordinary rules, presence and acceptance rules run on missing and null values. Checkboxes can use a `bool` field: JSON `true` or form `"on"` satisfies `accepted`, and `false` or `"off"` satisfies `declined`.

Rules run in their declared order. When a built-in presence or acceptance rule (`required*`, `present*`, `missing*`, `filled`, `accepted*`, `declined*`) fails, the rest of that field's rules and its children are skipped. Other fields are still checked.

<a name="conditional-rules"></a>
## Conditional Rules

Conditional fields are usually `Option<T>`, so they can be absent when their condition doesn't apply:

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

References are submitted field names relative to the struct declaring the rule. In `Address`, `"country"` means that address's country, and in a list of shipments it stays within the same entry. Dotted paths like `"address.country"` reach into children; wildcards aren't expanded. Use the primary serde name; aliases of fields in the current struct also resolve, with the primary name winning. Custom rules can read the [complete input](#custom-rules) when a dependency lives elsewhere.

String comparisons are exact. Boolean and numeric expectations use the request decoder's conversions, so `required_if("enabled", true)` understands a checkbox's `"on"` and `required_if("count", 2)` understands `"2"`. Invalid values don't turn into `false` or zero, and PHP's loose comparison isn't used.

A few behaviors to be aware of:

- `required_if` does nothing when the referenced field is missing. Other value conditions treat a missing reference as null, so `required_unless("other", serde_json::Value::Null)` passes when `other` is absent.
- `required_with` activates for any nonempty reference, including `0` and `false`.
- Conditional requirements behave like `required`: they run on missing, blank and null input, and a failure stops the field's later rules.
- A prohibited field can be missing or empty, but its Rust type and other rules still apply.
- `*_unless` messages show the configured value; `*_if` messages show the submitted one.

`confirmed` strictly compares the field with `<name>_confirmation` in the same object, so `password` is compared with `password_confirmation`. A missing confirmation counts as null. You only need to declare the confirmation field on your struct if the handler wants it.

> [!NOTE]
> Value conditions accept one comparison value, and `confirmed` doesn't support a custom field name yet. Conditional rules validate data but don't remove fields, so a non-optional Rust field must still decode when its condition is inactive.

<a name="custom-messages-and-labels"></a>
## Custom Messages and Labels

Every built-in rule uses Laravel Classic's English wording with the field name filled in. Use `label` for a friendlier name and `messages(...)` to override particular messages:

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

Labels change the message text only. Error keys keep the submitted field names, including serde aliases and original list indices. Conditional and comparison rules use the referenced fields' labels too.

Collection and entry messages have separate scopes. Put collection settings on the field and entry settings inside `each(...)`:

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

A collection error uses the `tags` key and an entry error uses a key like `tags.7`, so a blank eighth tag reads "Tag #8 cannot be blank." For lists of structs and nested objects, declare labels and messages on the child struct's own fields.

Messages may use these placeholders:

| Placeholder | Value |
| --- | --- |
| `:attribute` | Friendly label, or the submitted path with underscores replaced by spaces |
| `:Attribute`, `:ATTRIBUTE` | Label with its first letter capitalized, or all letters uppercase |
| `:min`, `:max`, `:digits` | The rule's limits or digit count, or an integer type's bounds |
| `:other`, `:value` | Referenced field's label and conditional comparison value; `same` / `different` use `:other`. Numeric field comparisons use `:value` for the referenced number, falling back to its label for an invalid or absent reference |
| `:date` | Referenced field's label for date and timestamp comparisons; `:other` provides the same label |
| `:format` | Accepted `date_format` formats joined with `, ` |
| `:values` | Referenced labels joined with ` / ` for presence groups; configured choices joined with `, ` for prefixes, suffixes, choices, `*_unless`, `doesnt_contain` and collection keys |
| `:unexpected` | Unexpected keys rejected by `allowed_keys`, in submitted order |
| `:index`, `:position` | First numeric path segment, zero based or one based |

`:index` and `:position` use the first numeric segment, so in `orders.7.tags.2` they are `7` and `8`, as in Classic. Sparse lists keep their original keys. Unknown placeholders, and placeholder-like text in labels or submitted values, stay as literal text.

<a name="type-errors"></a>
### Type Errors

You may also customize errors inferred from the field's type: `messages(string = "Send text.")` works without an explicit `string` rule. Decoding failures use these keys:

- `integer`, `numeric`, `boolean`, `character` and `array` for the matching types, and `between` for integer bounds.
- `finite` when a number overflows `f32`.
- `required` for missing or null input on a non-optional field.
- `selected` for rejected enum choices, `prohibited` for unknown fields rejected by serde, and `invalid` for other deserialization failures.

Explicit rule errors take precedence over decoding errors for the same field. The derive rejects unknown message keys and duplicate labels or keys. These settings apply to `Valid<T>` and `request.validate::<T>()`; `request.parse::<T>()` uses the default decoding messages.

<a name="manual-rules"></a>
### Manual Rules

Manual `Rules` use matching builders:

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

Message names must match a built-in rule or decoding key. Custom rule errors are literal messages, so use `field.label()` when building them. Translations and application-wide message overrides aren't available yet.

<a name="custom-rules"></a>
## Custom Rules

When the built-in rules aren't enough, implement `ValidationRule` and use your rule directly in `#[validate(...)]`:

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

A custom rule is any Rust expression: a unit struct like `Slug`, a path like `my_package::Slug`, or a configured value like `my_package::Slug::new().max_length(50)`. There's no registration step. Manual builders wrap it with `Rule::custom(Slug)`.

A bare lowercase name is never a custom rule. A typo like `requird` fails to compile with a suggestion, and malformed built-in arguments name the expected syntax, such as `max_length = 10`.

The `Field` gives you:

- `name`, the full submitted path, such as `items.7.slug`.
- `value`, the submitted value, or `None` if absent.
- `input`, the complete normalized request input.
- `scope`, the current object's path, and `field.get("other")` to read a sibling field.

Return `Ok(())` or `Err(RuleError::invalid(message))`. Rules must be `Send + Sync` and own their configuration. Always write `async fn validate`, even for rules that return immediately.

Like ordinary rules, custom rules skip missing fields, blank strings and null on nullable fields. To see those values, override `fn implicit(&self) -> bool { true }`. That only controls whether the rule runs; it doesn't make the field required or stop later rules.

Rules are awaited one at a time in declaration order, inside the request's application context, so they can resolve services with `laravel::resolve::<Service>().await?`.

<a name="async-rules"></a>
## Asynchronous Checks

Because rules are async, they can query a database or an external service. Here, an application `Users` service checks whether an email is taken:

```rust
use laravel::validation::{Field, RuleError, ValidationRule};

struct UniqueEmail;

impl ValidationRule for UniqueEmail {
    async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
        let Some(email) = field.value.and_then(|value| value.as_str()) else {
            return Ok(()); // The inferred string rule handles invalid types.
        };
        if laravel::resolve::<Users>().await?.email_exists(email).await? {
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

Register the service through your providers or `with_services`. Built-in `unique` and `exists` rules aren't available yet.

Use `RuleError::invalid` only when the input itself fails. Service, database and I/O errors returned with `?` become `RuleError::Failed`, which aborts validation immediately. A `laravel::Result` failure keeps its status, headers and location. That way a database outage becomes an operational error instead of an "email taken" message. `request.validate()` returns it as `ValidationError::Failed`, which you can [handle yourself](#validating-in-a-handler).

<a name="bail"></a>
## Stopping on a Field's First Failure

Add `bail` to stop a field's remaining rules after its first failure, wherever it appears in the list. Other fields keep validating. Put cheap rules first so malformed input never reaches a service check:

```rust
#[validate(bail, required, max_length = 255, UniqueEmail)]
email: String,
```

Inside `each(...)`, `bail` applies to each entry separately. On a nested object or collection, a failing parent rule with `bail` also skips the children. Without it, collection rules like `max_items` still collect child errors. Failed presence and acceptance rules always stop their field. Stopping the whole validator on the first failure isn't available yet.

<a name="nested-objects"></a>
## Nested Objects

Use a bare `#[validate]` to apply a nested struct's own rules:

```rust
#[derive(Deserialize, Validate)]
struct Profile {
    #[validate]
    address: Address,
}
```

With the `Address` type above, errors use paths like `address.city` and `address.postal_code`. The child type must implement `Validate`. Without the attribute, a nested field is only checked for its decoded shape. When the parent field has rules of its own, add them in a second attribute (or write `#[validate(required, nested)]`):

```rust
#[validate]
#[validate(required)]
address: Option<Address>,
```

`Option<Address>` allows a missing or null address unless `required` or a conditional requirement says otherwise. A missing or malformed object reports one error on the parent instead of running child rules. An empty object still runs its child rules.

Nested objects can contain lists, and lists can contain nested objects. Recursive types using `Option<Box<T>>` work too. Manual builders use `.nested::<Address>("address")`.

<a name="validating-lists"></a>
## Validating Lists

Use bare `#[validate]` on a `Vec<T>` to validate every entry with `T`'s rules, and `each(...)` for lists of scalar values:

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

Rules outside `each(...)` apply to the list itself, so `required` rejects an empty list and `min_items` and `max_items` count its entries. Custom rules work inside `each(...)` too, as in `each(required, my_package::Slug)`. On `Vec<T>`, bare `#[validate]` is shorthand for `#[validate(each)]`.

Errors use paths like `items.2.name` and `tags.3`. Lists accept JSON arrays, objects with numeric keys and bracket form fields; `items[7][name]` keeps its key as `items.7.name` even though it decodes into a `Vec`. Named object keys fail the list's shape check.

`Option<Vec<T>>` accepts a missing or null list. `Vec<Option<T>>` accepts null entries, though `each(required, ...)` still rejects them. Manual builders use `.each::<OrderItem>("items")`, `.each_value("tags", [Rule::Required, Rule::String])`, `.nullable("items")` and `.nullable_items("items")`.

> [!NOTE]
> `each` only traverses `Vec` fields, recognized by their written type. Type aliases need a manual implementation, and typed maps support collection rules like `max_items` but not per-entry rules.

<a name="contains-and-distinct"></a>
### Contains and Distinct

Use `contains(...)` to require values and `doesnt_contain(...)` to forbid them:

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

These rules, and `distinct`, compare whole submitted JSON values strictly, unlike Laravel Classic's loose comparisons. Strings are case-sensitive, and `1`, `"1"` and `1.0` are all different. Form values are always strings, so use `contains("1")` for a form field. For objects, the values are checked, not the keys. Object key order doesn't matter, but array order does.

Parameters can be any value that converts into `serde_json::Value`, such as `contains(serde_json::json!({"id": 7}))`. Builders accept iterators, like `Rule::contains([1, 2])`. An empty builder list accepts any collection.

`distinct` reports on the collection field, such as `tags`, and treats repeated nulls as duplicates. On a list of objects it compares whole objects, not a single property; `ignore_case` isn't supported.

<a name="requiring-a-sequential-list"></a>
### Requiring a Sequential List

Add `list` when the submitted keys must be `0`, `1`, `2` and so on, in order:

```rust
#[validate(list, each(required))]
tags: Vec<String>,
```

JSON arrays, `tags[]=first&tags[]=second` and correctly numbered objects or form fields pass. Sparse, reversed and noncanonical keys like `"00"` fail. The rule checks the original keys and never renumbers them. Empty lists pass, so add `required` or `min_items` to reject them.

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

`{"preferences":{"theme":"dark"}}` passes. Adding an `admin` key fails `allowed_keys`, and sending only `locale` fails `required_keys`. A required key only has to exist; a null or blank value satisfies it, while the value type and other rules still check the value. Both rules see the original submitted keys, even on typed objects where serde would ignore unknown fields.

Keys are literal strings: `"a.b"` and `"*"` have no path or wildcard meaning. Arrays use indices like `"0"`. Aliases are separate spellings, so list each one you accept. An empty builder allowlist accepts only empty collections.

> [!NOTE]
> Despite its name, `required_keys` doesn't require the field itself. Add `required` for that.

<a name="errors-and-old-input"></a>
## Errors and Old Input

Errors are stored in `InvalidInput`, a map of each field's messages. When a handler rejects input after its rules pass, build one yourself and redirect back:

```rust
use laravel::validation::InvalidInput;

let errors = InvalidInput::new().with("name", "This name is already in use.");
return Ok(Redirect::back().with_errors(errors).with_input(request.all()));
```

Views receive flashed errors as `errors`, though a view's own `with_errors` wins. Inertia receives the first message per field, following its conventions.

MiniJinja templates read old input with `old`, optionally with a default:

```html
<input name="name" value="{{ old('name', '') }}">
{% if errors.name %}<p>{{ errors.name[0] }}</p>{% endif %}
```

In Rust, `request.old("name")` returns `Option<serde_json::Value>` and understands dotted paths. Other view engines can read it through `template.session()` and `session.old("name")`. Both return `None` when the field was absent or there's no session, and reading doesn't consume the value. Old input and errors last for the next request.

The top-level `password`, `password_confirmation` and `current_password` fields are never flashed, and uploaded files aren't part of old input.

<a name="testing"></a>
## Testing

The application's [test client](testing.md) makes validation easy to check:

```rust
app.post("/users")
    .json(&json!({ "name": "" }))
    .await
    .assert_status(422)
    .assert_invalid(&["name"])
    .assert_invalid_messages(&[("name", "required")])
    .assert_valid(&["nickname"]);
```

`assert_invalid(&[])` checks that at least one field failed, and `assert_valid(&[])` checks that there were no errors at all. `assert_invalid_messages` checks what the errors say: each field needs an error containing the given text, like PHP Laravel's `assertInvalid(['name' => 'required'])`. These assertions read JSON and session errors; `assert_session_has_errors(&["name"])` checks only the session. Field names are literal dotted paths.

> [!NOTE]
> Database rules, wildcard paths, per-entry rules for maps, conditional exclusion, named error bags, translations and application-wide message overrides aren't available yet. Inertia's `validator` and `garde` error conversions remain available if you validate Rust values with those crates.
