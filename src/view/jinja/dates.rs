//! The `date` and `for_humans` filters: dates as people read them, in UTC unless
//! explicitly converted for display.

use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use jiff::{Timestamp, Zoned};
use minijinja::value::{Kwargs, Value, ValueKind};
use minijinja::{Error, ErrorKind};

use crate::time::Dates;

/// The format `date` uses when it's given none: `October 5, 2026`.
const DEFAULT_FORMAT: &str = "%B %-d, %Y";

/// `{{ post.created_at|date }}`, `{{ post.created_at|date("%b %-d, %H:%M") }}`,
/// `{{ post.created_at|date(tz="America/Chicago") }}`: the date in strftime's
/// format, in UTC unless given another timezone.
#[expect(
    clippy::needless_pass_by_value,
    reason = "MiniJinja passes keyword arguments by value"
)]
pub(super) fn date(value: &Value, format: Option<&str>, kwargs: Kwargs) -> Result<Value, Error> {
    let zone = zone(&kwargs)?;
    kwargs.assert_all_used()?;
    let Some(date) = read(value, "date", &zone)? else {
        return Ok(Value::from(()));
    };

    jiff::fmt::strtime::format(format.unwrap_or(DEFAULT_FORMAT), &date)
        .map(Value::from)
        .map_err(|error| {
            Error::new(
                ErrorKind::InvalidOperation,
                format!("`date` can't format the date: {error}"),
            )
        })
}

/// `{{ post.created_at|for_humans }}`: how long ago, or until, in words, such as
/// "3 minutes ago" or "in 2 hours", from `laravel::now()`, which tests may
/// move.
pub(super) fn for_humans(value: &Value) -> Result<Value, Error> {
    if let Some(date) = value.as_str().and_then(date_only) {
        return Ok(Value::from(date.for_humans()));
    }

    let Some(then) = read(value, "for_humans", &TimeZone::UTC)? else {
        return Ok(Value::from(()));
    };

    Ok(Value::from(then.for_humans()))
}

/// A date without a time, such as `2026-10-05`, which reads as "today"
/// rather than as hours since midnight.
fn date_only(text: &str) -> Option<Date> {
    // Jiff also reads a date from the start of a date-time, so only the date's own form counts...
    text.parse::<Date>().ok().filter(|date| date.to_string() == text)
}

/// The value as a date: an RFC 3339 timestamp, as `jiff`, `chrono` and
/// `time` serialize them, a `jiff` zoned date-time, a date-time or a date
/// without a zone, which are in `zone`, or a Unix timestamp in seconds.
/// Nothing prints nothing, as `None` does.
fn read(value: &Value, filter: &str, zone: &TimeZone) -> Result<Option<Zoned>, Error> {
    if value.is_none() || value.is_undefined() {
        return Ok(None);
    }

    if value.kind() == ValueKind::Number {
        return i64::try_from(value.clone())
            .ok()
            .and_then(|seconds| Timestamp::from_second(seconds).ok())
            .map(|timestamp| Some(timestamp.to_zoned(zone.clone())))
            .ok_or_else(|| unreadable(filter, &value.to_string()));
    }

    let Some(text) = value.as_str() else {
        return Err(unreadable(filter, &value.to_string()));
    };
    if let Ok(timestamp) = text.parse::<Timestamp>() {
        return Ok(Some(timestamp.to_zoned(zone.clone())));
    }
    if let Ok(zoned) = text.parse::<Zoned>() {
        return Ok(Some(zoned.with_time_zone(zone.clone())));
    }
    if let Ok(datetime) = text.parse::<DateTime>() {
        return datetime
            .to_zoned(zone.clone())
            .map(Some)
            .map_err(|_| unreadable(filter, text));
    }
    if let Ok(date) = text.parse::<Date>() {
        return date
            .to_zoned(zone.clone())
            .map(Some)
            .map_err(|_| unreadable(filter, text));
    }

    Err(unreadable(filter, text))
}

fn unreadable(filter: &str, value: &str) -> Error {
    Error::new(
        ErrorKind::InvalidOperation,
        format!(
            "`{filter}` can't read `{value}` as a date: give it a timestamp such as `2026-10-05T14:30:00Z`, \
             a date such as `2026-10-05`, or a Unix timestamp"
        ),
    )
}

/// The timezone a filter was given with `tz=`, or UTC.
fn zone(kwargs: &Kwargs) -> Result<TimeZone, Error> {
    kwargs.get::<Option<&str>>("tz")?.map_or_else(
        || Ok(TimeZone::UTC),
        |name| {
            TimeZone::get(name).map_err(|_| {
                Error::new(
                    ErrorKind::InvalidOperation,
                    format!("`{name}` isn't a timezone, such as `UTC` or `America/Chicago`"),
                )
            })
        },
    )
}
