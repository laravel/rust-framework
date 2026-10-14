use std::borrow::Cow;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::LazyLock;

use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;

use super::addresses::{valid_email, valid_url};
use super::messages::Message;
use super::{Field, Rule};

static ALPHA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A[\pL\pM]+\z").expect("valid letter pattern"));
static ALPHA_NUM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[\pL\pM\pN]+\z").expect("valid alphanumeric pattern"));
static ALPHA_DASH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[\pL\pM\pN_-]+\z").expect("valid identifier pattern"));

impl Rule {
    pub(super) fn text_failure(&self, field: &Field<'_>) -> Option<Message> {
        let string = field.value.and_then(Value::as_str);
        let scalar = field.value.and_then(scalar_text);
        let numeric_text = field
            .value
            .filter(|value| value.is_string() || value.is_number())
            .and_then(scalar_text);
        let simple = |rule, valid: bool| (!valid).then(|| Message::new(rule));
        let digits = || {
            numeric_text
                .as_deref()
                .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
                .map(str::len)
        };
        let choice = |values: &[String]| scalar.as_ref().is_some_and(|text| values.iter().any(|v| v == text));
        match self {
            Self::MinLength(min) => string.map_or_else(
                || Some(Message::new("string")),
                |text| (text.chars().count() < *min).then(|| Message::new("min_length").with("min", min.to_string())),
            ),
            Self::MaxLength(max) => string.map_or_else(
                || Some(Message::new("string")),
                |text| (text.chars().count() > *max).then(|| Message::new("max_length").with("max", max.to_string())),
            ),
            Self::Ascii => simple("ascii", string.is_some_and(str::is_ascii)),
            Self::Alpha => simple("alpha", string.is_some_and(|s| ALPHA.is_match(s))),
            Self::AlphaNum => simple(
                "alpha_num",
                numeric_text.as_deref().is_some_and(|s| ALPHA_NUM.is_match(s)),
            ),
            Self::AlphaDash => simple(
                "alpha_dash",
                numeric_text.as_deref().is_some_and(|s| ALPHA_DASH.is_match(s)),
            ),
            Self::Lowercase => simple("lowercase", string.is_some_and(|s| s.to_lowercase() == s)),
            Self::Uppercase => simple("uppercase", string.is_some_and(|s| s.to_uppercase() == s)),
            Self::Email => simple("email", string.is_some_and(valid_email)),
            Self::Url => simple("url", string.is_some_and(|s| valid_url(s, &["http", "https"]))),
            Self::UrlSchemes(schemes) => simple("url", string.is_some_and(|s| valid_url(s, schemes))),
            Self::HexColor => simple(
                "hex_color",
                string.is_some_and(|s| {
                    // Hex colors permit a single final newline...
                    let s = s.strip_suffix('\n').unwrap_or(s);
                    s.strip_prefix('#')
                        .is_some_and(|s| matches!(s.len(), 3 | 4 | 6 | 8) && s.bytes().all(|b| b.is_ascii_hexdigit()))
                }),
            ),
            Self::Ip => simple("ip", string.is_some_and(|s| s.parse::<IpAddr>().is_ok())),
            Self::Ipv4 => simple("ipv4", string.is_some_and(|s| s.parse::<Ipv4Addr>().is_ok())),
            Self::Ipv6 => simple("ipv6", string.is_some_and(|s| s.parse::<Ipv6Addr>().is_ok())),
            Self::MacAddress => simple("mac_address", string.is_some_and(mac_address)),
            Self::Json => simple("json", scalar.as_deref().is_some_and(valid_json)),
            Self::Uuid | Self::UuidVersion(_) => simple(
                "uuid",
                string.is_some_and(|s| {
                    s.len() == 36
                        && uuid::Uuid::try_parse(s).is_ok_and(|uuid| match self {
                            Self::UuidVersion(0) => uuid.is_nil(),
                            Self::UuidVersion(version) => {
                                (1..=8).contains(version)
                                    && uuid.get_variant() == uuid::Variant::RFC4122
                                    && uuid.get_version_num() == usize::from(*version)
                            }
                            _ => true,
                        })
                }),
            ),
            Self::Ulid => simple(
                "ulid",
                string.is_some_and(|s| {
                    // The parser truncates excess high bits; canonical ULIDs must fit 128 bits...
                    s.len() == 26 && matches!(s.as_bytes()[0], b'0'..=b'7') && ulid::Ulid::from_string(s).is_ok()
                }),
            ),
            Self::Regex(pattern) => simple("regex", numeric_text.as_deref().is_some_and(|s| pattern.is_match(s))),
            Self::NotRegex(pattern) => simple(
                "not_regex",
                numeric_text.as_deref().is_some_and(|s| !pattern.is_match(s)),
            ),
            Self::Base64 => simple(
                "base64",
                string.is_some_and(|s| {
                    !s.is_empty() && STANDARD.decode(s).is_ok_and(|bytes| STANDARD.encode(bytes) == s)
                }),
            ),
            Self::Digits(count) => {
                (digits() != Some(*count)).then(|| Message::new("digits").with("digits", count.to_string()))
            }
            Self::DigitsBetween(min, max) => (!digits().is_some_and(|n| (*min..=*max).contains(&n))).then(|| {
                Message::new("digits_between")
                    .with("min", min.to_string())
                    .with("max", max.to_string())
            }),
            Self::MinDigits(min) => digits()
                .is_none_or(|n| n < *min)
                .then(|| Message::new("min_digits").with("min", min.to_string())),
            Self::MaxDigits(max) => digits()
                .is_none_or(|n| n > *max)
                .then(|| Message::new("max_digits").with("max", max.to_string())),
            Self::OneOf(values) => (!choice(values)).then(|| Message::new("one_of").with("values", values.join(", "))),
            Self::NotOneOf(values) => {
                choice(values).then(|| Message::new("not_one_of").with("values", values.join(", ")))
            }
            Self::StartsWith(values)
            | Self::EndsWith(values)
            | Self::DoesntStartWith(values)
            | Self::DoesntEndWith(values) => {
                let (rule, suffix, negate) = match self {
                    Self::StartsWith(_) => ("starts_with", false, false),
                    Self::EndsWith(_) => ("ends_with", true, false),
                    Self::DoesntStartWith(_) => ("doesnt_start_with", false, true),
                    _ => ("doesnt_end_with", true, true),
                };
                let valid = numeric_text.as_deref().is_some_and(|s| {
                    let matches = values
                        .iter()
                        .filter(|v| !v.is_empty())
                        .any(|v| if suffix { s.ends_with(v) } else { s.starts_with(v) });
                    matches != negate
                });
                (!valid).then(|| Message::new(rule).with("values", values.join(", ")))
            }
            Self::Same(other) | Self::Different(other) => {
                let same = strict_equal(
                    field.value.unwrap_or(&Value::Null),
                    field.get(other).unwrap_or(&Value::Null),
                );
                let (rule, valid) = if matches!(self, Self::Same(_)) {
                    ("same", same)
                } else {
                    ("different", !same || field.get(other).is_none())
                };
                (!valid).then(|| Message::new(rule).with("other", field.other_label(other)))
            }
            _ => None,
        }
    }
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

// Scalar conversion uses fourteen significant digits for choice, prefix, digit and JSON rules...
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

fn mac_address(s: &str) -> bool {
    let (width, separator) = match s.len() {
        17 if matches!(s.as_bytes()[2], b':' | b'-') => (3, s.as_bytes()[2]),
        14 if s.as_bytes()[4] == b'.' => (5, b'.'),
        _ => return false,
    };
    matches!(separator, b':' | b'-' | b'.')
        && s.bytes().enumerate().all(|(i, b)| {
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
