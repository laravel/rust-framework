use serde_json::Value;

use super::messages::{Message, display_json_value, display_value};
use super::{Field, blank};
use crate::http::input::InputValue;

/// What a request submitted under a name. An uploaded file is an [`InputValue::File`].
#[derive(Clone, Copy)]
pub(super) enum Submitted<'a> {
    Absent,
    Value(&'a InputValue),
}

impl<'a> Submitted<'a> {
    fn of(field: &Field<'a>) -> Self {
        field.value.map_or(Self::Absent, Self::Value)
    }

    fn other(field: &Field<'a>, name: &str) -> Self {
        field.get(name).map_or(Self::Absent, Self::Value)
    }
}

pub(super) fn filled_when_present(field: &Field<'_>) -> Option<Message> {
    expect(field, "filled", |submitted| missing(submitted) || filled(submitted))
}

pub(super) fn prohibits(field: &Field<'_>, others: &[String]) -> Option<Message> {
    (filled(Submitted::of(field)) && any_filled(field, others))
        .then(|| Message::rule("prohibits").with("other", labels(field, others)))
}

pub(super) fn expect(field: &Field<'_>, rule: &'static str, valid: fn(Submitted<'_>) -> bool) -> Option<Message> {
    (!valid(Submitted::of(field))).then(|| Message::rule(rule))
}

pub(super) fn required_if(field: &Field<'_>, other: &str, value: &Value) -> Option<Message> {
    let valid = filled(Submitted::of(field)) || field.get(other).is_none();
    equals_failure(field, "required_if", other, value, valid)
}

pub(super) fn if_equals(
    field: &Field<'_>,
    rule: &'static str,
    other: &str,
    value: &Value,
    valid: fn(Submitted<'_>) -> bool,
) -> Option<Message> {
    equals_failure(field, rule, other, value, valid(Submitted::of(field)))
}

fn equals_failure(field: &Field<'_>, rule: &'static str, other: &str, value: &Value, valid: bool) -> Option<Message> {
    let actual = field.get(other).unwrap_or(&InputValue::Null);
    (condition_matches(actual, value) && !valid).then(|| {
        Message::rule(rule)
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
    valid: fn(Submitted<'_>) -> bool,
) -> Option<Message> {
    let actual = field.get(other).unwrap_or(&InputValue::Null);
    (!condition_matches(actual, value) && !valid(Submitted::of(field))).then(|| {
        Message::rule(rule)
            .with("other", field.other_label(other))
            .with(parameter, display_json_value(value))
    })
}

pub(super) fn when_other(
    field: &Field<'_>,
    rule: &'static str,
    other: &str,
    active: fn(Submitted<'_>) -> bool,
    valid: fn(Submitted<'_>) -> bool,
) -> Option<Message> {
    (active(Submitted::other(field, other)) && !valid(Submitted::of(field)))
        .then(|| Message::rule(rule).with("other", field.other_label(other)))
}

pub(super) fn with_others(
    field: &Field<'_>,
    rule: &'static str,
    others: &[String],
    active: fn(&Field<'_>, &[String]) -> bool,
    valid: fn(Submitted<'_>) -> bool,
) -> Option<Message> {
    (active(field, others) && !valid(Submitted::of(field)))
        .then(|| Message::rule(rule).with("values", labels(field, others)))
}

pub(super) fn any_filled(field: &Field<'_>, others: &[String]) -> bool {
    others.iter().any(|other| filled(Submitted::other(field, other)))
}

pub(super) fn all_filled(field: &Field<'_>, others: &[String]) -> bool {
    others.iter().all(|other| filled(Submitted::other(field, other)))
}

pub(super) fn any_empty(field: &Field<'_>, others: &[String]) -> bool {
    !all_filled(field, others)
}

pub(super) fn all_empty(field: &Field<'_>, others: &[String]) -> bool {
    !any_filled(field, others)
}

pub(super) fn any_present(field: &Field<'_>, others: &[String]) -> bool {
    others.iter().any(|other| present(Submitted::other(field, other)))
}

pub(super) fn all_present(field: &Field<'_>, others: &[String]) -> bool {
    others.iter().all(|other| present(Submitted::other(field, other)))
}

pub(super) fn present(submitted: Submitted<'_>) -> bool {
    !matches!(submitted, Submitted::Absent)
}

pub(super) fn missing(submitted: Submitted<'_>) -> bool {
    !present(submitted)
}

pub(super) fn empty(submitted: Submitted<'_>) -> bool {
    !filled(submitted)
}

fn labels(field: &Field<'_>, others: &[String]) -> String {
    others
        .iter()
        .map(|other| field.other_label(other))
        .collect::<Vec<_>>()
        .join(" / ")
}

pub(super) fn accepted(submitted: Submitted<'_>) -> bool {
    match submitted {
        Submitted::Value(InputValue::Bool(true)) => true,
        Submitted::Value(InputValue::Number(n)) => n.as_i64() == Some(1),
        Submitted::Value(InputValue::String(s)) => matches!(s.as_str(), "yes" | "on" | "1" | "true"),
        _ => false,
    }
}

pub(super) fn declined(submitted: Submitted<'_>) -> bool {
    match submitted {
        Submitted::Value(InputValue::Bool(false)) => true,
        Submitted::Value(InputValue::Number(n)) => n.as_i64() == Some(0),
        Submitted::Value(InputValue::String(s)) => matches!(s.as_str(), "no" | "off" | "0" | "false"),
        _ => false,
    }
}

pub(super) fn filled(submitted: Submitted<'_>) -> bool {
    match submitted {
        Submitted::Absent | Submitted::Value(InputValue::Null) => false,
        Submitted::Value(InputValue::String(value)) => !blank(value),
        Submitted::Value(InputValue::Array(value)) => !value.is_empty(),
        Submitted::Value(InputValue::Object(value)) => !value.is_empty(),
        Submitted::Value(_) => true,
    }
}

fn condition_matches(actual: &InputValue, expected: &Value) -> bool {
    match expected {
        Value::Bool(expected) => super::typed::deserialize::<bool>(actual, &[]).ok() == Some(*expected),
        Value::Number(expected) if expected.is_i64() => {
            super::typed::deserialize::<i64>(actual, &[]).ok() == expected.as_i64()
        }
        Value::Number(expected) if expected.is_u64() => {
            super::typed::deserialize::<u64>(actual, &[]).ok() == expected.as_u64()
        }
        Value::Number(expected) => super::typed::deserialize::<f64>(actual, &[]).ok() == expected.as_f64(),
        Value::Null => actual.is_null(),
        Value::String(expected) => actual.as_str() == Some(expected.as_str()),
        _ => actual == &InputValue::from(expected.clone()),
    }
}
