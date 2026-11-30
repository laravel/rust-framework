use std::borrow::Cow;
use std::collections::HashSet;

use super::Field;
use super::decoded::{Decoded, raw_strict_eq};
use super::messages::{Message, display_value};
use crate::http::input::InputValue;

pub(super) fn min_items(field: &Field<'_>, min: usize) -> Option<Message> {
    decoded_item_count(field).map_or_else(
        || Some(Message::rule("array").implied_by_type()),
        |len| (len < min).then(|| Message::rule("min_items").with("min", min.to_string())),
    )
}

pub(super) fn max_items(field: &Field<'_>, max: usize) -> Option<Message> {
    raw_or_decoded_item_count(field).map_or_else(
        || Some(Message::rule("array").implied_by_type()),
        |len| (len > max).then(|| Message::rule("max_items").with("max", max.to_string())),
    )
}

pub(super) fn list(field: &Field<'_>) -> Option<Message> {
    let valid = match field.value {
        Some(value) => is_list(Some(value)),
        None => matches!(field.decoded, Decoded::List(_) | Decoded::Tuple(_)),
    };
    (!valid).then(|| Message::rule("list"))
}

pub(super) fn allowed_keys(field: &Field<'_>, keys: &[String]) -> Option<Message> {
    let failure = |unexpected: &[&str]| {
        Message::rule("allowed_keys")
            .with("values", keys.join(", "))
            .with("unexpected", unexpected.join(", "))
    };
    let Some(submitted) = collection_keys(field) else {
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
    collection_keys(field)
        .is_none_or(|submitted| {
            !keys
                .iter()
                .all(|key| submitted.iter().any(|actual| key == actual.as_ref()))
        })
        .then(|| Message::rule("required_keys").with("values", keys.join(", ")))
}

pub(super) fn contains(field: &Field<'_>, values: &[InputValue]) -> crate::Result<Option<Message>> {
    match field.decoded {
        Decoded::List(items) | Decoded::Tuple(items) => {
            for expected in values {
                let mut found = false;
                for item in items {
                    if item.matches_member(expected)? {
                        found = true;
                        break;
                    }
                }
                if !found {
                    return Ok(Some(Message::rule("contains")));
                }
            }
            Ok(None)
        }
        Decoded::Set(set) => {
            for expected in values {
                let mut found = false;
                for item in &set.items {
                    if item.matches_member(expected)? {
                        found = true;
                        break;
                    }
                }
                if !found {
                    return Ok(Some(Message::rule("contains")));
                }
            }
            Ok(None)
        }
        Decoded::Map(map) => {
            for expected in values {
                let mut found = false;
                for (_, _, item) in &map.entries {
                    if item.matches_member(expected)? {
                        found = true;
                        break;
                    }
                }
                if !found {
                    return Ok(Some(Message::rule("contains")));
                }
            }
            Ok(None)
        }
        Decoded::Raw(InputValue::Array(items)) => Ok((!values
            .iter()
            .all(|expected| items.iter().any(|item| raw_strict_eq(item, expected))))
        .then(|| Message::rule("contains"))),
        Decoded::Submitted(InputValue::Array(items)) => Ok((!values
            .iter()
            .all(|expected| items.iter().any(|item| submitted_eq(item, expected))))
        .then(|| Message::rule("contains"))),
        Decoded::Submitted(InputValue::Object(map)) => Ok((!values
            .iter()
            .all(|expected| map.values().any(|item| submitted_eq(item, expected))))
        .then(|| Message::rule("contains"))),
        Decoded::Raw(InputValue::Object(map)) => Ok((!values
            .iter()
            .all(|expected| map.values().any(|item| raw_strict_eq(item, expected))))
        .then(|| Message::rule("contains"))),
        Decoded::Json(serde_json::Value::Array(items)) => {
            let items: Vec<InputValue> = items.iter().cloned().map(InputValue::from).collect();
            Ok((!values
                .iter()
                .all(|expected| items.iter().any(|item| raw_strict_eq(item, expected))))
            .then(|| Message::rule("contains")))
        }
        Decoded::Json(serde_json::Value::Object(map)) => {
            let items: Vec<InputValue> = map.values().cloned().map(InputValue::from).collect();
            Ok((!values
                .iter()
                .all(|expected| items.iter().any(|item| raw_strict_eq(item, expected))))
            .then(|| Message::rule("contains")))
        }
        _ => Ok(Some(Message::rule("contains"))),
    }
}

pub(super) fn doesnt_contain(field: &Field<'_>, values: &[InputValue]) -> crate::Result<Option<Message>> {
    let failure = || {
        Message::rule("doesnt_contain").with(
            "values",
            values.iter().map(display_value).collect::<Vec<_>>().join(", "),
        )
    };
    match field.decoded {
        Decoded::List(items) | Decoded::Tuple(items) => {
            for expected in values {
                for item in items {
                    if item.matches_member(expected)? {
                        return Ok(Some(failure()));
                    }
                }
            }
            Ok(None)
        }
        Decoded::Set(set) => {
            for expected in values {
                for item in &set.items {
                    if item.matches_member(expected)? {
                        return Ok(Some(failure()));
                    }
                }
            }
            Ok(None)
        }
        Decoded::Map(map) => {
            for expected in values {
                for (_, _, item) in &map.entries {
                    if item.matches_member(expected)? {
                        return Ok(Some(failure()));
                    }
                }
            }
            Ok(None)
        }
        Decoded::Raw(InputValue::Array(items)) => Ok(values
            .iter()
            .any(|expected| items.iter().any(|item| raw_strict_eq(item, expected)))
            .then(failure)),
        Decoded::Submitted(InputValue::Array(items)) => Ok(values
            .iter()
            .any(|expected| items.iter().any(|item| submitted_eq(item, expected)))
            .then(failure)),
        Decoded::Submitted(InputValue::Object(map)) => Ok(values
            .iter()
            .any(|expected| map.values().any(|item| submitted_eq(item, expected)))
            .then(failure)),
        Decoded::Raw(InputValue::Object(map)) => Ok(values
            .iter()
            .any(|expected| map.values().any(|item| raw_strict_eq(item, expected)))
            .then(failure)),
        Decoded::Json(serde_json::Value::Array(items)) => {
            let items: Vec<InputValue> = items.iter().cloned().map(InputValue::from).collect();
            Ok(values
                .iter()
                .any(|expected| items.iter().any(|item| raw_strict_eq(item, expected)))
                .then(failure))
        }
        Decoded::Json(serde_json::Value::Object(map)) => {
            let items: Vec<InputValue> = map.values().cloned().map(InputValue::from).collect();
            Ok(values
                .iter()
                .any(|expected| items.iter().any(|item| raw_strict_eq(item, expected)))
                .then(failure))
        }
        _ => Ok(Some(failure())),
    }
}

pub(super) fn distinct(field: &Field<'_>) -> crate::Result<Option<Message>> {
    // Without `Hash`, finding duplicates takes a comparison per pair of items, which input can
    // make arbitrarily slow...
    if let Some(type_name) = field.decoded.unhashable_type() {
        return Err(crate::error::fail(format!(
            "`distinct` can't check items of type `{type_name}`: derive `Hash` and `Eq` on its type"
        )));
    }
    Ok(match field.decoded {
        Decoded::Set(set) => {
            let submitted = raw_item_count(field.value).unwrap_or(set.len);
            (set.len < submitted).then(|| Message::rule("distinct"))
        }
        Decoded::List(items) | Decoded::Tuple(items) => {
            let mut seen = HashSet::with_capacity(items.len());
            items
                .iter()
                .any(|item| !seen.insert(item))
                .then(|| Message::rule("distinct"))
        }
        Decoded::Map(map) => {
            let mut seen = HashSet::with_capacity(map.entries.len());
            map.entries
                .iter()
                .any(|(_, _, value)| !seen.insert(value))
                .then(|| Message::rule("distinct"))
        }
        Decoded::Raw(InputValue::Array(items)) => {
            let mut seen = HashSet::with_capacity(items.len());
            items
                .iter()
                .any(|item| !seen.insert(Decoded::Raw(item)))
                .then(|| Message::rule("distinct"))
        }
        Decoded::Raw(InputValue::Object(map)) => {
            let mut seen = HashSet::with_capacity(map.len());
            map.values()
                .any(|item| !seen.insert(Decoded::Raw(item)))
                .then(|| Message::rule("distinct"))
        }
        Decoded::Submitted(InputValue::Array(items)) => {
            let mut seen = HashSet::with_capacity(items.len());
            items
                .iter()
                .any(|item| !seen.insert(Decoded::Submitted(item)))
                .then(|| Message::rule("distinct"))
        }
        Decoded::Submitted(InputValue::Object(map)) => {
            let mut seen = HashSet::with_capacity(map.len());
            map.values()
                .any(|item| !seen.insert(Decoded::Submitted(item)))
                .then(|| Message::rule("distinct"))
        }
        Decoded::Json(serde_json::Value::Array(items)) => {
            let mut seen = HashSet::with_capacity(items.len());
            items
                .iter()
                .any(|item| !seen.insert(Decoded::Json(item.clone())))
                .then(|| Message::rule("distinct"))
        }
        Decoded::Json(serde_json::Value::Object(map)) => {
            let mut seen = HashSet::with_capacity(map.len());
            map.values()
                .any(|item| !seen.insert(Decoded::Json(item.clone())))
                .then(|| Message::rule("distinct"))
        }
        _ => Some(Message::rule("array")),
    })
}

fn is_list(value: Option<&InputValue>) -> bool {
    match value {
        Some(InputValue::Array(_)) => true,
        Some(InputValue::Object(items)) => items.keys().enumerate().all(|(index, key)| *key == index.to_string()),
        _ => false,
    }
}

fn raw_item_count(value: Option<&InputValue>) -> Option<usize> {
    match value {
        Some(InputValue::Array(items)) => Some(items.len()),
        Some(InputValue::Object(items)) => Some(items.len()),
        _ => None,
    }
}

fn decoded_item_count(field: &Field<'_>) -> Option<usize> {
    match field.decoded {
        Decoded::List(items) | Decoded::Tuple(items) => Some(items.len()),
        Decoded::Set(set) => Some(set.len),
        Decoded::Map(map) => Some(map.len),
        Decoded::Raw(InputValue::Array(items)) | Decoded::Submitted(InputValue::Array(items)) => Some(items.len()),
        Decoded::Raw(InputValue::Object(items)) | Decoded::Submitted(InputValue::Object(items)) => Some(items.len()),
        Decoded::Json(serde_json::Value::Array(items)) => Some(items.len()),
        Decoded::Json(serde_json::Value::Object(items)) => Some(items.len()),
        _ => None,
    }
}

fn raw_or_decoded_item_count(field: &Field<'_>) -> Option<usize> {
    if field.value.is_some() {
        raw_item_count(field.value)
    } else {
        decoded_item_count(field)
    }
}

fn collection_keys<'a>(field: &'a Field<'a>) -> Option<Vec<Cow<'a, str>>> {
    if let Some(value) = field.value {
        return match value {
            InputValue::Array(items) => Some((0..items.len()).map(|index| Cow::Owned(index.to_string())).collect()),
            InputValue::Object(items) => Some(items.keys().map(|key| Cow::Borrowed(key.as_str())).collect()),
            _ => None,
        };
    }
    match field.decoded {
        Decoded::List(items) | Decoded::Tuple(items) => {
            Some((0..items.len()).map(|index| Cow::Owned(index.to_string())).collect())
        }
        Decoded::Set(set) => Some((0..set.len).map(|index| Cow::Owned(index.to_string())).collect()),
        Decoded::Map(map) => Some(map.entries.iter().map(|(k, _, _)| Cow::Borrowed(k.as_str())).collect()),
        _ => None,
    }
}

fn submitted_eq(item: &InputValue, expected: &InputValue) -> bool {
    Decoded::Submitted(item).matches_member(expected).unwrap_or(false)
}
