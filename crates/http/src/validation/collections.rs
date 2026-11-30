use std::borrow::Cow;
use std::collections::HashSet;

use super::canonical::{self, CanonicalValue};
use super::messages::{Message, display_value};
use super::{Field, Schema, ValueKind};
use crate::http::input::InputValue;

pub(super) fn min_items(field: &Field<'_>, min: usize) -> Option<Message> {
    effective_item_count(field).map_or_else(
        || Some(Message::rule("array").implied_by_type()),
        |len| (len < min).then(|| Message::rule("min_items").with("min", min.to_string())),
    )
}

pub(super) fn max_items(field: &Field<'_>, max: usize) -> Option<Message> {
    raw_item_count(field).map_or_else(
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
    if let Some(Schema::Tuple(schemas)) = field.schema.map(super::peel_wrappers) {
        return field
            .value
            .and_then(canonical::ordered_list_items)
            .is_none_or(|items| {
                !values.iter().all(|value| {
                    items.iter().enumerate().any(|(index, item)| {
                        let elem_schema = schemas.get(index);
                        let elem_kind = elem_schema.map_or(ValueKind::Raw, |schema| schema.root_kinds().0);
                        canonical::values_equal(item, value, elem_kind, elem_kind, elem_schema)
                    })
                })
            })
            .then(|| Message::rule("contains"));
    }
    let schema = canonical::item_schema(field.schema);
    collection(field)
        .is_none_or(|items| {
            !values.iter().all(|value| {
                items
                    .iter()
                    .any(|item| canonical::values_equal(item, value, field.item_kind, field.item_kind, schema))
            })
        })
        .then(|| Message::rule("contains"))
}

pub(super) fn doesnt_contain(field: &Field<'_>, values: &[InputValue]) -> Option<Message> {
    let failure = || {
        Message::rule("doesnt_contain").with(
            "values",
            values.iter().map(display_value).collect::<Vec<_>>().join(", "),
        )
    };
    if let Some(Schema::Tuple(schemas)) = field.schema.map(super::peel_wrappers) {
        return field
            .value
            .and_then(canonical::ordered_list_items)
            .is_none_or(|items| {
                values.iter().any(|value| {
                    items.iter().enumerate().any(|(index, item)| {
                        let elem_schema = schemas.get(index);
                        let elem_kind = elem_schema.map_or(ValueKind::Raw, |schema| schema.root_kinds().0);
                        canonical::values_equal(item, value, elem_kind, elem_kind, elem_schema)
                    })
                })
            })
            .then(failure);
    }
    let schema = canonical::item_schema(field.schema);
    collection(field)
        .is_none_or(|items| {
            values.iter().any(|value| {
                items
                    .iter()
                    .any(|item| canonical::values_equal(item, value, field.item_kind, field.item_kind, schema))
            })
        })
        .then(failure)
}

pub(super) fn distinct(field: &Field<'_>) -> Option<Message> {
    if let Some(Schema::Tuple(schemas)) = field.schema.map(super::peel_wrappers) {
        let Some(items) = field.value.and_then(canonical::ordered_list_items) else {
            return Some(Message::rule("array"));
        };
        let typed_len = items.len().min(schemas.len());
        for i in 0..typed_len {
            for j in (i + 1)..items.len() {
                if canonical::tuple_elements_equal(items[i], items[j], schemas.get(i), schemas.get(j)) {
                    return Some(Message::rule("distinct"));
                }
            }
        }
        if items.len() > typed_len {
            #[expect(
                clippy::mutable_key_type,
                reason = "Schema's Regex pool is never read during Eq/Hash"
            )]
            let mut seen = HashSet::with_capacity(items.len() - typed_len);
            if items[typed_len..]
                .iter()
                .any(|value| !seen.insert(CanonicalValue::new(value, ValueKind::Raw, None)))
            {
                return Some(Message::rule("distinct"));
            }
        }
        return None;
    }
    let schema = canonical::item_schema(field.schema);
    collection(field).map_or_else(
        || Some(Message::rule("array")),
        |items| {
            #[expect(
                clippy::mutable_key_type,
                reason = "Schema's Regex pool is never read during Eq/Hash"
            )]
            let mut seen = HashSet::with_capacity(items.len());
            items
                .into_iter()
                .any(|value| !seen.insert(CanonicalValue::new(value, field.item_kind, schema)))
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

/// The raw number of submitted entries in the field's list or map.
fn raw_item_count(field: &Field<'_>) -> Option<usize> {
    match field.value {
        Some(InputValue::Array(items)) => Some(items.len()),
        Some(InputValue::Object(items)) => Some(items.len()),
        _ => None,
    }
}

/// The number of distinct items the decoded collection will hold, accounting for set
/// deduplication and typed map key canonicalization.
fn effective_item_count(field: &Field<'_>) -> Option<usize> {
    if field.deduplicates {
        let items = collection(field)?;
        let schema = canonical::item_schema(field.schema);
        #[expect(
            clippy::mutable_key_type,
            reason = "Schema's Regex pool is never read during Eq/Hash"
        )]
        let mut seen = HashSet::with_capacity(items.len());
        for item in items {
            seen.insert(CanonicalValue::new(item, field.item_kind, schema));
        }
        return Some(seen.len());
    }
    match field.value {
        Some(InputValue::Array(items)) => Some(items.len()),
        Some(InputValue::Object(items)) if field.key_kind != ValueKind::Raw => {
            Some(canonical::distinct_key_count(items, field.key_kind))
        }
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

fn collection<'a>(field: &Field<'a>) -> Option<Vec<&'a InputValue>> {
    match field.value? {
        InputValue::Array(items) => Some(items.iter().collect()),
        InputValue::Object(items) if field.key_kind != ValueKind::Raw => {
            Some(canonical::effective_map_values(items, field.key_kind))
        }
        InputValue::Object(items) => Some(items.values().collect()),
        _ => None,
    }
}
