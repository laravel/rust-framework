use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use indexmap::IndexMap;

use super::numeric::Decimal;
use super::presence::{parse_bool, parse_bool_str};
use super::{Definition, Schema, ValueKind, is_list_index};
use crate::http::input::{InputObject, InputValue};

/// A submitted scalar normalized to the value its typed Rust field decodes into.
#[derive(Debug, PartialEq, Eq, Hash)]
pub(super) enum CanonicalScalar {
    Decimal(Decimal),
    Bool(bool),
    Uuid(uuid::Uuid),
    Ulid(ulid::Ulid),
    Ip(IpAddr),
    SocketAddr(SocketAddr),
    Timestamp(jiff::Timestamp),
    Date(jiff::civil::Date),
    DateTime(jiff::civil::DateTime),
    Time(jiff::civil::Time),
    ZonedDateTime(jiff::ZonedDateTime),
    Path(PathBuf),
    SignedDuration(jiff::SignedDuration),
    Duration(Duration),
}

pub(super) fn parse_value(value: &InputValue, kind: ValueKind) -> Option<CanonicalScalar> {
    match kind {
        ValueKind::Raw => None,
        ValueKind::Numeric | ValueKind::F32 | ValueKind::F64 => {
            Decimal::from_value_for_kind(Some(value), kind).map(CanonicalScalar::Decimal)
        }
        ValueKind::Bool => parse_bool(value).map(CanonicalScalar::Bool),
        ValueKind::Uuid => value
            .as_str()
            .and_then(|text| uuid::Uuid::try_parse(text).ok())
            .map(CanonicalScalar::Uuid),
        ValueKind::Ulid => value
            .as_str()
            .filter(|text| super::text::ulid(text))
            .and_then(|text| ulid::Ulid::from_string(text).ok())
            .map(CanonicalScalar::Ulid),
        ValueKind::Ip => value
            .as_str()
            .and_then(|text| text.parse::<IpAddr>().ok())
            .map(CanonicalScalar::Ip),
        ValueKind::SocketAddr => value
            .as_str()
            .and_then(|text| text.parse::<SocketAddr>().ok())
            .map(CanonicalScalar::SocketAddr),
        ValueKind::Timestamp => value
            .as_str()
            .and_then(|text| text.parse::<jiff::Timestamp>().ok())
            .map(CanonicalScalar::Timestamp),
        ValueKind::Date => value
            .as_str()
            .and_then(|text| text.parse::<jiff::civil::Date>().ok())
            .map(CanonicalScalar::Date),
        ValueKind::DateTime => value
            .as_str()
            .and_then(|text| text.parse::<jiff::civil::DateTime>().ok())
            .map(CanonicalScalar::DateTime),
        ValueKind::Time => value
            .as_str()
            .and_then(|text| text.parse::<jiff::civil::Time>().ok())
            .map(CanonicalScalar::Time),
        ValueKind::ZonedDateTime => value
            .as_str()
            .and_then(|text| text.parse::<jiff::ZonedDateTime>().ok())
            .map(CanonicalScalar::ZonedDateTime),
        ValueKind::Path => value.as_str().map(|text| CanonicalScalar::Path(PathBuf::from(text))),
        ValueKind::SignedDuration => value
            .as_str()
            .and_then(|text| text.parse::<jiff::SignedDuration>().ok())
            .map(CanonicalScalar::SignedDuration),
        ValueKind::Duration => parse_duration(value).map(CanonicalScalar::Duration),
    }
}

pub(super) fn parse_str(text: &str, kind: ValueKind) -> Option<CanonicalScalar> {
    match kind {
        ValueKind::Raw | ValueKind::Duration => None,
        ValueKind::Numeric | ValueKind::F32 | ValueKind::F64 => {
            Decimal::parse_for_kind(text, kind).map(CanonicalScalar::Decimal)
        }
        ValueKind::Bool => parse_bool_str(text).map(CanonicalScalar::Bool),
        ValueKind::Uuid => uuid::Uuid::try_parse(text).ok().map(CanonicalScalar::Uuid),
        ValueKind::Ulid => super::text::ulid(text)
            .then(|| ulid::Ulid::from_string(text).ok())
            .flatten()
            .map(CanonicalScalar::Ulid),
        ValueKind::Ip => text.parse::<IpAddr>().ok().map(CanonicalScalar::Ip),
        ValueKind::SocketAddr => text.parse::<SocketAddr>().ok().map(CanonicalScalar::SocketAddr),
        ValueKind::Timestamp => text.parse::<jiff::Timestamp>().ok().map(CanonicalScalar::Timestamp),
        ValueKind::Date => text.parse::<jiff::civil::Date>().ok().map(CanonicalScalar::Date),
        ValueKind::DateTime => text
            .parse::<jiff::civil::DateTime>()
            .ok()
            .map(CanonicalScalar::DateTime),
        ValueKind::Time => text.parse::<jiff::civil::Time>().ok().map(CanonicalScalar::Time),
        ValueKind::ZonedDateTime => text
            .parse::<jiff::ZonedDateTime>()
            .ok()
            .map(CanonicalScalar::ZonedDateTime),
        ValueKind::Path => Some(CanonicalScalar::Path(PathBuf::from(text))),
        ValueKind::SignedDuration => text
            .parse::<jiff::SignedDuration>()
            .ok()
            .map(CanonicalScalar::SignedDuration),
    }
}

fn parse_duration(value: &InputValue) -> Option<Duration> {
    let InputValue::Object(map) = value else {
        return None;
    };
    if map.len() != 2 {
        return None;
    }
    let secs = parse_u64(map.get("secs")?)?;
    let nanos = parse_u32(map.get("nanos")?)?;
    secs.checked_add(u64::from(nanos / 1_000_000_000))?;
    Some(Duration::new(secs, nanos))
}

fn parse_u64(value: &InputValue) -> Option<u64> {
    match value {
        InputValue::Number(number) => number
            .as_i128()
            .and_then(|value| u64::try_from(value).ok())
            .or_else(|| number.as_u128().and_then(|value| u64::try_from(value).ok())),
        InputValue::String(text) => text.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn parse_u32(value: &InputValue) -> Option<u32> {
    match value {
        InputValue::Number(number) => number
            .as_i128()
            .and_then(|value| u32::try_from(value).ok())
            .or_else(|| number.as_u128().and_then(|value| u32::try_from(value).ok())),
        InputValue::String(text) => text.trim().parse::<u32>().ok(),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq, Hash)]
enum CanonicalKey<'a> {
    Canonical(CanonicalScalar),
    Raw(&'a str),
}

fn canonical_key(key: &str, kind: ValueKind) -> CanonicalKey<'_> {
    parse_str(key, kind).map_or(CanonicalKey::Raw(key), CanonicalKey::Canonical)
}

pub(super) fn has_colliding_keys(map: &InputObject, kind: ValueKind) -> bool {
    if kind == ValueKind::Raw {
        return false;
    }
    let mut seen = HashSet::with_capacity(map.len());
    map.keys().any(|key| !seen.insert(canonical_key(key, kind)))
}

pub(super) fn distinct_key_count(map: &InputObject, kind: ValueKind) -> usize {
    if kind == ValueKind::Raw {
        return map.len();
    }
    let mut seen = HashSet::with_capacity(map.len());
    for key in map.keys() {
        seen.insert(canonical_key(key, kind));
    }
    seen.len()
}

pub(super) fn effective_map_values(map: &InputObject, kind: ValueKind) -> Vec<&InputValue> {
    if kind == ValueKind::Raw {
        return map.values().collect();
    }
    let mut entries = IndexMap::with_capacity(map.len());
    for (key, value) in map {
        entries.insert(canonical_key(key, kind), value);
    }
    entries.into_values().collect()
}

/// The item or map-value schema inside a collection schema, peeling nullable and rule wrappers.
pub(super) fn item_schema(schema: Option<&Schema>) -> Option<&Schema> {
    let mut current = schema?;
    loop {
        match current {
            Schema::Nullable(inner) | Schema::And(_, inner) => current = inner,
            Schema::List(inner) | Schema::Set(inner) | Schema::Map(_, inner) => return Some(inner),
            Schema::Object(_) | Schema::Tuple(_) | Schema::Values(_) | Schema::Value(_) | Schema::Password => {
                return None;
            }
        }
    }
}

/// An [`InputValue`] wrapped with its typed [`ValueKind`] and [`Schema`] for hashing and equality
/// in `distinct` and set deduplication.
pub(super) struct CanonicalValue<'a> {
    value: &'a InputValue,
    kind: ValueKind,
    schema: Option<&'a Schema>,
}

impl<'a> CanonicalValue<'a> {
    pub(super) const fn new(value: &'a InputValue, kind: ValueKind, schema: Option<&'a Schema>) -> Self {
        Self { value, kind, schema }
    }
}

impl PartialEq for CanonicalValue<'_> {
    fn eq(&self, other: &Self) -> bool {
        values_equal(self.value, other.value, self.kind, other.kind, self.schema)
    }
}

impl Eq for CanonicalValue<'_> {}

impl Hash for CanonicalValue<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        hash_value(self.value, self.kind, self.schema, state);
    }
}

pub(super) fn values_equal(
    left: &InputValue,
    right: &InputValue,
    left_kind: ValueKind,
    right_kind: ValueKind,
    schema: Option<&Schema>,
) -> bool {
    if let Some(schema) = schema {
        match schema {
            Schema::Nullable(inner) => {
                return match (left.is_null(), right.is_null()) {
                    (true, true) => true,
                    (true, false) | (false, true) => false,
                    (false, false) => values_equal(left, right, left_kind, right_kind, Some(inner)),
                };
            }
            Schema::And(_, inner) => {
                return values_equal(left, right, left_kind, right_kind, Some(inner));
            }
            Schema::Value(inner_kind) => {
                let lk = if left_kind == ValueKind::Raw {
                    *inner_kind
                } else {
                    left_kind
                };
                let rk = if right_kind == ValueKind::Raw {
                    *inner_kind
                } else {
                    right_kind
                };
                return scalar_equal(left, right, lk, rk);
            }
            Schema::Object(rules) if !rules.0.is_empty() => {
                if let (InputValue::Object(left_obj), InputValue::Object(right_obj)) = (left, right) {
                    return rules.0.iter().all(|(declared_name, def)| {
                        let left_val = effective_object_field(declared_name, def, left_obj);
                        let right_val = effective_object_field(declared_name, def, right_obj);
                        match (left_val, right_val) {
                            (None, None) => true,
                            (Some(lv), Some(rv)) => {
                                let child_schema = def.comparison_schema();
                                values_equal(&lv, &rv, def.value_kind, def.value_kind, child_schema.as_ref())
                            }
                            _ => false,
                        }
                    });
                }
            }
            Schema::List(inner) => {
                if let (Some(left_items), Some(right_items)) = (ordered_list_items(left), ordered_list_items(right)) {
                    return left_items.len() == right_items.len()
                        && left_items
                            .into_iter()
                            .zip(right_items)
                            .all(|(l, r)| values_equal(l, r, ValueKind::Raw, ValueKind::Raw, Some(inner)));
                }
            }
            Schema::Set(inner) => {
                if let (Some(left_items), Some(right_items)) = (ordered_list_items(left), ordered_list_items(right)) {
                    #[expect(
                        clippy::mutable_key_type,
                        reason = "Schema's Regex pool is never read during Eq/Hash"
                    )]
                    let left_set: HashSet<_> = left_items
                        .into_iter()
                        .map(|item| CanonicalValue::new(item, ValueKind::Raw, Some(inner)))
                        .collect();
                    #[expect(
                        clippy::mutable_key_type,
                        reason = "Schema's Regex pool is never read during Eq/Hash"
                    )]
                    let right_set: HashSet<_> = right_items
                        .into_iter()
                        .map(|item| CanonicalValue::new(item, ValueKind::Raw, Some(inner)))
                        .collect();
                    return left_set == right_set;
                }
            }
            Schema::Map(key_kind, inner) => {
                if let (InputValue::Object(left_map), InputValue::Object(right_map)) = (left, right) {
                    let mut left_entries = HashMap::with_capacity(left_map.len());
                    for (key, value) in left_map {
                        left_entries.insert(canonical_key(key, *key_kind), value);
                    }
                    let mut right_entries = HashMap::with_capacity(right_map.len());
                    for (key, value) in right_map {
                        right_entries.insert(canonical_key(key, *key_kind), value);
                    }
                    return left_entries.len() == right_entries.len()
                        && left_entries.into_iter().all(|(key, lv)| {
                            right_entries
                                .get(&key)
                                .is_some_and(|rv| values_equal(lv, rv, ValueKind::Raw, ValueKind::Raw, Some(inner)))
                        });
                }
            }
            Schema::Tuple(schemas) => {
                if let (Some(left_items), Some(right_items)) = (ordered_list_items(left), ordered_list_items(right)) {
                    return left_items.len() == right_items.len()
                        && left_items
                            .into_iter()
                            .zip(right_items)
                            .enumerate()
                            .all(|(index, (l, r))| {
                                values_equal(l, r, ValueKind::Raw, ValueKind::Raw, schemas.get(index))
                            });
                }
            }
            Schema::Object(_) | Schema::Values(_) | Schema::Password => {}
        }
    }

    scalar_equal(left, right, left_kind, right_kind)
}

pub(super) fn hash_value<H: Hasher>(value: &InputValue, kind: ValueKind, schema: Option<&Schema>, state: &mut H) {
    if let Some(schema) = schema {
        match schema {
            Schema::Nullable(inner) => {
                if value.is_null() {
                    0_u8.hash(state);
                } else {
                    hash_value(value, kind, Some(inner), state);
                }
                return;
            }
            Schema::And(_, inner) => {
                hash_value(value, kind, Some(inner), state);
                return;
            }
            Schema::Value(inner_kind) => {
                let effective = if kind == ValueKind::Raw { *inner_kind } else { kind };
                hash_scalar(value, effective, state);
                return;
            }
            Schema::Object(rules) if !rules.0.is_empty() => {
                if let InputValue::Object(object) = value {
                    20_u8.hash(state);
                    for (declared_name, def) in &rules.0 {
                        match effective_object_field(declared_name, def, object) {
                            None => 0_u8.hash(state),
                            Some(submitted) => {
                                1_u8.hash(state);
                                let child_schema = def.comparison_schema();
                                hash_value(&submitted, def.value_kind, child_schema.as_ref(), state);
                            }
                        }
                    }
                    return;
                }
            }
            Schema::List(inner) => {
                if let Some(items) = ordered_list_items(value) {
                    21_u8.hash(state);
                    items.len().hash(state);
                    for item in items {
                        hash_value(item, ValueKind::Raw, Some(inner), state);
                    }
                    return;
                }
            }
            Schema::Set(inner) => {
                if let Some(items) = ordered_list_items(value) {
                    let mut hashes = BTreeSet::new();
                    for item in items {
                        let mut hasher = DefaultHasher::new();
                        hash_value(item, ValueKind::Raw, Some(inner), &mut hasher);
                        hashes.insert(hasher.finish());
                    }
                    22_u8.hash(state);
                    hashes.len().hash(state);
                    for hash in hashes {
                        hash.hash(state);
                    }
                    return;
                }
            }
            Schema::Map(key_kind, inner) => {
                if let InputValue::Object(map) = value {
                    let mut entries = IndexMap::with_capacity(map.len());
                    for (key, item) in map {
                        entries.insert(canonical_key(key, *key_kind), item);
                    }
                    let mut hashes: Vec<(u64, u64)> = entries
                        .into_iter()
                        .map(|(key, item)| {
                            let mut kh = DefaultHasher::new();
                            key.hash(&mut kh);
                            let mut vh = DefaultHasher::new();
                            hash_value(item, ValueKind::Raw, Some(inner), &mut vh);
                            (kh.finish(), vh.finish())
                        })
                        .collect();
                    hashes.sort_unstable();
                    23_u8.hash(state);
                    hashes.len().hash(state);
                    for pair in hashes {
                        pair.hash(state);
                    }
                    return;
                }
            }
            Schema::Tuple(schemas) => {
                if let Some(items) = ordered_list_items(value) {
                    24_u8.hash(state);
                    items.len().hash(state);
                    for (index, item) in items.into_iter().enumerate() {
                        hash_value(item, ValueKind::Raw, schemas.get(index), state);
                    }
                    return;
                }
            }
            Schema::Object(_) | Schema::Values(_) | Schema::Password => {}
        }
    }

    hash_scalar(value, kind, state);
}

/// Resolves a `Schema::Object` field to the value serde decodes it into: explicit values stay as
/// submitted (stripping `null` only for `Option<T>`, not `Sometimes<Option<T>>`), and absent
/// fields materialize their serde default when available.
fn effective_object_field<'a>(
    declared_name: &str,
    def: &Definition,
    object: &'a InputObject,
) -> Option<Cow<'a, InputValue>> {
    let strip_null = def.nullable && !def.sometimes;
    match def.submitted_direct(declared_name, object).map(|(_, value)| value) {
        Some(value) if strip_null && value.is_null() => None,
        Some(value) => Some(Cow::Borrowed(value)),
        None => def
            .default_value
            .and_then(|default_fn| default_fn().into_option())
            .filter(|value| !(strip_null && value.is_null()))
            .map(Cow::Owned),
    }
}

fn scalar_equal(left: &InputValue, right: &InputValue, left_kind: ValueKind, right_kind: ValueKind) -> bool {
    if left_kind != ValueKind::Raw || right_kind != ValueKind::Raw {
        let lk = if left_kind == ValueKind::Raw {
            right_kind
        } else {
            left_kind
        };
        let rk = if right_kind == ValueKind::Raw {
            left_kind
        } else {
            right_kind
        };
        return match (parse_value(left, lk), parse_value(right, rk)) {
            (Some(left), Some(right)) => left == right,
            (None, None) => same_input(left, right),
            _ => false,
        };
    }
    same_input(left, right)
}

fn hash_scalar<H: Hasher>(value: &InputValue, kind: ValueKind, state: &mut H) {
    if kind != ValueKind::Raw
        && let Some(scalar) = parse_value(value, kind)
    {
        10_u8.hash(state);
        scalar.hash(state);
        return;
    }
    hash_input(value, state);
}

pub(super) fn tuple_elements_equal(
    left: &InputValue,
    right: &InputValue,
    left_schema: Option<&Schema>,
    right_schema: Option<&Schema>,
) -> bool {
    let left_schema = left_schema.map(super::peel_wrappers);
    let right_schema = right_schema.map(super::peel_wrappers);
    match (left_schema, right_schema) {
        (Some(Schema::Value(lk)), Some(Schema::Value(rk))) => scalar_equal(left, right, *lk, *rk),
        (Some(Schema::Value(lk)), None) => scalar_equal(left, right, *lk, ValueKind::Raw),
        (None, Some(Schema::Value(rk))) => scalar_equal(left, right, ValueKind::Raw, *rk),
        (Some(ls), Some(Schema::Value(ValueKind::Raw))) => {
            values_equal(left, right, ValueKind::Raw, ValueKind::Raw, Some(ls))
        }
        (Some(Schema::Value(ValueKind::Raw)), Some(rs)) => {
            values_equal(left, right, ValueKind::Raw, ValueKind::Raw, Some(rs))
        }
        (Some(ls), _) => values_equal(left, right, ValueKind::Raw, ValueKind::Raw, Some(ls)),
        (None, rs) => values_equal(left, right, ValueKind::Raw, ValueKind::Raw, rs),
    }
}

pub(super) fn ordered_list_items(value: &InputValue) -> Option<Vec<&InputValue>> {
    match value {
        InputValue::Array(items) => Some(items.iter().collect()),
        InputValue::Object(items) if items.keys().all(|key| is_list_index(key)) => {
            let mut entries: Vec<_> = items.iter().collect();
            entries.sort_by_key(|(key, _)| key.parse::<usize>().unwrap_or(usize::MAX));
            Some(entries.into_iter().map(|(_, value)| value).collect())
        }
        _ => None,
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
            match Decimal::parse(&value.to_string()) {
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
