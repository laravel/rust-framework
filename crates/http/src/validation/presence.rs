use serde_json::Value;

use super::messages::{Message, display_value};
use super::numeric::Decimal;
use super::{Field, Schema, ValueKind, blank};
use crate::http::input::InputValue;

pub(super) fn filled_when_present(field: &Field<'_>) -> Option<Message> {
    expect(field, "filled", |submitted| missing(submitted) || filled(submitted))
}

pub(super) fn prohibits(field: &Field<'_>, others: &[String]) -> Option<Message> {
    (filled(field.value) && any_filled(field, others))
        .then(|| Message::rule("prohibits").with("other", labels(field, others)))
}

pub(super) fn expect(field: &Field<'_>, rule: &'static str, valid: fn(Option<&InputValue>) -> bool) -> Option<Message> {
    (!valid(field.value)).then(|| Message::rule(rule))
}

pub(super) fn required_if(field: &Field<'_>, other: &str, value: &Value) -> Option<Message> {
    let valid = filled(field.value) || field.get(other).is_none();
    equals_failure(field, "required_if", other, value, valid)
}

pub(super) fn if_equals(
    field: &Field<'_>,
    rule: &'static str,
    other: &str,
    value: &Value,
    valid: fn(Option<&InputValue>) -> bool,
) -> Option<Message> {
    equals_failure(field, rule, other, value, valid(field.value))
}

fn equals_failure(field: &Field<'_>, rule: &'static str, other: &str, value: &Value, valid: bool) -> Option<Message> {
    let actual = field.get(other).unwrap_or(&InputValue::Null);
    let other_schema = field.other_schema(other);
    (condition_matches(actual, value, field.other_value_kind(other), other_schema.as_ref()) && !valid).then(|| {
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
    valid: fn(Option<&InputValue>) -> bool,
) -> Option<Message> {
    let actual = field.get(other).unwrap_or(&InputValue::Null);
    let other_schema = field.other_schema(other);
    (!condition_matches(actual, value, field.other_value_kind(other), other_schema.as_ref()) && !valid(field.value))
        .then(|| {
            Message::rule(rule)
                .with("other", field.other_label(other))
                .with(parameter, display_value(&InputValue::from(value.clone())))
        })
}

pub(super) fn when_other(
    field: &Field<'_>,
    rule: &'static str,
    other: &str,
    active: fn(Option<&InputValue>) -> bool,
    valid: fn(Option<&InputValue>) -> bool,
) -> Option<Message> {
    (active(field.get(other)) && !valid(field.value))
        .then(|| Message::rule(rule).with("other", field.other_label(other)))
}

pub(super) fn with_others(
    field: &Field<'_>,
    rule: &'static str,
    others: &[String],
    active: fn(&Field<'_>, &[String]) -> bool,
    valid: fn(Option<&InputValue>) -> bool,
) -> Option<Message> {
    (active(field, others) && !valid(field.value)).then(|| Message::rule(rule).with("values", labels(field, others)))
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
    others.iter().any(|other| present(field.get(other)))
}

pub(super) fn all_present(field: &Field<'_>, others: &[String]) -> bool {
    others.iter().all(|other| present(field.get(other)))
}

pub(super) fn present(submitted: Option<&InputValue>) -> bool {
    submitted.is_some()
}

pub(super) fn missing(submitted: Option<&InputValue>) -> bool {
    !present(submitted)
}

pub(super) fn empty(submitted: Option<&InputValue>) -> bool {
    !filled(submitted)
}

fn labels(field: &Field<'_>, others: &[String]) -> String {
    others
        .iter()
        .map(|other| field.other_label(other))
        .collect::<Vec<_>>()
        .join(" / ")
}

/// Parses a submitted value as a boolean using the single accepted/declined vocabulary shared by
/// validation rules and typed deserialization.
pub(super) fn parse_bool(value: &InputValue) -> Option<bool> {
    match value {
        InputValue::Bool(value) => Some(*value),
        InputValue::Number(number) => match number.as_i64() {
            Some(1) => Some(true),
            Some(0) => Some(false),
            _ => None,
        },
        InputValue::String(text) => parse_bool_str(text),
        _ => None,
    }
}

pub(super) fn parse_bool_str(text: &str) -> Option<bool> {
    match text {
        "1" | "true" | "on" | "yes" => Some(true),
        "0" | "false" | "off" | "no" => Some(false),
        _ => None,
    }
}

pub(super) fn accepted(submitted: Option<&InputValue>) -> bool {
    submitted.and_then(parse_bool) == Some(true)
}

pub(super) fn declined(submitted: Option<&InputValue>) -> bool {
    submitted.and_then(parse_bool) == Some(false)
}

pub(super) fn filled(submitted: Option<&InputValue>) -> bool {
    match submitted {
        None | Some(InputValue::Null) => false,
        Some(InputValue::String(value)) => !blank(value),
        Some(InputValue::Array(value)) => !value.is_empty(),
        Some(InputValue::Object(value)) => !value.is_empty(),
        Some(_) => true,
    }
}

fn condition_matches(
    actual: &InputValue,
    expected: &Value,
    other_kind: ValueKind,
    other_schema: Option<&Schema>,
) -> bool {
    match expected {
        Value::Bool(expected) => parse_bool(actual) == Some(*expected),
        Value::Number(expected) => {
            if other_kind == ValueKind::Bool
                && let Some(flag) = expected.as_i64().and_then(|number| match number {
                    0 => Some(false),
                    1 => Some(true),
                    _ => None,
                })
            {
                return parse_bool(actual) == Some(flag);
            }
            Decimal::parse_for_kind(&expected.to_string(), other_kind).is_some_and(|expected| {
                Decimal::from_value_for_kind(Some(actual), other_kind).as_ref() == Some(&expected)
            })
        }
        Value::Null => actual.is_null(),
        Value::String(expected) => super::canonical::parse_str(expected, other_kind).map_or_else(
            || actual.as_str() == Some(expected.as_str()),
            |expected| super::canonical::parse_value(actual, other_kind).as_ref() == Some(&expected),
        ),
        Value::Array(_) | Value::Object(_) => {
            let expected = InputValue::from(expected.clone());
            super::canonical::values_equal(actual, &expected, other_kind, other_kind, other_schema)
        }
    }
}
