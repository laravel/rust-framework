use serde_json::Value;

use super::messages::Message;
use super::{Field, Rule, blank};

impl Rule {
    pub(super) fn presence_failure(&self, field: &Field<'_>) -> Option<Message> {
        let has_value = filled(field.value);
        let present = field.value.is_some();
        let conditional =
            |other: &str, expected: &Value| condition_matches(field.get(other).unwrap_or(&Value::Null), expected);
        let message = |rule, other: &str, parameter, value: String| {
            Message::new(rule)
                .with("other", field.other_label(other))
                .with(parameter, value)
        };
        let fields_message = |rule, others: &[String]| Message::new(rule).with("values", labels(field, others));
        match self {
            Self::Required => (!has_value).then(|| Message::new("required")),
            Self::Filled => (present && !has_value).then(|| Message::new("filled")),
            Self::Present => (!present).then(|| Message::new("present")),
            Self::Missing => present.then(|| Message::new("missing")),
            Self::Prohibited => has_value.then(|| Message::new("prohibited")),
            Self::Accepted => (!accepted(field.value)).then(|| Message::new("accepted")),
            Self::Declined => (!declined(field.value)).then(|| Message::new("declined")),
            Self::RequiredIf { field: other, value }
            | Self::AcceptedIf { field: other, value }
            | Self::DeclinedIf { field: other, value }
            | Self::PresentIf { field: other, value }
            | Self::MissingIf { field: other, value }
            | Self::ProhibitedIf { field: other, value } => {
                let (rule, valid) = match self {
                    Self::RequiredIf { .. } => ("required_if", has_value || field.get(other).is_none()),
                    Self::AcceptedIf { .. } => ("accepted_if", accepted(field.value)),
                    Self::DeclinedIf { .. } => ("declined_if", declined(field.value)),
                    Self::PresentIf { .. } => ("present_if", present),
                    Self::MissingIf { .. } => ("missing_if", !present),
                    _ => ("prohibited_if", !has_value),
                };
                (conditional(other, value) && !valid).then(|| {
                    message(
                        rule,
                        other,
                        "value",
                        display_value(field.get(other).unwrap_or(&Value::Null)),
                    )
                })
            }
            Self::RequiredUnless { field: other, value }
            | Self::PresentUnless { field: other, value }
            | Self::MissingUnless { field: other, value }
            | Self::ProhibitedUnless { field: other, value } => {
                let (rule, valid, plural) = match self {
                    Self::RequiredUnless { .. } => ("required_unless", has_value, true),
                    Self::PresentUnless { .. } => ("present_unless", present, false),
                    Self::MissingUnless { .. } => ("missing_unless", !present, false),
                    _ => ("prohibited_unless", !has_value, true),
                };
                (!conditional(other, value) && !valid).then(|| {
                    let configured = if value.is_null() {
                        "null".to_owned()
                    } else {
                        display_value(value)
                    };
                    message(rule, other, if plural { "values" } else { "value" }, configured)
                })
            }
            Self::RequiredIfAccepted(other)
            | Self::RequiredIfDeclined(other)
            | Self::ProhibitedIfAccepted(other)
            | Self::ProhibitedIfDeclined(other) => {
                let (rule, active, valid) = match self {
                    Self::RequiredIfAccepted(_) => ("required_if_accepted", accepted(field.get(other)), has_value),
                    Self::RequiredIfDeclined(_) => ("required_if_declined", declined(field.get(other)), has_value),
                    Self::ProhibitedIfAccepted(_) => ("prohibited_if_accepted", accepted(field.get(other)), !has_value),
                    _ => ("prohibited_if_declined", declined(field.get(other)), !has_value),
                };
                (active && !valid).then(|| Message::new(rule).with("other", field.other_label(other)))
            }
            Self::RequiredWith(others)
            | Self::RequiredWithAll(others)
            | Self::RequiredWithout(others)
            | Self::RequiredWithoutAll(others)
            | Self::PresentWith(others)
            | Self::PresentWithAll(others)
            | Self::MissingWith(others)
            | Self::MissingWithAll(others) => {
                let any_filled = || others.iter().any(|other| filled(field.get(other)));
                let all_filled = || others.iter().all(|other| filled(field.get(other)));
                let any_present = || others.iter().any(|other| field.get(other).is_some());
                let all_present = || others.iter().all(|other| field.get(other).is_some());
                let (rule, active, valid) = match self {
                    Self::RequiredWith(_) => ("required_with", any_filled(), has_value),
                    Self::RequiredWithAll(_) => ("required_with_all", all_filled(), has_value),
                    Self::RequiredWithout(_) => ("required_without", !all_filled(), has_value),
                    Self::RequiredWithoutAll(_) => ("required_without_all", !any_filled(), has_value),
                    Self::PresentWith(_) => ("present_with", any_present(), present),
                    Self::PresentWithAll(_) => ("present_with_all", all_present(), present),
                    Self::MissingWith(_) => ("missing_with", any_present(), !present),
                    _ => ("missing_with_all", all_present(), !present),
                };
                (active && !valid).then(|| fields_message(rule, others))
            }
            Self::Prohibits(others) => (has_value && others.iter().any(|other| filled(field.get(other))))
                .then(|| Message::new("prohibits").with("other", labels(field, others))),
            _ => None,
        }
    }
}

fn labels(field: &Field<'_>, others: &[String]) -> String {
    others
        .iter()
        .map(|other| field.other_label(other))
        .collect::<Vec<_>>()
        .join(" / ")
}

fn accepted(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(true)) => true,
        Some(Value::Number(n)) => n.as_i64() == Some(1) && !n.is_f64(),
        Some(Value::String(s)) => matches!(s.as_str(), "yes" | "on" | "1" | "true"),
        _ => false,
    }
}

fn declined(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(false)) => true,
        Some(Value::Number(n)) => n.as_i64() == Some(0) && !n.is_f64(),
        Some(Value::String(s)) => matches!(s.as_str(), "no" | "off" | "0" | "false"),
        _ => false,
    }
}

fn filled(value: Option<&Value>) -> bool {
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
