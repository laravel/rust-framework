use std::borrow::Cow;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};

use super::messages::{Message, display_value};
use super::numeric::Decimal;
use super::presence::parse_bool;
use super::{Field, ValueKind};
use crate::http::input::InputValue;

pub(super) fn min_items(field: &Field<'_>, min: usize) -> Option<Message> {
    item_count(field).map_or_else(
        || Some(Message::rule("array").implied_by_type()),
        |len| (len < min).then(|| Message::rule("min_items").with("min", min.to_string())),
    )
}

pub(super) fn max_items(field: &Field<'_>, max: usize) -> Option<Message> {
    item_count(field).map_or_else(
        || Some(Message::rule("array").implied_by_type()),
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

pub(super) fn contains(field: &Field<'_>, values: &[InputValue]) -> Option<Message> {
    collection(field.value)
        .is_none_or(|items| {
            !values
                .iter()
                .all(|value| items.iter().any(|item| value_equal(item, value, field.item_kind)))
        })
        .then(|| Message::rule("contains"))
}

pub(super) fn doesnt_contain(field: &Field<'_>, values: &[InputValue]) -> Option<Message> {
    collection(field.value)
        .is_none_or(|items| {
            values
                .iter()
                .any(|value| items.iter().any(|item| value_equal(item, value, field.item_kind)))
        })
        .then(|| {
            Message::rule("doesnt_contain").with(
                "values",
                values.iter().map(display_value).collect::<Vec<_>>().join(", "),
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
                .any(|value| !seen.insert(Distinct(value, field.item_kind)))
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

struct Distinct<'a>(&'a InputValue, ValueKind);

impl PartialEq for Distinct<'_> {
    fn eq(&self, other: &Self) -> bool {
        value_equal(self.0, other.0, self.1)
    }
}

impl Eq for Distinct<'_> {}

impl Hash for Distinct<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self.1 {
            ValueKind::Numeric => {
                if let Some(decimal) = Decimal::from_value(Some(self.0)) {
                    10_u8.hash(state);
                    decimal.hash(state);
                    return;
                }
            }
            ValueKind::Bool => {
                if let Some(boolean) = parse_bool(self.0) {
                    11_u8.hash(state);
                    boolean.hash(state);
                    return;
                }
            }
            ValueKind::Raw => {}
        }
        hash_input(self.0, state);
    }
}

fn value_equal(left: &InputValue, right: &InputValue, kind: ValueKind) -> bool {
    match kind {
        ValueKind::Numeric => match (Decimal::from_value(Some(left)), Decimal::from_value(Some(right))) {
            (Some(left), Some(right)) => left == right,
            (None, None) => same_input(left, right),
            _ => false,
        },
        ValueKind::Bool => match (parse_bool(left), parse_bool(right)) {
            (Some(left), Some(right)) => left == right,
            (None, None) => same_input(left, right),
            _ => false,
        },
        ValueKind::Raw => same_input(left, right),
    }
}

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
