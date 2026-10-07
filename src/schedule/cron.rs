//! Five-field cron expressions, evaluated in a time zone.
//!
//! Matching local times become instants by two rules. Like Vixie cron, they
//! treat fixed-time and interval expressions differently:
//!
//! - A fixed-time expression, whose minute and hour fields both name
//!   values, runs once per matching local time. In a repeated hour it runs
//!   at the first occurrence. In a skipped hour it runs later by the gap's
//!   length, as Jiff's compatible disambiguation resolves the time, so
//!   `30 2 * * *` runs at 03:30 on the day clocks jump from 02:00 to 03:00.
//!   Vixie cron would run it right after the jump, at 03:00.
//! - Any other expression, such as `*/5 * * * *` or `30 * * * *`, is an
//!   interval: it runs at every real minute whose local time matches, twice
//!   through a repeated hour and never in a skipped one.

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::{AmbiguousOffset, TimeZone};
use jiff::{SignedDuration, Timestamp, ToSpan};

/// A parsed cron expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Cron {
    minutes: u64,
    hours: u64,
    days: u64,
    last_day: bool,
    months: u64,
    weekdays: u64,
    /// Whether the day-of-month and day-of-week fields don't start with `*`.
    /// When neither does, a day matching either runs, as in every cron;
    /// otherwise a day must match both.
    days_restricted: bool,
    weekdays_restricted: bool,
    fixed: bool,
}

/// How far apart a local time and its instant can move across a transition.
const LARGEST_SHIFT: SignedDuration = SignedDuration::from_hours(3);

/// The days searched for the next run: enough to reach a February 29th.
const SEARCHED_DAYS: u32 = 366 * 9;

const MONTHS: [&str; 12] = [
    "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
];
const WEEKDAYS: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];

impl Cron {
    /// Parse five fields, or a macro such as `@daily`.
    pub(crate) fn parse(expression: &str) -> Result<Self, String> {
        let expression = expression.trim();
        let expanded = match expand(expression) {
            Some(expanded) => expanded,
            None if expression.starts_with('@') => {
                return Err(format!(
                    "`{expression}` isn't a cron macro: use `@yearly`, `@monthly`, `@weekly`, `@daily` or `@hourly`"
                ));
            }
            None => expression,
        };
        let fields: Vec<&str> = expanded.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = fields[..] else {
            return Err(format!(
                "`{expression}` isn't a cron expression: it needs five fields, for the minute, hour, day of the month, \
                 month and day of the week"
            ));
        };

        let (days, last_day) = parse_days(day)?;
        let weekdays = parse_field(weekday, "day of the week", 0, 7, &WEEKDAYS)?;
        let cron = Self {
            minutes: parse_field(minute, "minute", 0, 59, &[])?,
            hours: parse_field(hour, "hour", 0, 23, &[])?,
            days,
            last_day,
            months: parse_field(month, "month", 1, 12, &MONTHS)?,
            // Both 0 and 7 are Sunday.
            weekdays: (weekdays | (weekdays >> 7)) & 0x7f,
            days_restricted: is_restricted(day),
            weekdays_restricted: is_restricted(weekday),
            fixed: is_restricted(minute) && is_restricted(hour),
        };
        if !cron.can_run() {
            return Err(format!("`{expression}` never runs: no month has that day"));
        }
        Ok(cron)
    }

    /// Whether the expression runs in the minute an instant is in.
    pub(crate) fn is_due(&self, at: Timestamp, zone: &TimeZone) -> bool {
        let minute = floor_to_minute(at);
        minute
            .checked_sub(1.nanosecond())
            .ok()
            .and_then(|before| self.next_after(before, zone))
            == Some(minute)
    }

    /// The first instant after `after` at which the expression runs.
    pub(crate) fn next_after(&self, after: Timestamp, zone: &TimeZone) -> Option<Timestamp> {
        let local = after.to_zoned(zone.clone()).datetime();
        let earliest = local.checked_sub(LARGEST_SHIFT).ok()?;
        // The earliest run found, and the local time it came from. Local
        // times and instants can be out of order by up to a transition's
        // shift, so the search continues that far past the first one found.
        let mut best: Option<(Timestamp, DateTime)> = None;
        let past_best = |civil: DateTime, best: Option<(Timestamp, DateTime)>| {
            best.is_some_and(|(_, found)| found.checked_add(LARGEST_SHIFT).is_ok_and(|limit| civil > limit))
        };

        let mut date = earliest.date();
        for _ in 0..SEARCHED_DAYS {
            if past_best(date.to_datetime(Time::midnight()), best) {
                break;
            }
            if self.matches_date(date) {
                for hour in bits(self.hours) {
                    for minute in bits(self.minutes) {
                        let civil = date.at(hour, minute, 0, 0);
                        if civil < earliest {
                            continue;
                        }
                        if past_best(civil, best) {
                            return best.map(|(instant, _)| instant);
                        }
                        for instant in self.instants(civil, zone).into_iter().flatten() {
                            if instant > after && best.is_none_or(|(found, _)| instant < found) {
                                best = Some((instant, civil));
                            }
                        }
                    }
                }
            }
            date = date.tomorrow().ok()?;
        }
        best.map(|(instant, _)| instant)
    }

    /// The instants a matching local time runs at.
    fn instants(&self, civil: DateTime, zone: &TimeZone) -> [Option<Timestamp>; 2] {
        match zone.to_ambiguous_timestamp(civil).offset() {
            AmbiguousOffset::Unambiguous { offset } => [offset.to_timestamp(civil).ok(), None],
            AmbiguousOffset::Fold { before, after } => [
                before.to_timestamp(civil).ok(),
                if self.fixed {
                    None
                } else {
                    after.to_timestamp(civil).ok()
                },
            ],
            // With the offset from before the gap, the time moves forward by its length.
            AmbiguousOffset::Gap { before, .. } => [
                if self.fixed {
                    before.to_timestamp(civil).ok()
                } else {
                    None
                },
                None,
            ],
        }
    }

    fn matches_date(&self, date: Date) -> bool {
        if !has(self.months, date.month()) {
            return false;
        }
        let day = has(self.days, date.day()) || (self.last_day && date.day() == date.days_in_month());
        let weekday = has(self.weekdays, date.weekday().to_sunday_zero_offset());
        // A field starting with `*` still restricts by its steps, but makes
        // both fields apply, as in Vixie cron; a bare `*` has every bit set.
        if self.days_restricted && self.weekdays_restricted {
            day || weekday
        } else {
            day && weekday
        }
    }

    /// Whether some month has one of the days. Every date falls on each day
    /// of the week in some year, so the days of the week can't rule one out.
    fn can_run(&self) -> bool {
        if (self.days_restricted && self.weekdays_restricted) || self.last_day {
            return true;
        }
        (1..=12).any(|month| {
            // A leap year, for February 29th.
            let longest = Date::new(2028, month, 1).map_or(31, |date| date.days_in_month());
            has(self.months, month) && (1..=longest).any(|day| has(self.days, day))
        })
    }
}

/// The five fields a macro such as `@daily` stands for.
pub(crate) fn expand(expression: &str) -> Option<&'static str> {
    match expression.trim().to_ascii_lowercase().as_str() {
        "@yearly" | "@annually" => Some("0 0 1 1 *"),
        "@monthly" => Some("0 0 1 * *"),
        "@weekly" => Some("0 0 * * 0"),
        "@daily" | "@midnight" => Some("0 0 * * *"),
        "@hourly" => Some("0 * * * *"),
        _ => None,
    }
}

/// The start of the minute an instant is in.
pub(crate) fn floor_to_minute(at: Timestamp) -> Timestamp {
    Timestamp::from_second(at.as_second().div_euclid(60) * 60).unwrap_or(at)
}

fn is_restricted(field: &str) -> bool {
    !field.starts_with('*') && !field.starts_with('?')
}

fn has(set: u64, value: i8) -> bool {
    (0..64).contains(&value) && set & (1 << value) != 0
}

fn bits(set: u64) -> impl Iterator<Item = i8> {
    (0..64).filter(move |&bit| set & (1 << bit) != 0)
}

fn parse_days(field: &str) -> Result<(u64, bool), String> {
    let mut last_day = false;
    let mut rest = Vec::new();
    for item in field.split(',') {
        if item.eq_ignore_ascii_case("L") {
            last_day = true;
        } else {
            rest.push(item);
        }
    }
    let days = if rest.is_empty() {
        0
    } else {
        parse_field(&rest.join(","), "day of the month", 1, 31, &[])?
    };
    Ok((days, last_day))
}

fn parse_field(field: &str, name: &str, min: u8, max: u8, names: &[&str]) -> Result<u64, String> {
    let invalid = |reason: String| format!("`{field}` isn't a valid {name} field: {reason}");
    let value = |text: &str| {
        if let Some(index) = names.iter().position(|name| name.eq_ignore_ascii_case(text)) {
            return Ok(u8::try_from(index).unwrap_or(u8::MAX) + min);
        }
        text.parse::<u8>()
            .ok()
            .filter(|value| (min..=max).contains(value))
            .ok_or_else(|| invalid(format!("`{text}` isn't between {min} and {max}")))
    };

    let mut set = 0u64;
    for item in field.split(',') {
        let (range, step) = match item.split_once('/') {
            Some((range, step)) => {
                let step = step
                    .parse::<u8>()
                    .ok()
                    .filter(|&step| step > 0)
                    .ok_or_else(|| invalid(format!("`{step}` isn't a step, such as `5`")))?;
                (range, Some(step))
            }
            None => (item, None),
        };
        let (start, end) = if range == "*" || range == "?" {
            (min, max)
        } else if let Some((start, end)) = range.split_once('-') {
            (value(start)?, value(end)?)
        } else {
            let start = value(range)?;
            // `5/15` steps from 5 to the end of the range.
            (start, if step.is_some() { max } else { start })
        };
        if start > end {
            return Err(invalid(format!("`{range}` starts after it ends")));
        }
        for value in (start..=end).step_by(usize::from(step.unwrap_or(1))) {
            set |= 1 << value;
        }
    }
    Ok(set)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn zone(name: &str) -> TimeZone {
        TimeZone::get(name).unwrap()
    }

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn next(expression: &str, after: &str, zone_name: &str) -> String {
        Cron::parse(expression)
            .unwrap()
            .next_after(at(after), &zone(zone_name))
            .unwrap()
            .to_zoned(zone(zone_name))
            .to_string()
    }

    /// Every instant in a window an expression runs at, by brute force over
    /// local times, independently of the search in `next_after`.
    fn runs_between(cron: &Cron, zone: &TimeZone, start: Timestamp, end: Timestamp) -> BTreeSet<Timestamp> {
        let mut runs = BTreeSet::new();
        let mut civil = start.to_zoned(zone.clone()).datetime().checked_sub(1.day()).unwrap();
        let last = end.to_zoned(zone.clone()).datetime().checked_add(1.day()).unwrap();
        while civil <= last {
            if cron.matches_date(civil.date()) && has(cron.hours, civil.hour()) && has(cron.minutes, civil.minute()) {
                runs.extend(
                    cron.instants(civil, zone)
                        .into_iter()
                        .flatten()
                        .filter(|instant| (start..end).contains(instant)),
                );
            }
            civil = civil.checked_add(1.minute()).unwrap();
        }
        runs
    }

    #[test]
    fn fields_accept_lists_ranges_steps_and_names() {
        let cron = Cron::parse("*/15 9-17 * JAN,jul MON-fri").unwrap();
        assert_eq!(bits(cron.minutes).collect::<Vec<_>>(), [0, 15, 30, 45]);
        assert_eq!(bits(cron.hours).count(), 9);
        assert_eq!(bits(cron.months).collect::<Vec<_>>(), [1, 7]);
        assert_eq!(bits(cron.weekdays).collect::<Vec<_>>(), [1, 2, 3, 4, 5]);
        assert!(!cron.fixed);

        let cron = Cron::parse("5/20 1,13 1-31/10 * 7").unwrap();
        assert_eq!(bits(cron.minutes).collect::<Vec<_>>(), [5, 25, 45]);
        assert_eq!(bits(cron.days).collect::<Vec<_>>(), [1, 11, 21, 31]);
        assert_eq!(bits(cron.weekdays).collect::<Vec<_>>(), [0]);
        assert!(cron.fixed);
    }

    #[test]
    fn macros_expand_to_their_expressions() {
        assert_eq!(Cron::parse("@daily"), Cron::parse("0 0 * * *"));
        assert_eq!(Cron::parse("@MIDNIGHT"), Cron::parse("0 0 * * *"));
        assert_eq!(Cron::parse("@annually"), Cron::parse("0 0 1 1 *"));
        assert_eq!(Cron::parse("@weekly"), Cron::parse("0 0 * * 0"));
        assert_eq!(Cron::parse("@hourly"), Cron::parse("0 * * * *"));
    }

    #[rstest::rstest]
    #[case("* * * *", "five fields")]
    #[case("60 * * * *", "between 0 and 59")]
    #[case("* 24 * * *", "between 0 and 23")]
    #[case("* * 0 * *", "between 1 and 31")]
    #[case("* * * 13 *", "between 1 and 12")]
    #[case("* * * * 8", "between 0 and 7")]
    #[case("*/0 * * * *", "isn't a step")]
    #[case("30-10 * * * *", "starts after it ends")]
    #[case("@reboot", "isn't a cron macro")]
    #[case("0 0 30 2 *", "never runs")]
    #[case("0 0 31 4,6 *", "never runs")]
    #[case("0 0 X * *", "isn't between")]
    fn invalid_expressions_explain_themselves(#[case] expression: &str, #[case] reason: &str) {
        let error = Cron::parse(expression).unwrap_err();
        assert!(error.contains(reason), "{expression}: {error}");
    }

    #[test]
    fn days_of_the_month_and_week_both_restricted_match_either() {
        // The 1st, and every Monday, as cron has always done.
        let cron = Cron::parse("0 0 1 * 1").unwrap();
        assert!(cron.matches_date(jiff::civil::date(2026, 10, 1)));
        assert!(cron.matches_date(jiff::civil::date(2026, 10, 5)));
        assert!(!cron.matches_date(jiff::civil::date(2026, 10, 6)));
    }

    #[test]
    fn steps_over_every_day_still_restrict_days() {
        let dates = |expression: &str| -> Vec<i8> {
            let cron = Cron::parse(expression).unwrap();
            (1..=14)
                .filter(|&day| cron.matches_date(jiff::civil::date(2026, 6, day)))
                .collect()
        };
        // June 1st, 2026 is a Monday.
        assert_eq!(dates("0 0 */2 * *"), [1, 3, 5, 7, 9, 11, 13]);
        // Sundays, Tuesdays, Thursdays and Saturdays.
        assert_eq!(dates("0 0 * * */2"), [2, 4, 6, 7, 9, 11, 13, 14]);
        // A starred field means both must match: Mondays with an odd date.
        assert_eq!(dates("0 0 */2 * 1"), [1]);
        assert_eq!(dates("0 0 * * 1"), [1, 8]);
        assert_eq!(dates("0 0 1 * 1"), [1, 8]);
    }

    #[test]
    fn the_next_run_crosses_months_years_and_leap_days() {
        assert_eq!(
            next("0 0 31 * *", "2026-01-31T00:00:00Z", "UTC"),
            "2026-03-31T00:00:00+00:00[UTC]"
        );
        assert_eq!(
            next("0 0 L * *", "2026-01-31T00:00:00Z", "UTC"),
            "2026-02-28T00:00:00+00:00[UTC]"
        );
        assert_eq!(
            next("0 0 L * *", "2028-02-01T00:00:00Z", "UTC"),
            "2028-02-29T00:00:00+00:00[UTC]"
        );
        assert_eq!(
            next("0 0 29 2 *", "2026-10-07T12:00:00Z", "UTC"),
            "2028-02-29T00:00:00+00:00[UTC]"
        );
        assert_eq!(
            next("0 0 29 2 *", "2096-03-01T00:00:00Z", "UTC"),
            "2104-02-29T00:00:00+00:00[UTC]"
        );
        assert_eq!(
            next("59 23 31 12 *", "2026-12-31T23:59:00Z", "UTC"),
            "2027-12-31T23:59:00+00:00[UTC]"
        );
        assert_eq!(
            next("0 9 * * 1", "2026-10-05T09:00:00Z", "UTC"),
            "2026-10-12T09:00:00+00:00[UTC]"
        );
        assert_eq!(
            next("0 0 1 */3 *", "2026-10-07T00:00:00Z", "UTC"),
            "2027-01-01T00:00:00+00:00[UTC]"
        );
    }

    #[test]
    fn local_times_run_in_their_time_zone() {
        assert_eq!(
            next("0 9 * * *", "2026-10-07T12:00:00Z", "America/Chicago"),
            "2026-10-07T09:00:00-05:00[America/Chicago]"
        );
        assert_eq!(
            next("0 9 * * *", "2026-10-07T15:00:00Z", "America/Chicago"),
            "2026-10-08T09:00:00-05:00[America/Chicago]"
        );
    }

    #[test]
    fn fixed_times_in_a_skipped_hour_run_later_by_its_length() {
        // New York skips from 02:00 to 03:00 on March 8th, 2026.
        let zone = zone("America/New_York");
        let cron = Cron::parse("30 2 * * *").unwrap();
        let runs = runs_between(&cron, &zone, at("2026-03-07T00:00:00Z"), at("2026-03-10T00:00:00Z"));
        let runs: Vec<_> = runs.iter().map(|run| run.to_zoned(zone.clone()).to_string()).collect();
        assert_eq!(
            runs,
            [
                "2026-03-07T02:30:00-05:00[America/New_York]",
                "2026-03-08T03:30:00-04:00[America/New_York]",
                "2026-03-09T02:30:00-04:00[America/New_York]",
            ]
        );
    }

    #[test]
    fn fixed_times_in_a_repeated_hour_run_once() {
        // New York repeats 01:00 to 02:00 on November 1st, 2026.
        let zone = zone("America/New_York");
        let cron = Cron::parse("30 1 * * *").unwrap();
        assert_eq!(
            next("30 1 * * *", "2026-11-01T00:00:00Z", "America/New_York"),
            "2026-11-01T01:30:00-04:00[America/New_York]"
        );
        assert!(cron.is_due(at("2026-11-01T05:30:00Z"), &zone));
        assert!(!cron.is_due(at("2026-11-01T06:30:00Z"), &zone));
    }

    #[test]
    fn intervals_follow_real_minutes_through_transitions() {
        let zone = zone("America/New_York");
        let hourly = Cron::parse("30 * * * *").unwrap();

        // Both 01:30s run in the repeated hour, an hour apart.
        let fall = runs_between(&hourly, &zone, at("2026-11-01T04:00:00Z"), at("2026-11-01T08:00:00Z"));
        assert_eq!(
            fall.into_iter().collect::<Vec<_>>(),
            [
                at("2026-11-01T04:30:00Z"),
                at("2026-11-01T05:30:00Z"),
                at("2026-11-01T06:30:00Z"),
                at("2026-11-01T07:30:00Z")
            ]
        );

        // 02:30 doesn't exist: 01:30 and 03:30 are an hour apart.
        let spring = runs_between(&hourly, &zone, at("2026-03-08T06:00:00Z"), at("2026-03-08T09:00:00Z"));
        let spring: Vec<_> = spring
            .iter()
            .map(|run| run.to_zoned(zone.clone()).to_string())
            .collect();
        assert_eq!(
            spring,
            [
                "2026-03-08T01:30:00-05:00[America/New_York]",
                "2026-03-08T03:30:00-04:00[America/New_York]",
                "2026-03-08T04:30:00-04:00[America/New_York]",
            ]
        );
    }

    #[rstest::rstest]
    #[case("America/New_York", "2026-03-07T00:00:00Z")]
    #[case("America/New_York", "2026-10-31T00:00:00Z")]
    #[case("Australia/Lord_Howe", "2026-10-03T00:00:00Z")]
    #[case("Australia/Lord_Howe", "2026-04-04T00:00:00Z")]
    #[case("Europe/London", "2026-03-28T12:00:00Z")]
    #[case("UTC", "2026-02-27T00:00:00Z")]
    fn the_next_run_and_due_minutes_agree_with_every_run_across_transitions(
        #[case] zone_name: &str,
        #[case] start: &str,
    ) {
        let zone = zone(zone_name);
        let start = at(start);
        let end = start.checked_add(SignedDuration::from_hours(48)).unwrap();
        for expression in [
            "* * * * *",
            "*/7 * * * *",
            "30 * * * *",
            "15 2 * * *",
            "0,30 1,2 * * *",
            "45 1 * * *",
            "0 3 * * *",
            "0 0 L * *",
        ] {
            let cron = Cron::parse(expression).unwrap();
            let expected = runs_between(&cron, &zone, start, end);

            let mut walked = BTreeSet::new();
            let mut after = start.checked_sub(1.nanosecond()).unwrap();
            while let Some(run) = cron.next_after(after, &zone).filter(|run| *run < end) {
                walked.insert(run);
                after = run;
            }
            assert_eq!(walked, expected, "{expression} in {zone_name}: walking next runs");

            let mut minute = start;
            let mut due = BTreeSet::new();
            while minute < end {
                if cron.is_due(minute, &zone) {
                    due.insert(minute);
                }
                minute = minute.checked_add(1.minute()).unwrap();
            }
            assert_eq!(due, expected, "{expression} in {zone_name}: due minutes");
        }
    }

    #[test]
    fn due_checks_use_the_minute_an_instant_is_in() {
        let cron = Cron::parse("30 14 * * *").unwrap();
        assert!(cron.is_due(at("2026-10-07T14:30:59.999Z"), &TimeZone::UTC));
        assert!(!cron.is_due(at("2026-10-07T14:31:00Z"), &TimeZone::UTC));
    }
}
