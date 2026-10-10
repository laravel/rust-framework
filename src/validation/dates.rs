use std::cmp::Ordering;

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::fmt::strtime::BrokenDownTime;
use serde_json::Value;

use super::messages::Message;
use super::{Field, Rule};

fn calendar(value: Option<&Value>) -> Option<Date> {
    let text = value?.as_str()?;
    let bytes = text.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || &bytes[..4] == b"0000"
        || !bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 4 | 7) || byte.is_ascii_digit())
    {
        return None;
    }
    text.parse().ok()
}

fn datetime(value: Option<&Value>) -> Option<Timestamp> {
    let text = value?.as_str()?;
    let bytes = text.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't')
        || bytes[13] != b':'
        || bytes[16] != b':'
        || !bytes[..19]
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 4 | 7 | 10 | 13 | 16) || byte.is_ascii_digit())
        || &bytes[11..13] >= b"24".as_slice()
        || &bytes[14..16] >= b"60".as_slice()
        || &bytes[17..19] >= b"60".as_slice()
    {
        return None;
    }
    let mut end = 19;
    if bytes.get(end) == Some(&b'.') {
        end += 1;
        let start = end;
        while bytes.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
        // Keep the submitted precision representable by Timestamp...
        if !(1..=9).contains(&(end - start)) {
            return None;
        }
    }
    let offset = &bytes[end..];
    match offset {
        [b'Z' | b'z'] => {}
        [b'+' | b'-', h1, h2, b':', m1, m2]
            if [h1, h2, m1, m2].iter().all(|byte| byte.is_ascii_digit())
                && &offset[1..3] < b"24".as_slice()
                && &offset[4..6] < b"60".as_slice() => {}
        _ => return None,
    }
    text.parse().ok()
}

enum Temporal {
    Calendar(Date),
    Instant(Timestamp),
}

pub(super) fn formatted(format: &str, text: &str) -> Result<(), jiff::Error> {
    let parsed = BrokenDownTime::parse(format, text)?;
    let has_date = parsed.year().is_some()
        || parsed.iso_week_year().is_some()
        || parsed.month().is_some()
        || parsed.day().is_some()
        || parsed.day_of_year().is_some()
        || parsed.iso_week().is_some()
        || parsed.weekday().is_some();
    if !has_date && parsed.hour().is_none() {
        return Err(jiff::Error::from_args(format_args!(
            "expected a complete date or a time with an hour"
        )));
    }
    let time = parsed.to_time()?;
    // Rebuild from real components so redundant directives cannot disagree...
    let mut normalized = if has_date {
        BrokenDownTime::from(jiff::civil::DateTime::from_parts(parsed.to_date()?, time))
    } else {
        BrokenDownTime::from(time)
    };
    normalized.set_offset(parsed.offset());
    if has_date && parsed.offset().is_some() {
        parsed.to_timestamp()?;
    }
    if normalized.to_string(format)? != text {
        return Err(jiff::Error::from_args(format_args!(
            "input does not match the date format exactly"
        )));
    }
    Ok(())
}

impl Temporal {
    fn parse(value: Option<&Value>) -> Option<Self> {
        calendar(value)
            .map(Self::Calendar)
            .or_else(|| datetime(value).map(Self::Instant))
    }

    fn compare(self, other: Self) -> Option<Ordering> {
        match (self, other) {
            (Self::Calendar(left), Self::Calendar(right)) => Some(left.cmp(&right)),
            (Self::Instant(left), Self::Instant(right)) => Some(left.cmp(&right)),
            _ => None,
        }
    }
}

impl Rule {
    pub(super) fn date_failure(&self, field: &Field<'_>) -> Option<Message> {
        let other = match self {
            Self::Date => return calendar(field.value).is_none().then(|| Message::new("date")),
            Self::DateTime => return datetime(field.value).is_none().then(|| Message::new("datetime")),
            Self::Timezone => {
                return field
                    .value
                    .and_then(Value::as_str)
                    .and_then(|name| jiff::tz::TimeZone::get(name).ok())
                    .is_none()
                    .then(|| Message::new("timezone"));
            }
            Self::DateFormat(formats) => {
                return (!field
                    .value
                    .and_then(Value::as_str)
                    .is_some_and(|text| formats.iter().any(|format| formatted(format, text).is_ok())))
                .then(|| Message::new("date_format").with("format", formats.join(", ")));
            }
            Self::DateEquals(other)
            | Self::After(other)
            | Self::AfterOrEqual(other)
            | Self::Before(other)
            | Self::BeforeOrEqual(other) => other,
            _ => return None,
        };
        let Some(value) = Temporal::parse(field.value) else {
            return Some(Message::new("date"));
        };
        let order = Temporal::parse(field.get(other)).and_then(|other| value.compare(other));
        let (rule, valid) = match self {
            Self::DateEquals(_) => ("date_equals", order.is_some_and(Ordering::is_eq)),
            Self::After(_) => ("after", order.is_some_and(Ordering::is_gt)),
            Self::AfterOrEqual(_) => ("after_or_equal", order.is_some_and(Ordering::is_ge)),
            Self::Before(_) => ("before", order.is_some_and(Ordering::is_lt)),
            Self::BeforeOrEqual(_) => ("before_or_equal", order.is_some_and(Ordering::is_le)),
            _ => unreachable!(),
        };
        (!valid).then(|| {
            let label = field.other_label(other);
            Message::new(rule).with("date", label.clone()).with("other", label)
        })
    }
}
