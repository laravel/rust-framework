use serde_json::Value;

use super::messages::Message;
use super::{Field, blank};

pub(super) fn required(field: &Field<'_>) -> Option<Message> {
    expect(field, "required", filled)
}

pub(super) fn filled_when_present(field: &Field<'_>) -> Option<Message> {
    expect(field, "filled", |value| value.is_none() || filled(value))
}

pub(super) fn prohibits(field: &Field<'_>, others: &[String]) -> Option<Message> {
    (filled(field.value) && others.iter().any(|other| filled(field.get(other))))
        .then(|| Message::new("prohibits").with("other", labels(field, others)))
}

pub(super) fn expect(field: &Field<'_>, rule: &'static str, valid: fn(Option<&Value>) -> bool) -> Option<Message> {
    (!valid(field.value)).then(|| Message::new(rule))
}

pub(super) fn required_if(field: &Field<'_>, other: &str, value: &Value) -> Option<Message> {
    // An absent other field never requires this one...
    let valid = filled(field.value) || field.get(other).is_none();
    equals_failure(field, "required_if", other, value, valid)
}

pub(super) fn if_equals(
    field: &Field<'_>,
    rule: &'static str,
    other: &str,
    value: &Value,
    valid: fn(Option<&Value>) -> bool,
) -> Option<Message> {
    equals_failure(field, rule, other, value, valid(field.value))
}

fn equals_failure(field: &Field<'_>, rule: &'static str, other: &str, value: &Value, valid: bool) -> Option<Message> {
    let actual = field.get(other).unwrap_or(&Value::Null);
    (condition_matches(actual, value) && !valid).then(|| {
        Message::new(rule)
            .with("other", field.other_label(other))
            .with("value", display_value(actual))
    })
}

pub(super) fn unless_equals(
    field: &Field<'_>,
    rule: &'static str,
    parameter: &'static str,
    other: &str,
    value: &Value,
    valid: fn(Option<&Value>) -> bool,
) -> Option<Message> {
    let actual = field.get(other).unwrap_or(&Value::Null);
    (!condition_matches(actual, value) && !valid(field.value)).then(|| {
        let configured = if value.is_null() {
            "null".to_owned()
        } else {
            display_value(value)
        };
        Message::new(rule)
            .with("other", field.other_label(other))
            .with(parameter, configured)
    })
}

pub(super) fn when_other(
    field: &Field<'_>,
    rule: &'static str,
    other: &str,
    active: fn(Option<&Value>) -> bool,
    valid: fn(Option<&Value>) -> bool,
) -> Option<Message> {
    (active(field.get(other)) && !valid(field.value))
        .then(|| Message::new(rule).with("other", field.other_label(other)))
}

pub(super) fn with_others(
    field: &Field<'_>,
    rule: &'static str,
    others: &[String],
    active: fn(&Field<'_>, &[String]) -> bool,
    valid: fn(Option<&Value>) -> bool,
) -> Option<Message> {
    (active(field, others) && !valid(field.value)).then(|| Message::new(rule).with("values", labels(field, others)))
}

pub(super) fn any_filled(field: &Field<'_>, others: &[String]) -> bool {
    others.iter().any(|other| filled(field.get(other)))
}

pub(super) fn all_filled(field: &Field<'_>, others: &[String]) -> bool {
    others.iter().all(|other| filled(field.get(other)))
}

pub(super) fn any_empty(field: &Field<'_>, others: &[String]) -> bool {
    !all_filled(field, others)
}

pub(super) fn all_empty(field: &Field<'_>, others: &[String]) -> bool {
    !any_filled(field, others)
}

pub(super) fn any_present(field: &Field<'_>, others: &[String]) -> bool {
    others.iter().any(|other| field.get(other).is_some())
}

pub(super) fn all_present(field: &Field<'_>, others: &[String]) -> bool {
    others.iter().all(|other| field.get(other).is_some())
}

pub(super) fn present(value: Option<&Value>) -> bool {
    value.is_some()
}

pub(super) fn missing(value: Option<&Value>) -> bool {
    value.is_none()
}

pub(super) fn empty(value: Option<&Value>) -> bool {
    !filled(value)
}

fn labels(field: &Field<'_>, others: &[String]) -> String {
    others
        .iter()
        .map(|other| field.other_label(other))
        .collect::<Vec<_>>()
        .join(" / ")
}

pub(super) fn accepted(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(true)) => true,
        Some(Value::Number(n)) => n.as_i64() == Some(1),
        Some(Value::String(s)) => matches!(s.as_str(), "yes" | "on" | "1" | "true"),
        _ => false,
    }
}

pub(super) fn declined(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(false)) => true,
        Some(Value::Number(n)) => n.as_i64() == Some(0),
        Some(Value::String(s)) => matches!(s.as_str(), "no" | "off" | "0" | "false"),
        _ => false,
    }
}

pub(super) fn filled(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::String(value)) => !blank(value),
        Some(Value::Array(value)) => !value.is_empty(),
        Some(Value::Object(value)) => !value.is_empty(),
        Some(_) => true,
    }
}

fn display_value(value: &Value) -> String {
    match value {
        Value::Null => "empty".to_owned(),
        Value::Array(_) | Value::Object(_) => "array".to_owned(),
        Value::String(value) => value.clone(),
        _ => value.to_string(),
    }
}

// Parse only the expected scalar type using form conversions; failed decoding never supplies a recovery value...
fn condition_matches(actual: &Value, expected: &Value) -> bool {
    match expected {
        Value::Bool(expected) => crate::http::typed::deserialize::<bool>(actual, &[]).ok() == Some(*expected),
        Value::Number(expected) if expected.is_i64() => {
            crate::http::typed::deserialize::<i64>(actual, &[]).ok() == expected.as_i64()
        }
        Value::Number(expected) if expected.is_u64() => {
            crate::http::typed::deserialize::<u64>(actual, &[]).ok() == expected.as_u64()
        }
        Value::Number(expected) => crate::http::typed::deserialize::<f64>(actual, &[]).ok() == expected.as_f64(),
        _ => actual == expected,
    }
}
