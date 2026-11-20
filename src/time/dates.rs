use jiff::civil::{Date, Weekday};
use jiff::fmt::strtime;
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp, Unit, ZonedDateTime};

/// Everyday date checks, arithmetic, differences and formatting, as methods
/// on [`ZonedDateTime`], [`Timestamp`] and [`civil::Date`](Date). Comparisons with
/// the present use [`laravel::now()`](crate::now), so tests can move the
/// clock.
///
/// ```
/// use laravel::time::{Dates, ToSpan};
///
/// # laravel::testing::__run(async {
/// # let app = laravel::Application::configure().replace_env(laravel::config::Env::default()).create();
/// # app.scope(async || {
/// let now = laravel::now().timestamp();
/// let expires_at = now.plus(7.days());
///
/// assert!(expires_at.is_future());
/// assert_eq!(now.diff_in_days(&expires_at), 7);
/// assert_eq!(now.minus(3.minutes()).for_humans(), "3 minutes ago");
/// # }).await;
/// # });
/// ```
///
/// Calendar checks, such as [`is_today`](Self::is_today), use a [`ZonedDateTime`]'s
/// own timezone, and UTC for a [`Timestamp`]. To check a user's day, convert
/// first: `timestamp.in_tz("America/Chicago")?.is_today()`.
///
/// # Panics
///
/// The methods that compare with now, such as [`is_past`](Self::is_past),
/// [`is_today`](Self::is_today), and [`for_humans`](Self::for_humans), panic
/// outside the application, as [`now`](crate::now) does.
pub trait Dates: Sized {
    /// Whether it's before now. A [`civil::Date`](Date) is past once its day ends.
    #[must_use]
    fn is_past(&self) -> bool;

    /// Whether it's after now. A [`civil::Date`](Date) is future until its day starts.
    #[must_use]
    fn is_future(&self) -> bool;

    /// Whether it's on today's date.
    #[must_use]
    fn is_today(&self) -> bool;

    /// Whether it's on tomorrow's date.
    #[must_use]
    fn is_tomorrow(&self) -> bool;

    /// Whether it's on yesterday's date.
    #[must_use]
    fn is_yesterday(&self) -> bool;

    /// Whether it's on a Saturday or a Sunday.
    #[must_use]
    fn is_weekend(&self) -> bool;

    /// Whether it's on a day from Monday to Friday.
    #[must_use]
    fn is_weekday(&self) -> bool {
        !self.is_weekend()
    }

    /// Whether it's on the same date as another, in this one's timezone.
    #[must_use]
    fn is_same_day(&self, other: &Self) -> bool;

    /// Whether it's from `start` to `end`, including both.
    #[must_use]
    fn is_between(&self, start: &Self, end: &Self) -> bool;

    /// The date a span later, in any units: `plus(7.days())`,
    /// `plus(1.month().hours(2))`. Calendar units follow the calendar, so a
    /// month after January 31 is the end of February, and a day keeps the
    /// time of day across a daylight saving change. A [`Timestamp`] counts
    /// calendar units in UTC.
    ///
    /// # Panics
    ///
    /// Panics when the result is outside the years -9999 to 9999. For dates
    /// from user input, use `checked_add`, which returns an error instead.
    #[must_use]
    fn plus(&self, span: Span) -> Self;

    /// The date a span earlier, as with [`plus`](Self::plus).
    ///
    /// # Panics
    ///
    /// Panics when the result is outside the years -9999 to 9999.
    #[must_use]
    fn minus(&self, span: Span) -> Self;

    /// The whole days from this to another, negative when the other is
    /// earlier. Days follow the calendar, so a 23-hour day still counts as
    /// one.
    #[must_use]
    fn diff_in_days(&self, other: &Self) -> i64;

    /// The whole hours from this to another, negative when the other is earlier.
    #[must_use]
    fn diff_in_hours(&self, other: &Self) -> i64;

    /// The whole minutes from this to another, negative when the other is earlier.
    #[must_use]
    fn diff_in_minutes(&self, other: &Self) -> i64;

    /// The whole seconds from this to another, negative when the other is earlier.
    #[must_use]
    fn diff_in_seconds(&self, other: &Self) -> i64;

    /// How long ago, or until, in words, from now: "3 minutes ago",
    /// "in 2 hours" or "just now". A [`civil::Date`](Date) says "today",
    /// "2 days ago" or "in 1 week". The `for_humans` template filter returns the same text.
    #[must_use]
    fn for_humans(&self) -> String;

    /// The date in strftime's format: `format("%B %-d, %Y")` is
    /// `October 5, 2026`. See [Jiff's directives](jiff::fmt::strtime). A
    /// [`Timestamp`] is formatted in UTC.
    ///
    /// # Panics
    ///
    /// Panics when the format is invalid, or asks for something the value
    /// doesn't have, such as a time of day from a date.
    #[must_use]
    fn format(&self, format: &str) -> String;
}

/// Today's date, in UTC, on the application's clock.
///
/// ```
/// # laravel::testing::__run(async {
/// # let app = laravel::Application::configure().replace_env(laravel::config::Env::default()).create();
/// # app.scope(async || {
/// let today = laravel::time::today();
///
/// assert_eq!(today, laravel::now().date());
/// # }).await;
/// # });
/// ```
///
/// # Panics
///
/// Panics outside the application, as [`now`](crate::now) does.
#[track_caller]
#[must_use]
pub fn today() -> Date {
    crate::now().date()
}

impl Dates for ZonedDateTime {
    #[track_caller]
    fn is_past(&self) -> bool {
        self.timestamp() < crate::now().timestamp()
    }

    #[track_caller]
    fn is_future(&self) -> bool {
        self.timestamp() > crate::now().timestamp()
    }

    #[track_caller]
    fn is_today(&self) -> bool {
        self.date() == local_today(self)
    }

    #[track_caller]
    fn is_tomorrow(&self) -> bool {
        self.date().yesterday().is_ok_and(|date| date == local_today(self))
    }

    #[track_caller]
    fn is_yesterday(&self) -> bool {
        self.date().tomorrow().is_ok_and(|date| date == local_today(self))
    }

    fn is_weekend(&self) -> bool {
        is_weekend(self.weekday())
    }

    fn is_same_day(&self, other: &Self) -> bool {
        self.date() == other.with_time_zone(self.time_zone().clone()).date()
    }

    fn is_between(&self, start: &Self, end: &Self) -> bool {
        (start.timestamp()..=end.timestamp()).contains(&self.timestamp())
    }

    #[track_caller]
    fn plus(&self, span: Span) -> Self {
        self.checked_add(span)
            .unwrap_or_else(|error| out_of_range(self, &error))
    }

    #[track_caller]
    fn minus(&self, span: Span) -> Self {
        self.checked_sub(span)
            .unwrap_or_else(|error| out_of_range(self, &error))
    }

    fn diff_in_days(&self, other: &Self) -> i64 {
        i64::from(between(self, other, Unit::Day).get_days())
    }

    fn diff_in_hours(&self, other: &Self) -> i64 {
        i64::from(between(self, other, Unit::Hour).get_hours())
    }

    fn diff_in_minutes(&self, other: &Self) -> i64 {
        between(self, other, Unit::Minute).get_minutes()
    }

    fn diff_in_seconds(&self, other: &Self) -> i64 {
        between(self, other, Unit::Second).get_seconds()
    }

    #[track_caller]
    fn for_humans(&self) -> String {
        relative(self, &crate::now().with_time_zone(self.time_zone().clone()))
    }

    #[track_caller]
    fn format(&self, format: &str) -> String {
        strtime::format(format, self).unwrap_or_else(|error| invalid_format(format, &error))
    }
}

impl Dates for Timestamp {
    #[track_caller]
    fn is_past(&self) -> bool {
        *self < crate::now().timestamp()
    }

    #[track_caller]
    fn is_future(&self) -> bool {
        *self > crate::now().timestamp()
    }

    #[track_caller]
    fn is_today(&self) -> bool {
        utc(self).is_today()
    }

    #[track_caller]
    fn is_tomorrow(&self) -> bool {
        utc(self).is_tomorrow()
    }

    #[track_caller]
    fn is_yesterday(&self) -> bool {
        utc(self).is_yesterday()
    }

    fn is_weekend(&self) -> bool {
        utc(self).is_weekend()
    }

    fn is_same_day(&self, other: &Self) -> bool {
        utc(self).is_same_day(&utc(other))
    }

    fn is_between(&self, start: &Self, end: &Self) -> bool {
        (start..=end).contains(&self)
    }

    #[track_caller]
    fn plus(&self, span: Span) -> Self {
        utc(self).plus(span).timestamp()
    }

    #[track_caller]
    fn minus(&self, span: Span) -> Self {
        utc(self).minus(span).timestamp()
    }

    fn diff_in_days(&self, other: &Self) -> i64 {
        utc(self).diff_in_days(&utc(other))
    }

    fn diff_in_hours(&self, other: &Self) -> i64 {
        utc(self).diff_in_hours(&utc(other))
    }

    fn diff_in_minutes(&self, other: &Self) -> i64 {
        utc(self).diff_in_minutes(&utc(other))
    }

    fn diff_in_seconds(&self, other: &Self) -> i64 {
        utc(self).diff_in_seconds(&utc(other))
    }

    #[track_caller]
    fn for_humans(&self) -> String {
        utc(self).for_humans()
    }

    #[track_caller]
    fn format(&self, format: &str) -> String {
        utc(self).format(format)
    }
}

impl Dates for Date {
    #[track_caller]
    fn is_past(&self) -> bool {
        *self < today()
    }

    #[track_caller]
    fn is_future(&self) -> bool {
        *self > today()
    }

    #[track_caller]
    fn is_today(&self) -> bool {
        *self == today()
    }

    #[track_caller]
    fn is_tomorrow(&self) -> bool {
        self.yesterday().is_ok_and(|date| date == today())
    }

    #[track_caller]
    fn is_yesterday(&self) -> bool {
        self.tomorrow().is_ok_and(|date| date == today())
    }

    fn is_weekend(&self) -> bool {
        is_weekend(self.weekday())
    }

    fn is_same_day(&self, other: &Self) -> bool {
        self == other
    }

    fn is_between(&self, start: &Self, end: &Self) -> bool {
        (start..=end).contains(&self)
    }

    #[track_caller]
    fn plus(&self, span: Span) -> Self {
        self.checked_add(span)
            .unwrap_or_else(|error| out_of_range(self, &error))
    }

    #[track_caller]
    fn minus(&self, span: Span) -> Self {
        self.checked_sub(span)
            .unwrap_or_else(|error| out_of_range(self, &error))
    }

    fn diff_in_days(&self, other: &Self) -> i64 {
        let span = self
            .until((Unit::Day, *other))
            .expect("the days between two dates fit in a span");

        i64::from(span.get_days())
    }

    fn diff_in_hours(&self, other: &Self) -> i64 {
        self.diff_in_days(other) * 24
    }

    fn diff_in_minutes(&self, other: &Self) -> i64 {
        self.diff_in_hours(other) * 60
    }

    fn diff_in_seconds(&self, other: &Self) -> i64 {
        self.diff_in_minutes(other) * 60
    }

    #[track_caller]
    fn for_humans(&self) -> String {
        let today = today();
        if *self == today {
            return "today".to_owned();
        }

        let midnight = |date: Date| {
            date.to_zoned_datetime(TimeZone::UTC)
                .expect("a date has a midnight in UTC")
        };
        relative(&midnight(*self), &midnight(today))
    }

    #[track_caller]
    fn format(&self, format: &str) -> String {
        strtime::format(format, *self).unwrap_or_else(|error| invalid_format(format, &error))
    }
}

fn relative(then: &ZonedDateTime, now: &ZonedDateTime) -> String {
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

#[track_caller]
fn local_today(zoned: &ZonedDateTime) -> Date {
    crate::now().with_time_zone(zoned.time_zone().clone()).date()
}

fn utc(timestamp: &Timestamp) -> ZonedDateTime {
    timestamp.to_zoned_datetime(TimeZone::UTC)
}

const fn is_weekend(weekday: Weekday) -> bool {
    matches!(weekday, Weekday::Saturday | Weekday::Sunday)
}

fn between(from: &ZonedDateTime, to: &ZonedDateTime, largest: Unit) -> Span {
    from.until((largest, &to.with_time_zone(from.time_zone().clone())))
        .expect("the time between two dates fits in a span")
}

#[track_caller]
fn out_of_range(date: &impl std::fmt::Display, error: &jiff::Error) -> ! {
    panic!("the date {date} can't be moved that far: {error}; use `checked_add` for dates near the limits")
}

#[track_caller]
fn invalid_format(format: &str, error: &jiff::Error) -> ! {
    panic!("the date can't be formatted with `{format}`: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> ZonedDateTime {
        text.parse::<Timestamp>().unwrap().to_zoned_datetime(TimeZone::UTC)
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
