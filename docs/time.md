# Dates and Time

- [Introduction](#introduction)
- [The Current Time](#the-current-time)
- [Formatting Dates](#formatting-dates)
- [Date Arithmetic](#date-arithmetic)
    - [Comparing Dates](#comparing-dates)
    - [The Time Between Dates](#the-time-between-dates)
- [Timezones](#timezones)
- [Parsing Dates](#parsing-dates)
- [Storing and Serializing Dates](#storing-and-serializing-dates)
- [Dates in Views](#dates-in-views)
- [Testing](#testing)
- [Coming From Carbon](#coming-from-carbon)

<a name="introduction"></a>
## Introduction

PHP Laravel's dates are [Carbon](https://carbon.nesbot.com) objects. Laravel Omega's are [Jiff](https://docs.rs/jiff)'s, re-exported as `laravel::time`, so your application uses the same version Laravel Omega does without depending on it. Like Carbon, Jiff knows timezones, including daylight saving time, and does calendar math: a month after January 31 is the end of February.

You'll mostly use three of its types:

| Type | | Like |
| --- | --- | --- |
| `Zoned` | A moment in a timezone: what `laravel::now()` returns, for showing and calculating dates. | A Carbon instance |
| `Timestamp` | A moment, without a timezone: for storing and comparing. | A Unix timestamp |
| `civil::Date` | A date on the calendar, without a time, such as a birthday. | `Carbon::parse('2026-10-05')->startOfDay()` |

<a name="the-current-time"></a>
## The Current Time

`laravel::now()` returns the current time as a `Zoned`, in your application's [timezone](#timezones), like PHP Laravel's `now()`:

```rust
let now = laravel::now();

now.year();          // 2026
now.date();          // 2026-10-05
now.weekday();       // Monday
```

Read the time with `laravel::now()` rather than Jiff's `Zoned::now()` or the standard library's `SystemTime::now()`, so your [tests](#testing) can move it. Laravel Omega reads it this way too, for signed URLs and sessions.

<a name="formatting-dates"></a>
## Formatting Dates

`strftime` formats a date with the `%` directives most languages share:

```rust
let now = laravel::now();

now.strftime("%B %-d, %Y").to_string();      // October 5, 2026
now.strftime("%b %-d, %H:%M").to_string();   // Oct 5, 14:30
now.strftime("%A, %-I:%M %p").to_string();   // Monday, 2:30 PM
now.strftime("%Y-%m-%d").to_string();        // 2026-10-05
```

Its `Display` is RFC 9557, ISO 8601 with the timezone's name, as `2026-10-05T14:30:00-05:00[America/Chicago]`, and a `Timestamp`'s is RFC 3339, as `2026-10-05T19:30:00Z`. Jiff's documentation lists [every directive](https://docs.rs/jiff/latest/jiff/fmt/strtime/).

<a name="date-arithmetic"></a>
## Date Arithmetic

Add and subtract amounts of time with `checked_add` and `checked_sub`. With `ToSpan` in scope, integers make them, in any unit, and combine:

```rust
use laravel::time::ToSpan;

let now = laravel::now();

now.checked_add(1.week())?;
now.checked_sub(3.days())?;
now.checked_add(2.hours().minutes(30))?;
now.checked_add(1.month())?;                  // January 31 → February 28
```

They're "checked" because a date can leave the range Jiff supports, which is an error rather than a panic, so `?` handles it. Calendar units count in the date's timezone, so a day is a day across a change of daylight saving time, even when it's 23 or 25 hours long.

To move to the edge of a period, like Carbon's `startOfDay`:

```rust
now.start_of_day()?;
now.end_of_day()?;
now.first_of_month()?;
now.last_of_month()?;
now.round(Unit::Minute)?;
```

<a name="comparing-dates"></a>
### Comparing Dates

Dates compare with the usual operators:

```rust
if invitation.expires_at < laravel::now().timestamp() {
    laravel::abort!(410, "This invitation has expired.");
}
```

<a name="the-time-between-dates"></a>
### The Time Between Dates

`until` and `since` give the time between two dates as a span, in the largest unit you ask for:

```rust
use laravel::time::Unit;

let days = laravel::now().until((Unit::Day, &deadline))?.get_days();
```

In a view, the [`ago` filter](#dates-in-views) puts it in words, like Carbon's `diffForHumans`.

<a name="timezones"></a>
## Timezones

Your application's timezone is `APP_TIMEZONE`, a name from the IANA database such as `America/Chicago`, and `UTC` by default, as in PHP Laravel. An unknown name stops your application from starting. The database is part of Laravel Omega, so every name works wherever your application runs, even in a container without one.

```ini
APP_TIMEZONE=America/Chicago
```

`laravel::now()` and the views' [date filters](#dates-in-views) use it. To show a date somewhere else, convert it:

```rust
let tokyo = laravel::now().in_tz("Asia/Tokyo")?;
```

<a name="parsing-dates"></a>
## Parsing Dates

Parse dates from strings with `parse`, into the type the string describes:

```rust
use laravel::time::{Timestamp, Zoned, civil};

let timestamp: Timestamp = "2026-10-05T19:30:00Z".parse()?;
let zoned: Zoned = "2026-10-05T14:30:00-05:00[America/Chicago]".parse()?;
let date: civil::Date = "2026-10-05".parse()?;

let meeting = civil::date(2026, 10, 5).at(14, 30, 0, 0).in_tz("America/Chicago")?;
```

From [input](requests.md#typed-input-values), deserialize them like any other value: `let since: Option<civil::Date> = request.get("since")?;`.

For validated input, declare [`date`](validation.md#calendar-dates) on a `civil::Date` field or [`datetime`](validation.md#date-times) on a `Timestamp` field. These rules check the submitted format before Serde builds the typed value; before/after rules can compare two dates or two timestamp instants.

For alternate formats, use [`date_format`](validation.md#date-formats) on a `String` field, then parse it with `civil::Date::strptime("%d/%m/%Y", &input.birthday)?`. The validation rule does not change the type's Serde decoder.

<a name="storing-and-serializing-dates"></a>
## Storing and Serializing Dates

Store moments as `Timestamp`s, such as a post's `created_at`, and convert them to `Zoned`s to show them. A timestamp means the same moment wherever it's read, while a timezone is a matter of who's looking.

With serde, a `Timestamp` serializes as RFC 3339 text, `"2026-10-05T19:30:00Z"`, and a `Zoned` as RFC 9557, with its timezone's name, so either goes into JSON, a file or a database column as text, and comes back out. Jiff's types implement serde's traits without anything to enable.

```rust
#[derive(Serialize, Deserialize)]
struct Post {
    title: String,
    created_at: Timestamp,
}
```

If your application or a library you use has dates from `chrono` or `time`, they serialize the same way, so the views' filters read them too.

<a name="dates-in-views"></a>
## Dates in Views

Templates format dates with the `date` filter, in strftime's format, and say how long ago one was with `ago`, both in your application's timezone:

```html
<time datetime="{{ post.created_at }}">{{ post.created_at|date }}</time>   {# October 5, 2026 #}
{{ post.created_at|date("%b %-d, %H:%M") }}                               {# Oct 5, 14:30 #}
{{ post.created_at|ago }}                                                  {# 3 minutes ago #}
```

See [the filters](templates.md#available-filters) for the rest.

<a name="testing"></a>
## Testing

Tests move the application's time rather than wait, with `travel`, which takes a span, or `travel_to`, which takes a date:

```rust
use laravel::time::{ToSpan, civil};

app.travel(25.hours());
app.travel(1.month());
app.travel_to(civil::date(2026, 12, 25).at(9, 0, 0, 0).in_tz("America/Chicago")?);
app.freeze_time();
app.travel_back();
```

See [Time Travel](testing.md#time-travel).

<a name="coming-from-carbon"></a>
## Coming From Carbon

| Carbon | Laravel Omega |
| --- | --- |
| `now()` | `laravel::now()` |
| `->format('F j, Y')` | `.strftime("%B %-d, %Y")` |
| `->addDays(3)`, `->subWeek()` | `.checked_add(3.days())?`, `.checked_sub(1.week())?` |
| `->addMonthNoOverflow()` | `.checked_add(1.month())?`: months never overflow |
| `->startOfDay()`, `->endOfMonth()` | `.start_of_day()?`, `.last_of_month()?` |
| `->diffInDays($other)` | `.until((Unit::Day, &other))?.get_days()` |
| `->diffForHumans()` | `{{ date\|ago }}` in a view |
| `->isPast()` | `date < laravel::now()` |
| `->setTimezone('Asia/Tokyo')` | `.in_tz("Asia/Tokyo")?` |
| `Carbon::parse('2026-10-05')` | `"2026-10-05".parse::<civil::Date>()?` |
| `->timestamp` | `.timestamp().as_second()` |
| `config('app.timezone')` | `config.app.timezone`, `APP_TIMEZONE` |
| `$this->travel(5)->minutes()` | `app.travel(5.minutes())` |

Carbon's dates are mutable unless you use `CarbonImmutable`. Jiff's are always immutable: each method returns a new date.
