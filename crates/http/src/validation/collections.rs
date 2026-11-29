use std::borrow::Cow;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};

use serde_json::Value;

use super::Field;
use super::messages::{Message, display_json_value};
use crate::http::input::InputValue;

pub(super) fn min_items(field: &Field<'_>, min: usize) -> Option<Message> {
    item_count(field).map_or_else(
        || Some(Message::rule("array")),
        |len| (len < min).then(|| Message::rule("min_items").with("min", min.to_string())),
    )
}

pub(super) fn max_items(field: &Field<'_>, max: usize) -> Option<Message> {
    item_count(field).map_or_else(
        || Some(Message::rule("array")),
        |len| (len > max).then(|| Message::rule("max_items").with("max", max.to_string())),
    )
}

pub(super) fn list(field: &Field<'_>) -> Option<Message> {
    (!is_list(field.value)).then(|| Message::rule("list"))
}

pub(super) fn allowed_keys(field: &Field<'_>, keys: &[String]) -> Option<Message> {
    let failure = |unexpected: &[&str]| {
        Message::rule("allowed_keys")
            .with("values", keys.join(", "))
            .with("unexpected", unexpected.join(", "))
    };
    let Some(submitted) = collection_keys(field.value) else {
        return Some(failure(&[]));
    };
    let unexpected: Vec<_> = submitted
        .iter()
        .map(AsRef::as_ref)
        .filter(|key| !keys.iter().any(|allowed| allowed == key))
        .collect();
    (!unexpected.is_empty()).then(|| failure(&unexpected))
}

pub(super) fn required_keys(field: &Field<'_>, keys: &[String]) -> Option<Message> {
    collection_keys(field.value)
        .is_none_or(|submitted| {
            !keys
                .iter()
                .all(|key| submitted.iter().any(|actual| key == actual.as_ref()))
        })
        .then(|| Message::rule("required_keys").with("values", keys.join(", ")))
}

pub(super) fn contains(field: &Field<'_>, values: &[Value]) -> Option<Message> {
    collection(field.value)
        .is_none_or(|items| {
            !values
                .iter()
                .all(|value| items.iter().any(|item| InputKey::Input(item) == InputKey::Json(value)))
        })
        .then(|| Message::rule("contains"))
}

pub(super) fn doesnt_contain(field: &Field<'_>, values: &[Value]) -> Option<Message> {
    collection(field.value)
        .is_none_or(|items| {
            values
                .iter()
                .any(|value| items.iter().any(|item| InputKey::Input(item) == InputKey::Json(value)))
        })
        .then(|| {
            Message::rule("doesnt_contain").with(
                "values",
                values.iter().map(display_json_value).collect::<Vec<_>>().join(", "),
            )
        })
}

pub(super) fn distinct(field: &Field<'_>) -> Option<Message> {
    collection(field.value).map_or_else(
        || Some(Message::rule("array")),
        |items| {
            let mut seen = HashSet::with_capacity(items.len());
            items
                .into_iter()
                .any(|value| !seen.insert(InputKey::Input(value)))
                .then(|| Message::rule("distinct"))
        },
    )
}

fn is_list(value: Option<&InputValue>) -> bool {
    match value {
        Some(InputValue::Array(_)) => true,
        Some(InputValue::Object(items)) => items.keys().enumerate().all(|(index, key)| *key == index.to_string()),
        _ => false,
    }
}

/// The number of items in the field's list or map.
fn item_count(field: &Field<'_>) -> Option<usize> {
    match field.value {
        Some(InputValue::Array(items)) => Some(items.len()),
        Some(InputValue::Object(items)) => Some(items.len()),
        _ => None,
    }
}

fn collection_keys(value: Option<&InputValue>) -> Option<Vec<Cow<'_, str>>> {
    match value? {
        InputValue::Array(items) => Some((0..items.len()).map(|index| Cow::Owned(index.to_string())).collect()),
        InputValue::Object(items) => Some(items.keys().map(|key| Cow::Borrowed(key.as_str())).collect()),
        _ => None,
    }
}

fn collection(value: Option<&InputValue>) -> Option<Vec<&InputValue>> {
    match value? {
        InputValue::Array(items) => Some(items.iter().collect()),
        InputValue::Object(items) => Some(items.values().collect()),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum InputKey<'a> {
    Input(&'a InputValue),
    Json(&'a Value),
}

impl PartialEq for InputKey<'_> {
    fn eq(&self, other: &Self) -> bool {
        match (*self, *other) {
            (Self::Input(left), Self::Input(right)) => same_input(left, right),
            (Self::Input(left), Self::Json(right)) | (Self::Json(right), Self::Input(left)) => {
                same_input_json(left, right)
            }
            (Self::Json(left), Self::Json(right)) => left == right,
        }
    }
}
impl Eq for InputKey<'_> {}

fn same_input(left: &InputValue, right: &InputValue) -> bool {
    match (left, right) {
        (InputValue::Number(left), InputValue::Number(right)) => super::numeric::same_number(left, right),
        (InputValue::Array(left), InputValue::Array(right)) => {
            left.len() == right.len() && left.iter().zip(right).all(|(l, r)| same_input(l, r))
        }
        (InputValue::Object(left), InputValue::Object(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .all(|(key, value)| right.get(key).is_some_and(|right| same_input(value, right)))
        }
        _ => left == right,
    }
}

fn same_input_json(left: &InputValue, right: &Value) -> bool {
    match (left, right) {
        (InputValue::Null, Value::Null) => true,
        (InputValue::Bool(left), Value::Bool(right)) => left == right,
        (InputValue::Number(left), Value::Number(right)) => super::numeric::same_number(left, right),
        (InputValue::String(left), Value::String(right)) => left == right,
        (InputValue::Array(left), Value::Array(right)) => {
            left.len() == right.len() && left.iter().zip(right).all(|(l, r)| same_input_json(l, r))
        }
        (InputValue::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .all(|(key, value)| right.get(key).is_some_and(|right| same_input_json(value, right)))
        }
        _ => false,
    }
}

impl Hash for InputKey<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match *self {
            Self::Input(value) => hash_input(value, state),
            Self::Json(value) => hash_json(value, state),
        }
    }
}

fn hash_input<H: Hasher>(value: &InputValue, state: &mut H) {
    match value {
        InputValue::Null => 0_u8.hash(state),
        InputValue::Bool(value) => {
            1_u8.hash(state);
            value.hash(state);
        }
        InputValue::Number(value) => {
            2_u8.hash(state);
            value.is_f64().hash(state);
            match super::numeric::Decimal::parse(&value.to_string()) {
                Some(decimal) => decimal.hash(state),
                None => value.to_string().hash(state),
            }
        }
        InputValue::String(value) => {
            3_u8.hash(state);
            value.hash(state);
        }
        InputValue::Array(values) => {
            4_u8.hash(state);
            values.len().hash(state);
            for value in values {
                hash_input(value, state);
            }
        }
        InputValue::Object(values) => {
            5_u8.hash(state);
            values.len().hash(state);
            let mut entries: Vec<_> = values.iter().collect();
            entries.sort_unstable_by_key(|(key, _)| *key);
            for (key, value) in entries {
                key.hash(state);
                hash_input(value, state);
            }
        }
        InputValue::File(file) => {
            6_u8.hash(state);
            file.path().hash(state);
        }
    }
}

fn hash_json<H: Hasher>(value: &Value, state: &mut H) {
    match value {
        Value::Null => 0_u8.hash(state),
        Value::Bool(value) => {
            1_u8.hash(state);
            value.hash(state);
        }
        Value::Number(value) => {
            2_u8.hash(state);
            value.is_f64().hash(state);
            match super::numeric::Decimal::parse(&value.to_string()) {
                Some(decimal) => decimal.hash(state),
                None => value.to_string().hash(state),
            }
        }
        Value::String(value) => {
            3_u8.hash(state);
            value.hash(state);
        }
        Value::Array(values) => {
            4_u8.hash(state);
            values.len().hash(state);
            for value in values {
                hash_json(value, state);
            }
        }
        Value::Object(values) => {
            5_u8.hash(state);
            values.len().hash(state);
            let mut entries: Vec<_> = values.iter().collect();
            entries.sort_unstable_by_key(|(key, _)| *key);
            for (key, value) in entries {
                key.hash(state);
                hash_json(value, state);
            }
        }
    }
}
