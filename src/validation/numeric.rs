use std::borrow::Cow;
use std::cmp::Ordering;
use std::fmt;

use num_bigint::BigUint;
use serde_json::Value;

use super::messages::Message;
use super::{Field, Rule};

/// A numeric validation bound or divisor, constructed from Rust integer or float values.
///
/// Integer precision is preserved. Floating-point bounds use their decimal
/// display representation. Nonfinite bounds fail validation without panicking.
///
/// ```
/// use laravel::validation::{Number, Rule, Rules};
/// let limit: Number = u64::MAX.into();
/// let rules = Rules::new().field("count", [Rule::MaxValue(limit)]);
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
    fn from_value(value: Option<&Value>) -> Option<Self> {
        match value? {
            Value::String(text) => Self::parse(text),
            Value::Number(number) => Self::parse(&number.to_string()),
            _ => None,
        }
    }

    pub(super) fn parse(text: &str) -> Option<Self> {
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
                // Compare aligned significant digits without allocating exponent-sized padding...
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
        // Canonical coefficients have no trailing zeroes, so a negative scale cannot divide evenly...
        if exponent < 0 {
            return false;
        }
        let (Some(numerator), Some(denominator)) = (
            BigUint::parse_bytes(self.digits.as_bytes(), 10),
            BigUint::parse_bytes(divisor.digits.as_bytes(), 10),
        ) else {
            return false;
        };
        // Modular exponentiation avoids allocating padding for large scientific exponents...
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

impl Rule {
    pub(super) fn decimal_failure(&self, field: &Field<'_>, min: usize, max: Option<usize>) -> Option<Message> {
        let text = match field.value {
            Some(Value::String(text)) => Some(Cow::Borrowed(text.as_str())),
            Some(Value::Number(number)) => Some(Cow::Owned(number.to_string())),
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
            let places = match max {
                None => min.to_string(),
                Some(max) => format!("{min}-{max}"),
            };
            Message::new("decimal").with("decimal", places)
        })
    }

    pub(super) fn multiple_failure(&self, field: &Field<'_>, divisor: &Number) -> Option<Message> {
        let valid = Decimal::from_value(field.value)
            .zip(divisor.decimal.as_ref())
            .is_some_and(|(value, divisor)| value.multiple_of(divisor));
        (!valid).then(|| Message::new("multiple_of").with("value", divisor.to_string()))
    }

    pub(super) fn numeric_failure(&self, field: &Field<'_>) -> Option<Message> {
        let Some(value) = Decimal::from_value(field.value) else {
            return Some(Message::new("numeric"));
        };
        let at_least = |bound: &Number| {
            bound
                .decimal
                .as_ref()
                .is_some_and(|bound| value.compare(bound) != Ordering::Less)
        };
        let at_most = |bound: &Number| {
            bound
                .decimal
                .as_ref()
                .is_some_and(|bound| value.compare(bound) != Ordering::Greater)
        };
        match self {
            Self::MinValue(min) => (!at_least(min)).then(|| Message::new("min_value").with("min", min.to_string())),
            Self::MaxValue(max) => (!at_most(max)).then(|| Message::new("max_value").with("max", max.to_string())),
            Self::Between { min, max } => (!(at_least(min) && at_most(max))).then(|| {
                Message::new("between")
                    .with("min", min.to_string())
                    .with("max", max.to_string())
            }),
            Self::Gt(other) | Self::Gte(other) | Self::Lt(other) | Self::Lte(other) => {
                let reference = field.get(other);
                let number = Decimal::from_value(reference);
                let order = number.as_ref().map(|other| value.compare(other));
                let (rule, valid) = match self {
                    Self::Gt(_) => ("gt", order.is_some_and(Ordering::is_gt)),
                    Self::Gte(_) => ("gte", order.is_some_and(Ordering::is_ge)),
                    Self::Lt(_) => ("lt", order.is_some_and(Ordering::is_lt)),
                    Self::Lte(_) => ("lte", order.is_some_and(Ordering::is_le)),
                    _ => unreachable!(),
                };
                (!valid).then(|| {
                    let label = field.other_label(other);
                    let display = match (number, reference) {
                        (Some(_), Some(Value::String(text))) => text.trim().to_owned(),
                        (Some(_), Some(Value::Number(number))) => {
                            let text = number.to_string();
                            text.strip_suffix(".0").unwrap_or(&text).to_owned()
                        }
                        _ => label.clone(),
                    };
                    Message::new(rule).with("value", display).with("other", label)
                })
            }
            _ => None,
        }
    }
}
