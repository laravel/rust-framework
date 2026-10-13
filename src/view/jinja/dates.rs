//! The `date` and `ago` filters: dates as people read them, in
//! UTC unless explicitly converted for display.

use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use jiff::{Timestamp, Unit, Zoned};
use minijinja::value::{Kwargs, Value, ValueKind};
use minijinja::{Error, ErrorKind};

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

/// `{{ post.created_at|ago }}`: how long ago, or until, as Carbon's
/// `diffForHumans` puts it, such as "3 minutes ago" or "in 2 hours", from
/// `laravel::now()`, which tests may move.
pub(super) fn ago(value: &Value) -> Result<Value, Error> {
    let zone = TimeZone::UTC;
    let Some(then) = read(value, "ago", &zone)? else {
        return Ok(Value::from(()));
    };
    let now = crate::now().with_time_zone(zone);

    Ok(Value::from(relative(&then, &now)))
}

/// The largest whole unit between two times, in words.
fn relative(then: &Zoned, now: &Zoned) -> String {
    let (earlier, later, future) = if then <= now {
        (then, now, false)
    } else {
        (now, then, true)
    };
    let Ok(span) = earlier.until((Unit::Year, later)) else {
        return String::new();
    };

    let (count, unit) = [
        (i64::from(span.get_years()), "year"),
        (i64::from(span.get_months()), "month"),
        (i64::from(span.get_days() / 7), "week"),
        (i64::from(span.get_days()), "day"),
        (i64::from(span.get_hours()), "hour"),
        (span.get_minutes(), "minute"),
        (span.get_seconds(), "second"),
    ]
    .into_iter()
    .find(|(count, _)| *count > 0)
    .unwrap_or((0, ""));

    if count == 0 {
        return "just now".to_owned();
    }
    let plural = if count == 1 { "" } else { "s" };
    if future {
        format!("in {count} {unit}{plural}")
    } else {
        format!("{count} {unit}{plural} ago")
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Zoned {
        text.parse::<Timestamp>().unwrap().to_zoned(TimeZone::UTC)
    }

    #[test]
    fn relative_times_use_the_largest_whole_unit() {
        let now = at("2026-10-05T12:00:00Z");

        assert_eq!(relative(&now, &now), "just now");
        assert_eq!(relative(&at("2026-10-05T11:59:59Z"), &now), "1 second ago");
        assert_eq!(relative(&at("2026-10-05T11:57:00Z"), &now), "3 minutes ago");
        assert_eq!(relative(&at("2026-10-05T10:00:00Z"), &now), "2 hours ago");
        assert_eq!(relative(&at("2026-10-04T12:00:00Z"), &now), "1 day ago");
        assert_eq!(relative(&at("2026-09-21T12:00:00Z"), &now), "2 weeks ago");
        assert_eq!(relative(&at("2026-08-05T12:00:00Z"), &now), "2 months ago");
        assert_eq!(relative(&at("2024-10-05T12:00:00Z"), &now), "2 years ago");
        assert_eq!(relative(&at("2026-10-05T14:00:00Z"), &now), "in 2 hours");
    }
}
