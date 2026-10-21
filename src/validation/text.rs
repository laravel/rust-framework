use std::borrow::Cow;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::LazyLock;

use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;

use super::Field;
use super::messages::Message;

static ALPHA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A[\pL\pM]+\z").expect("valid letter pattern"));
static ALPHA_NUM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[\pL\pM\pN]+\z").expect("valid alphanumeric pattern"));
static ALPHA_DASH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[\pL\pM\pN_-]+\z").expect("valid identifier pattern"));

pub(super) fn min_length(field: &Field<'_>, min: usize) -> Option<Message> {
    field.value.and_then(Value::as_str).map_or_else(
        || Some(Message::new("string")),
        |text| (text.chars().count() < min).then(|| Message::new("min_length").with("min", min.to_string())),
    )
}

pub(super) fn max_length(field: &Field<'_>, max: usize) -> Option<Message> {
    field.value.and_then(Value::as_str).map_or_else(
        || Some(Message::new("string")),
        |text| (text.chars().count() > max).then(|| Message::new("max_length").with("max", max.to_string())),
    )
}

pub(super) fn string(field: &Field<'_>, rule: &'static str, valid: impl FnOnce(&str) -> bool) -> Option<Message> {
    (!field.value.and_then(Value::as_str).is_some_and(valid)).then(|| Message::new(rule))
}

pub(super) fn string_or_number(
    field: &Field<'_>,
    rule: &'static str,
    valid: impl FnOnce(&str) -> bool,
) -> Option<Message> {
    (!numeric_text(field).as_deref().is_some_and(valid)).then(|| Message::new(rule))
}

pub(super) fn json(field: &Field<'_>) -> Option<Message> {
    (!field.value.and_then(scalar_text).as_deref().is_some_and(valid_json)).then(|| Message::new("json"))
}

pub(super) fn digits(field: &Field<'_>, count: usize) -> Option<Message> {
    (digit_count(field) != Some(count)).then(|| Message::new("digits").with("digits", count.to_string()))
}

pub(super) fn digits_between(field: &Field<'_>, min: usize, max: usize) -> Option<Message> {
    (!digit_count(field).is_some_and(|n| (min..=max).contains(&n))).then(|| {
        Message::new("digits_between")
            .with("min", min.to_string())
            .with("max", max.to_string())
    })
}

pub(super) fn min_digits(field: &Field<'_>, min: usize) -> Option<Message> {
    digit_count(field)
        .is_none_or(|n| n < min)
        .then(|| Message::new("min_digits").with("min", min.to_string()))
}

pub(super) fn max_digits(field: &Field<'_>, max: usize) -> Option<Message> {
    digit_count(field)
        .is_none_or(|n| n > max)
        .then(|| Message::new("max_digits").with("max", max.to_string()))
}

pub(super) fn one_of(field: &Field<'_>, values: &[String]) -> Option<Message> {
    (!choice(field, values)).then(|| Message::new("one_of").with("values", values.join(", ")))
}

pub(super) fn not_one_of(field: &Field<'_>, values: &[String]) -> Option<Message> {
    choice(field, values).then(|| Message::new("not_one_of").with("values", values.join(", ")))
}

pub(super) fn prefix(field: &Field<'_>, rule: &'static str, values: &[String], expected: bool) -> Option<Message> {
    affix(field, rule, values, expected, |text, value| text.starts_with(value))
}

pub(super) fn suffix(field: &Field<'_>, rule: &'static str, values: &[String], expected: bool) -> Option<Message> {
    affix(field, rule, values, expected, |text, value| text.ends_with(value))
}

fn affix(
    field: &Field<'_>,
    rule: &'static str,
    values: &[String],
    expected: bool,
    matches: fn(&str, &str) -> bool,
) -> Option<Message> {
    let valid = numeric_text(field)
        .as_deref()
        .is_some_and(|text| values.iter().filter(|v| !v.is_empty()).any(|v| matches(text, v)) == expected);
    (!valid).then(|| Message::new(rule).with("values", values.join(", ")))
}

pub(super) fn same(field: &Field<'_>, other: &str) -> Option<Message> {
    (!same_as_other(field, other)).then(|| Message::new("same").with("other", field.other_label(other)))
}

pub(super) fn different(field: &Field<'_>, other: &str) -> Option<Message> {
    (same_as_other(field, other) && field.get(other).is_some())
        .then(|| Message::new("different").with("other", field.other_label(other)))
}

fn same_as_other(field: &Field<'_>, other: &str) -> bool {
    strict_equal(
        field.value.unwrap_or(&Value::Null),
        field.get(other).unwrap_or(&Value::Null),
    )
}

pub(super) fn confirmed(field: &Field<'_>) -> Option<Message> {
    let confirmation =
        crate::http::input::get(field.input, &format!("{}_confirmation", field.name)).unwrap_or(&Value::Null);
    field
        .value
        .is_none_or(|value| !strict_equal(value, confirmation))
        .then(|| Message::new("confirmed"))
}

pub(super) fn hex_color(text: &str) -> bool {
    let text = text.strip_suffix('\n').unwrap_or(text);
    text.strip_prefix('#')
        .is_some_and(|s| matches!(s.len(), 3 | 4 | 6 | 8) && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(super) fn ulid(text: &str) -> bool {
    // The parser truncates excess high bits; canonical ULIDs must fit 128 bits...
    text.len() == 26 && matches!(text.as_bytes()[0], b'0'..=b'7') && ulid::Ulid::from_string(text).is_ok()
}

pub(super) fn base64(text: &str) -> bool {
    !text.is_empty() && STANDARD.decode(text).is_ok_and(|bytes| STANDARD.encode(bytes) == text)
}

pub(super) fn alpha(text: &str) -> bool {
    ALPHA.is_match(text)
}

pub(super) fn alpha_num(text: &str) -> bool {
    ALPHA_NUM.is_match(text)
}

pub(super) fn alpha_dash(text: &str) -> bool {
    ALPHA_DASH.is_match(text)
}

pub(super) fn lowercase(text: &str) -> bool {
    text.to_lowercase() == text
}

pub(super) fn uppercase(text: &str) -> bool {
    text.to_uppercase() == text
}

pub(super) fn ip(text: &str) -> bool {
    text.parse::<IpAddr>().is_ok()
}

pub(super) fn ipv4(text: &str) -> bool {
    text.parse::<Ipv4Addr>().is_ok()
}

pub(super) fn ipv6(text: &str) -> bool {
    text.parse::<Ipv6Addr>().is_ok()
}

fn numeric_text<'a>(field: &Field<'a>) -> Option<Cow<'a, str>> {
    field
        .value
        .filter(|value| value.is_string() || value.is_number())
        .and_then(scalar_text)
}

fn digit_count(field: &Field<'_>) -> Option<usize> {
    numeric_text(field)
        .as_deref()
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        .map(str::len)
}

fn choice(field: &Field<'_>, values: &[String]) -> bool {
    field
        .value
        .and_then(scalar_text)
        .is_some_and(|text| values.iter().any(|v| *v == text))
}

fn scalar_text(value: &Value) -> Option<Cow<'_, str>> {
    match value {
        Value::String(s) => Some(Cow::Borrowed(s)),
        Value::Number(n) => Some(Cow::Owned(if n.is_f64() {
            float_text(n.as_f64()?)
        } else {
            n.to_string()
        })),
        Value::Bool(b) => Some(Cow::Borrowed(if *b { "1" } else { "" })),
        Value::Null => Some(Cow::Borrowed("")),
        _ => None,
    }
}

fn float_text(value: f64) -> String {
    let formatted = format!("{value:.13e}");
    let (mantissa, exponent) = formatted.split_once('e').expect("formatted float has an exponent");
    let exponent: i32 = exponent.parse().expect("formatted exponent is an integer");
    let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
    if !(-4..14).contains(&exponent) {
        let suffix = if mantissa.contains('.') { "" } else { ".0" };
        return format!("{mantissa}{suffix}E{exponent:+}");
    }
    let sign = if value.is_sign_negative() { "-" } else { "" };
    let digits = mantissa.trim_start_matches('-').replace('.', "");
    let point = exponent + 1;
    if point <= 0 {
        format!("{sign}0.{}{digits}", "0".repeat((-point) as usize))
    } else if point as usize >= digits.len() {
        format!("{sign}{digits}{}", "0".repeat(point as usize - digits.len()))
    } else {
        format!("{sign}{}.{}", &digits[..point as usize], &digits[point as usize..])
    }
}

fn valid_json(s: &str) -> bool {
    let mut decoder = serde_json::Deserializer::from_str(s);
    if serde::de::IgnoredAny::deserialize(&mut decoder).is_err() || decoder.end().is_err() {
        return false;
    }
    // Syntax-only decoding permits numbers beyond f64's range; also check escaped strings and depth below 512...
    let mut depth = 0_usize;
    let mut string_start = None;
    let mut escaped = false;
    let mut has_escape = false;
    for (index, byte) in s.bytes().enumerate() {
        if let Some(start) = string_start {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
                has_escape = true;
            } else if byte == b'"' {
                if has_escape && serde_json::from_str::<String>(&s[start..=index]).is_err() {
                    return false;
                }
                string_start = None;
            }
        } else {
            match byte {
                b'"' => {
                    string_start = Some(index);
                    has_escape = false;
                }
                b'[' | b'{' => {
                    depth += 1;
                    if depth >= 512 {
                        return false;
                    }
                }
                b']' | b'}' => depth -= 1,
                _ => {}
            }
        }
    }
    true
}

pub(super) fn valid_uuid(s: &str, version: Option<u8>) -> bool {
    s.len() == 36
        && uuid::Uuid::try_parse(s).is_ok_and(|uuid| match version {
            None => true,
            Some(0) => uuid.is_nil(),
            Some(version) => {
                (1..=8).contains(&version)
                    && uuid.get_variant() == uuid::Variant::RFC4122
                    && uuid.get_version_num() == usize::from(version)
            }
        })
}

pub(super) fn mac_address(s: &str) -> bool {
    let (width, separator) = match s.len() {
        17 if matches!(s.as_bytes()[2], b':' | b'-') => (3, s.as_bytes()[2]),
        14 if s.as_bytes()[4] == b'.' => (5, b'.'),
        _ => return false,
    };
    s.bytes().enumerate().all(|(i, b)| {
        if i % width == width - 1 {
            b == separator
        } else {
            b.is_ascii_hexdigit()
        }
    })
}

fn strict_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => super::numeric::same_number(left, right),
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|((lk, lv), (rk, rv))| lk == rk && strict_equal(lv, rv))
        }
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len() && left.iter().zip(right).all(|(l, r)| strict_equal(l, r))
        }
        _ => left == right,
    }
}
