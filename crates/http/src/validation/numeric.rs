use std::borrow::Cow;
use std::cmp::Ordering;
use std::fmt;

use num_bigint::BigUint;

use super::Field;
use super::messages::{Message, display_value};
use crate::http::input::InputValue;

/// A bound or divisor for the numeric rules, converted from a Rust integer or float.
///
/// An integer keeps its full precision, even `u64::MAX`. A float compares by the decimal text that
/// its `Display` implementation writes, so `0.1` is exactly one tenth. A rule with a NaN or
/// infinite bound fails validation instead of panicking.
///
/// ```
/// use laravel::validation::{Number, Rule, Rules};
///
/// let limit: Number = u64::MAX.into();
/// let rules = Rules::new().field("count", [Rule::max_value(limit)]);
/// ```
#[derive(Clone, Debug)]
pub struct Number {
    text: String,
    decimal: Option<Decimal>,
}

impl fmt::Display for Number {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.text)
    }
}

macro_rules! from_number {
    ($($kind:ty),* $(,)?) => {
        $(impl From<$kind> for Number {
            fn from(value: $kind) -> Self {
                let text = value.to_string();
                let decimal = Decimal::parse(&text);
                Self { text, decimal }
            }
        })*
    };
}

from_number!(i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize, f32, f64);

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct Decimal {
    negative: bool,
    digits: String,
    magnitude: i128,
}

impl Decimal {
    fn from_value(value: Option<&InputValue>) -> Option<Self> {
        match value? {
            InputValue::String(text) => Self::parse(text),
            InputValue::Number(number) => Self::parse(&number.to_string()),
            _ => None,
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if !text.parse::<f64>().ok()?.is_finite() {
            return None;
        }
        let negative = text.starts_with('-');
        let text = text.strip_prefix(['+', '-']).unwrap_or(text);
        let (mantissa, exponent) = match text.split_once(['e', 'E']) {
            Some((mantissa, exponent)) => (mantissa, exponent.parse::<i64>().ok()?),
            None => (text, 0),
        };
        let fractional = mantissa.split_once('.').map_or(0, |(_, fraction)| fraction.len());
        let digits = mantissa.replace('.', "");
        let digits = digits.trim_start_matches('0');
        let magnitude = if digits.is_empty() {
            0
        } else {
            i128::from(exponent) - fractional as i128 + digits.len() as i128
        };
        Some(Self {
            negative: negative && !digits.is_empty(),
            digits: digits.trim_end_matches('0').to_owned(),
            magnitude,
        })
    }

    fn compare(&self, other: &Self) -> Ordering {
        if self.negative != other.negative {
            return if self.negative {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        let absolute = match (self.digits.is_empty(), other.digits.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => self.magnitude.cmp(&other.magnitude).then_with(|| {
                (0..self.digits.len().max(other.digits.len()))
                    .map(|index| {
                        self.digits
                            .as_bytes()
                            .get(index)
                            .unwrap_or(&b'0')
                            .cmp(other.digits.as_bytes().get(index).unwrap_or(&b'0'))
                    })
                    .find(|order| *order != Ordering::Equal)
                    .unwrap_or(Ordering::Equal)
            }),
        };
        if self.negative { absolute.reverse() } else { absolute }
    }

    fn multiple_of(&self, divisor: &Self) -> bool {
        if divisor.digits.is_empty() {
            return false;
        }
        if self.digits.is_empty() {
            return true;
        }
        let exponent =
            (self.magnitude - self.digits.len() as i128) - (divisor.magnitude - divisor.digits.len() as i128);
        if exponent < 0 {
            return false;
        }
        let (Some(numerator), Some(denominator)) = (
            BigUint::parse_bytes(self.digits.as_bytes(), 10),
            BigUint::parse_bytes(divisor.digits.as_bytes(), 10),
        ) else {
            return false;
        };
        let factor = BigUint::from(10u8).modpow(&BigUint::from(exponent as u128), &denominator);
        (numerator % &denominator * factor % denominator) == BigUint::default()
    }
}

pub(super) fn same_number(left: &serde_json::Number, right: &serde_json::Number) -> bool {
    if left.is_f64() != right.is_f64() {
        return false;
    }
    match (Decimal::parse(&left.to_string()), Decimal::parse(&right.to_string())) {
        (Some(left), Some(right)) => left == right,
        _ => left == right,
    }
}

pub(super) fn decimal(field: &Field<'_>, min: usize, max: Option<usize>) -> Option<Message> {
    let text = match field.value {
        Some(InputValue::String(text)) => Some(Cow::Borrowed(text.as_str())),
        Some(InputValue::Number(number)) => Some(Cow::Owned(number.to_string())),
        _ => None,
    };
    let valid = text.is_some_and(|text| {
        if Decimal::parse(&text).is_none() {
            return false;
        }
        let unsigned = text.strip_prefix(['+', '-']).unwrap_or(&text);
        let (integer, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        integer
            .bytes()
            .chain(fraction.bytes())
            .all(|byte| byte.is_ascii_digit())
            && (min..=max.unwrap_or(min)).contains(&fraction.len())
    });
    (!valid).then(|| {
        let places = max.map_or_else(|| min.to_string(), |max| format!("{min}-{max}"));
        Message::rule("decimal").with("decimal", places)
    })
}

pub(super) fn multiple_of(field: &Field<'_>, divisor: &Number) -> Option<Message> {
    let valid = Decimal::from_value(field.value)
        .zip(divisor.decimal.as_ref())
        .is_some_and(|(value, divisor)| value.multiple_of(divisor));
    (!valid).then(|| Message::rule("multiple_of").with("value", divisor.to_string()))
}

pub(super) fn min_value(field: &Field<'_>, min: &Number) -> Option<Message> {
    numeric(field, |value| {
        (!at_least(&value, min)).then(|| Message::rule("min_value").with("min", min.to_string()))
    })
}

pub(super) fn max_value(field: &Field<'_>, max: &Number) -> Option<Message> {
    numeric(field, |value| {
        (!at_most(&value, max)).then(|| Message::rule("max_value").with("max", max.to_string()))
    })
}

pub(super) fn between(field: &Field<'_>, min: &Number, max: &Number) -> Option<Message> {
    numeric(field, |value| {
        (!(at_least(&value, min) && at_most(&value, max))).then(|| {
            Message::rule("between")
                .with("min", min.to_string())
                .with("max", max.to_string())
        })
    })
}

pub(super) fn compare(
    field: &Field<'_>,
    other: &str,
    rule: &'static str,
    expected: fn(Ordering) -> bool,
) -> Option<Message> {
    numeric(field, |value| {
        let reference = field.get(other);
        let number = Decimal::from_value(reference);
        let order = number.as_ref().map(|other| value.compare(other));
        (!order.is_some_and(expected)).then(|| {
            let label = field.other_label(other);
            let display = match (number, reference) {
                (Some(_), Some(InputValue::String(text))) => text.trim().to_owned(),
                (Some(_), Some(value @ InputValue::Number(_))) => display_value(value),
                _ => label.clone(),
            };
            Message::rule(rule).with("value", display).with("other", label)
        })
    })
}

fn numeric(field: &Field<'_>, check: impl FnOnce(Decimal) -> Option<Message>) -> Option<Message> {
    Decimal::from_value(field.value).map_or_else(|| Some(Message::rule("numeric")), check)
}

fn at_least(value: &Decimal, bound: &Number) -> bool {
    bound
        .decimal
        .as_ref()
        .is_some_and(|bound| value.compare(bound) != Ordering::Less)
}

fn at_most(value: &Decimal, bound: &Number) -> bool {
    bound
        .decimal
        .as_ref()
        .is_some_and(|bound| value.compare(bound) != Ordering::Greater)
}
