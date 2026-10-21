use serde::Serialize;
use serde_json::Value;

/// How the JSON body is compared with the expected JSON.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Match {
    /// Objects may have other keys, and lists more items after those expected.
    Contains,
    /// Nothing more or less, with lists in order.
    Exact,
    /// Nothing more or less, with lists already sorted on both sides.
    Similar,
}

/// Where `actual` first differs from `expected`, as the end of a sentence.
pub(super) fn difference(actual: &Value, expected: &Value, path: &str, matching: Match) -> Option<String> {
    let at = |key: &dyn std::fmt::Display| {
        if path.is_empty() {
            key.to_string()
        } else {
            format!("{path}.{key}")
        }
    };
    let subject = || {
        if path.is_empty() {
            "the JSON".to_owned()
        } else {
            format!("`{path}`")
        }
    };
    let exact = matching != Match::Contains;

    match (actual, expected) {
        (Value::Object(actual), Value::Object(expected)) => expected
            .iter()
            .find_map(|(key, expected)| match actual.get(key) {
                Some(actual) => difference(actual, expected, &at(key), matching),
                None => Some(format!("`{}` is missing", at(key))),
            })
            .or_else(|| {
                let extra = actual.keys().find(|key| exact && !expected.contains_key(*key))?;
                Some(format!("it has `{}` too", at(extra)))
            }),
        (Value::Array(items), Value::Array(expected)) => expected
            .iter()
            .enumerate()
            .find_map(|(index, expected)| match items.get(index) {
                Some(actual) => difference(actual, expected, &at(&index), matching),
                None => Some(format!("`{}` is missing", at(&index))),
            })
            .or_else(|| {
                (exact && items.len() > expected.len()).then(|| {
                    format!(
                        "{} has {} item{}, not {}",
                        subject(),
                        items.len(),
                        if items.len() == 1 { "" } else { "s" },
                        expected.len()
                    )
                })
            }),
        _ if actual == expected => None,
        _ => Some(format!("{} is {actual}", subject())),
    }
}

/// JSON with every list sorted, and every object's keys, so lists compare in any order.
pub(super) fn sorted(value: &Value) -> Value {
    match value {
        Value::Array(items) => {
            let mut items: Vec<Value> = items.iter().map(sorted).collect();
            items.sort_by_cached_key(Value::to_string);

            Value::Array(items)
        }
        Value::Object(object) => {
            let mut entries: Vec<(&String, &Value)> = object.iter().collect();
            entries.sort_by_key(|(key, _)| *key);

            Value::Object(
                entries
                    .into_iter()
                    .map(|(key, value)| (key.clone(), sorted(value)))
                    .collect(),
            )
        }
        _ => value.clone(),
    }
}

/// The value at dot-notation segments below `value`, each an object's key or a list's index.
pub(super) fn descend<'a, 'k>(value: &'a Value, mut segments: impl Iterator<Item = &'k str>) -> Option<&'a Value> {
    segments.try_fold(value, |value, segment| match value {
        Value::Object(object) => object.get(segment),
        Value::Array(items) => segment.parse::<usize>().ok().and_then(|index| items.get(index)),
        _ => None,
    })
}

pub(super) fn pretty(value: &impl Serialize) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}
