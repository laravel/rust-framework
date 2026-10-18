# Dates and time

- [Introduction](#introduction)
- [The current time](#the-current-time)
- [Formatting dates](#formatting-dates)
- [Date arithmetic](#date-arithmetic)
    - [Comparing dates](#comparing-dates)
    - [The time between dates](#the-time-between-dates)
- [Timezones](#timezones)
- [Parsing dates](#parsing-dates)
- [Storing and serializing dates](#storing-and-serializing-dates)
- [Dates in views](#dates-in-views)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

Working with dates is part of nearly every application, whether you're showing when a post was published or checking whether an invitation has expired. Laravel Omega uses [Jiff](https://docs.rs/jiff), re-exported as `laravel::time`, so you don't need a separate dependency. Jiff understands timezones and daylight saving time, and its arithmetic follows the calendar. For example, a month after January 31 is the end of February.

You'll mostly use three of its types:

| Type | |
| --- | --- |
| `Zoned` | A moment in a timezone, for showing and calculating dates. `laravel::now()` returns one. |
| `Timestamp` | A moment without a timezone, for storing and comparing, like a Unix timestamp. |
| `civil::Date` | A date on the calendar, without a time, such as a birthday. |

<a name="the-current-time"></a>
## The current time

`laravel::now()` returns the current time as a `Zoned` in UTC. The framework's clock, time travel in tests, and scheduled tasks always use UTC, and there's no application timezone setting:

```rust
let now = laravel::now();

now.year();          // 2026
now.date();          // 2026-10-05
now.weekday();       // Monday
```

Always read the time with `laravel::now()`, not Jiff's `Zoned::now()` or the standard library's `SystemTime::now()`, so your [tests](#testing) can move the clock. Laravel Omega's own signed URLs and sessions do the same.

<a name="formatting-dates"></a>
## Formatting dates

The `Dates` trait adds everyday helpers to `Zoned`, `Timestamp`, and `civil::Date`. It's in `laravel::time`, and the [prelude](README.md#the-prelude) imports it for you. To format a date, call `format` with `strftime`'s `%` directives:

```rust
use laravel::time::Dates;

let now = laravel::now();

now.format("%B %-d, %Y");        // October 5, 2026
now.format("%b %-d, %H:%M");     // Oct 5, 14:30
now.format("%A, %-I:%M %p");     // Monday, 2:30 PM
now.format("%Y-%m-%d");          // 2026-10-05
```

Jiff's documentation lists [every directive](https://docs.rs/jiff/latest/jiff/fmt/strtime/). A `Timestamp` is formatted in UTC. A format that's invalid, or that asks for a time of day from a `civil::Date`, panics with a message that names the format. When you print a `Zoned` with `Display`, it uses RFC 9557, which is ISO 8601 plus the timezone's name, such as `2026-10-05T14:30:00-05:00[America/Chicago]`. A `Timestamp` uses RFC 3339, such as `2026-10-05T19:30:00Z`.

<a name="date-arithmetic"></a>
## Date arithmetic

Add and subtract time with `plus` and `minus`. Dates are immutable, so each method returns a new date. With `ToSpan` in scope, which the prelude also imports, you can build spans from integers in any unit:

```rust
use laravel::time::{Dates, ToSpan};

let now = laravel::now();

now.plus(1.week());
now.minus(3.days());
now.plus(2.hours().minutes(30));
now.plus(1.month());                    // January 31 → February 28
invitation.created_at.plus(7.days());   // a Timestamp, counted in UTC
```

Calendar units follow the date's timezone, so adding a day across a daylight saving change still gives the same time of day, even when that day is 23 or 25 hours long. A `Timestamp` counts calendar units in UTC.

`plus` and `minus` panic when the result is outside the years -9999 to 9999. For dates from user input, which may be near those limits, use Jiff's `checked_add` and `checked_sub`, which return an error instead.

To move to the start or end of a period, use these methods:

```rust
now.start_of_day()?;
now.end_of_day()?;
now.first_of_month()?;
now.last_of_month()?;
now.round(Unit::Minute)?;
```

<a name="comparing-dates"></a>
### Comparing dates

To check whether a date has passed, use `is_past`, or `is_future` for one that hasn't come yet. Both compare with `laravel::now()`, so tests can move the clock:

```rust
if invitation.expires_at.is_past() {
    laravel::abort!(410, "This invitation has expired.");
}
```

The other checks are `is_today`, `is_tomorrow`, `is_yesterday`, `is_weekend`, and `is_weekday`. A `Zoned` answers them in its own timezone, and a `Timestamp` in UTC. To ask about a user's day, convert first: `post.created_at.in_tz("America/Chicago")?.is_today()`.

To compare two dates, use the usual operators, `is_same_day(&other)`, or `is_between(&start, &end)`, which includes both ends. `laravel::time::today()` returns today's date in UTC as a `civil::Date`.

<a name="the-time-between-dates"></a>
### The time between dates

`diff_in_days`, `diff_in_hours`, `diff_in_minutes`, and `diff_in_seconds` return the whole units from one date to another. The result is negative when the other date is earlier:

```rust
let days_left = laravel::now().diff_in_days(&deadline);
```

Days follow the calendar, so a 23-hour day across a daylight saving change still counts as one day. For a span in several units, use Jiff's `until` and `since`.

`for_humans` describes the time from now in words, as the [`for_humans` filter](#dates-in-views) does in views:

```rust
post.created_at.for_humans();           // 3 minutes ago
invitation.expires_at.for_humans();     // in 2 days
birthday.for_humans();                  // today, for a civil::Date
```

<a name="timezones"></a>
## Timezones

Laravel Omega works in UTC rather than an application-wide timezone, and doesn't read `APP_TIMEZONE`. When you show local times or interpret a user's calendar input, convert between timezones explicitly. Jiff bundles the IANA time zone database, so names such as `America/Chicago`, with their daylight saving rules, work even on a system without one:

```rust
let tokyo = laravel::now().in_tz("Asia/Tokyo")?;
```

<a name="parsing-dates"></a>
## Parsing dates

To parse a string, call `parse` and name the type you expect:

```rust
use laravel::time::{Timestamp, Zoned, civil};

let timestamp: Timestamp = "2026-10-05T19:30:00Z".parse()?;
let zoned: Zoned = "2026-10-05T14:30:00-05:00[America/Chicago]".parse()?;
let date: civil::Date = "2026-10-05".parse()?;

let meeting = civil::date(2026, 10, 5).at(14, 30, 0, 0).in_tz("America/Chicago")?;
```

Request [input](requests.md#typed-input-values) deserializes into these types like any other value: `let since: Option<civil::Date> = request.get("since")?;`.

For validated input, declare [`date`](validation.md#calendar-dates) on a `civil::Date` field or [`datetime`](validation.md#date-times) on a `Timestamp` field. These rules check the submitted format before Serde builds the typed value, and the before and after rules can compare two dates or two timestamps.

For other formats, use [`date_format`](validation.md#date-formats) on a `String` field, then parse it yourself with `civil::Date::strptime("%d/%m/%Y", &input.birthday)?`.

<a name="storing-and-serializing-dates"></a>
## Storing and serializing dates

Store moments, such as a post's `created_at`, as `Timestamp`s, and convert them to `Zoned` values when you show them. A timestamp is the same moment wherever your code reads it, and the right timezone depends on who's looking.

Jiff's types support Serde. A `Timestamp` serializes as RFC 3339 text, such as `"2026-10-05T19:30:00Z"`, and a `Zoned` serializes as RFC 9557 with its timezone's name. Either one round-trips through JSON, files, or database columns:

```rust
#[derive(Serialize, Deserialize)]
struct Post {
    title: String,
    created_at: Timestamp,
}
```

Dates from `chrono` or `time` serialize the same way, so the view filters work with them too.

<a name="dates-in-views"></a>
## Dates in views

In templates, the `date` filter formats a date with `strftime` directives, and `for_humans` describes how long ago it was, as `Dates::for_humans` does in Rust. Dates display in UTC unless you pass a timezone, as in `date(tz="America/Chicago")`:

```html
<time datetime="{{ post.created_at }}">{{ post.created_at|date }}</time>   {# October 5, 2026 #}
{{ post.created_at|date("%b %-d, %H:%M") }}                               {# Oct 5, 14:30 #}
{{ post.created_at|for_humans }}                                           {# 3 minutes ago #}
```

See [Available filters](templates.md#available-filters) in the templates docs for the rest.

<a name="testing"></a>
## Testing

Rather than waiting in tests, move the application's clock with `travel`, which takes a span, or `travel_to`, which takes a date:

```rust
use laravel::time::{ToSpan, civil};

app.travel(25.hours());
app.travel(1.month());
app.travel_to(civil::date(2026, 12, 25).at(9, 0, 0, 0).in_tz("America/Chicago")?);
app.freeze_time();
app.travel_back();
```

See [Time travel](testing.md#time-travel) for details.
