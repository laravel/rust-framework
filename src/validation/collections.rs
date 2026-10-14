use std::borrow::Cow;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};

use serde_json::Value;

use super::messages::Message;
use super::{Field, Rule};

impl Rule {
    pub(super) fn collection_failure(&self, field: &Field<'_>) -> Option<Message> {
        match self {
            Self::MinItems(min) => collection_len(field.value).map_or_else(
                || Some(Message::new("array")),
                |len| (len < *min).then(|| Message::new("min_items").with("min", min.to_string())),
            ),
            Self::MaxItems(max) => collection_len(field.value).map_or_else(
                || Some(Message::new("array")),
                |len| (len > *max).then(|| Message::new("max_items").with("max", max.to_string())),
            ),
            Self::List => (!is_list(field.value)).then(|| Message::new("list")),
            Self::AllowedKeys(keys) => {
                let submitted = collection_keys(field.value);
                let unexpected: Vec<_> = submitted
                    .as_ref()
                    .map(|submitted| {
                        submitted
                            .iter()
                            .filter(|key| !keys.iter().any(|allowed| allowed == key.as_ref()))
                            .map(AsRef::as_ref)
                            .collect()
                    })
                    .unwrap_or_default();
                (submitted.is_none() || !unexpected.is_empty()).then(|| {
                    Message::new("allowed_keys")
                        .with("values", keys.join(", "))
                        .with("unexpected", unexpected.join(", "))
                })
            }
            Self::RequiredKeys(keys) => collection_keys(field.value)
                .is_none_or(|submitted| {
                    !keys
                        .iter()
                        .all(|key| submitted.iter().any(|actual| key == actual.as_ref()))
                })
                .then(|| Message::new("required_keys").with("values", keys.join(", "))),
            Self::Contains(values) => collection(field.value)
                .is_none_or(|items| {
                    !values
                        .iter()
                        .all(|value| items.iter().any(|item| JsonKey(item) == JsonKey(value)))
                })
                .then(|| Message::new("contains")),
            Self::DoesntContain(values) => collection(field.value)
                .is_none_or(|items| {
                    values
                        .iter()
                        .any(|value| items.iter().any(|item| JsonKey(item) == JsonKey(value)))
                })
                .then(|| {
                    Message::new("doesnt_contain").with(
                        "values",
                        values
                            .iter()
                            .map(|value| match value {
                                Value::String(value) => value.clone(),
                                _ => value.to_string(),
                            })
                            .collect::<Vec<_>>()
                            .join(", "),
                    )
                }),
            Self::Distinct => collection(field.value).map_or_else(
                || Some(Message::new("array")),
                |items| {
                    let mut seen = HashSet::with_capacity(items.len());
                    items
                        .into_iter()
                        .any(|value| !seen.insert(JsonKey(value)))
                        .then(|| Message::new("distinct"))
                },
            ),
            _ => None,
        }
    }
}

fn is_list(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Array(_)) => true,
        Some(Value::Object(items)) => items.keys().enumerate().all(|(index, key)| *key == index.to_string()),
        _ => false,
    }
}

fn collection_len(value: Option<&Value>) -> Option<usize> {
    match value? {
        Value::Array(items) => Some(items.len()),
        Value::Object(items) => Some(items.len()),
        _ => None,
    }
}

fn collection_keys(value: Option<&Value>) -> Option<Vec<Cow<'_, str>>> {
    match value? {
        Value::Array(items) => Some((0..items.len()).map(|index| Cow::Owned(index.to_string())).collect()),
        Value::Object(items) => Some(items.keys().map(|key| Cow::Borrowed(key.as_str())).collect()),
        _ => None,
    }
}

fn collection(value: Option<&Value>) -> Option<Vec<&Value>> {
    match value? {
        Value::Array(items) => Some(items.iter().collect()),
        Value::Object(items) => Some(items.values().collect()),
        _ => None,
    }
}

// Hash JSON objects independent of their key order, as Value's equality does...
pub(super) struct JsonKey<'a>(pub(super) &'a Value);

impl PartialEq for JsonKey<'_> {
    fn eq(&self, other: &Self) -> bool {
        match (self.0, other.0) {
            (Value::Number(left), Value::Number(right)) => super::numeric::same_number(left, right),
            (Value::Array(left), Value::Array(right)) => {
                left.len() == right.len()
                    && left
                        .iter()
                        .zip(right)
                        .all(|(left, right)| JsonKey(left) == JsonKey(right))
            }
            (Value::Object(left), Value::Object(right)) => {
                left.len() == right.len()
                    && left
                        .iter()
                        .all(|(key, value)| right.get(key).is_some_and(|right| JsonKey(value) == JsonKey(right)))
            }
            _ => self.0 == other.0,
        }
    }
}
impl Eq for JsonKey<'_> {}
impl Hash for JsonKey<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self.0 {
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
                    JsonKey(value).hash(state);
                }
            }
            Value::Object(values) => {
                5_u8.hash(state);
                values.len().hash(state);
                let mut entries: Vec<_> = values.iter().collect();
                entries.sort_unstable_by_key(|(key, _)| *key);
                for (key, value) in entries {
                    key.hash(state);
                    JsonKey(value).hash(state);
                }
            }
        }
    }
}
