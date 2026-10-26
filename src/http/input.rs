use std::fmt;
use std::sync::Arc;

use http::StatusCode;
use serde_json::{Map, Value};

use crate::error::Error;

type Transform = Arc<dyn Fn(&mut Map<String, Value>) + Send + Sync>;

#[derive(Clone, Default)]
pub struct Transforms(Vec<Transform>);

impl Transforms {
    pub(crate) fn of(extensions: &http::Extensions) -> Option<&Self> {
        extensions.get()
    }

    pub(crate) fn push(&mut self, transform: Transform) {
        self.0.push(transform);
    }

    pub(crate) fn apply(&self, input: &mut Map<String, Value>) {
        for transform in &self.0 {
            transform(input);
        }
    }
}

impl fmt::Debug for Transforms {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Transforms").field(&self.0.len()).finish()
    }
}

pub fn each_string(input: &mut Map<String, Value>, visit: &impl Fn(&str, &mut Value)) {
    for (key, value) in input.iter_mut() {
        walk(value, key, visit);
    }
}

fn walk(value: &mut Value, path: &str, visit: &impl Fn(&str, &mut Value)) {
    match value {
        Value::String(_) => visit(path, value),
        Value::Array(items) => {
            for (index, item) in items.iter_mut().enumerate() {
                walk(item, &format!("{path}.{index}"), visit);
            }
        }
        Value::Object(object) => {
            for (key, item) in object.iter_mut() {
                walk(item, &format!("{path}.{key}"), visit);
            }
        }
        _ => {}
    }
}

pub fn parse_form(query: &str) -> Map<String, Value> {
    parse_pairs(fields(query.as_bytes()))
}

/// Parse an `application/x-www-form-urlencoded` body of at most
/// `max_fields` fields, since a field takes far more memory than the few
/// bytes it may be sent in.
pub fn parse_form_body(body: &[u8], max_fields: usize) -> Result<Map<String, Value>, Error> {
    let pairs: Vec<(String, String)> = fields(body).take(max_fields.saturating_add(1)).collect();

    if pairs.len() > max_fields {
        return Err(too_many_fields(max_fields));
    }

    Ok(parse_pairs(pairs))
}

fn fields(form: &[u8]) -> impl Iterator<Item = (String, String)> {
    url::form_urlencoded::parse(form).map(|(name, value)| (name.into_owned(), value.into_owned()))
}

pub fn too_many_fields(max_fields: usize) -> Error {
    Error::msg(
        StatusCode::PAYLOAD_TOO_LARGE,
        format!("The form has more than {max_fields} fields (`SERVER_MAX_INPUT_VARS`)."),
    )
}

pub fn parse_pairs(pairs: impl IntoIterator<Item = (String, String)>) -> Map<String, Value> {
    let mut input = Value::Object(Map::new());

    for (key, value) in pairs {
        let Some(segments) = key_segments(&key) else { continue };
        let mut segments = segments.into_iter();
        let Some(first) = segments.next().filter(|first| !first.is_empty()) else {
            continue;
        };
        insert(&mut input, first, segments, value);
    }

    let Value::Object(map) = input else {
        unreachable!("nonempty field names keep the form root an object");
    };

    map
}

/// The deepest bracket nesting a key may have. `insert` recurses once per level, so without
/// a limit a long enough key would overflow the stack and abort the process.
const MAX_NESTING: usize = 64;

pub fn key_segments(key: &str) -> Option<Vec<String>> {
    let Some(bracket) = key.find('[') else {
        return Some(vec![key.to_owned()]);
    };

    let mut segments = vec![key[..bracket].to_owned()];
    let mut rest = &key[bracket..];

    while let Some(stripped) = rest.strip_prefix('[') {
        let Some(end) = stripped.find(']') else { break };
        if segments.len() > MAX_NESTING {
            return None;
        }
        segments.push(stripped[..end].to_owned());
        rest = &stripped[end + 1..];
    }

    Some(segments)
}

fn insert(target: &mut Value, segment: String, mut rest: impl Iterator<Item = String>, value: String) {
    let next = rest.next();

    if segment.is_empty() {
        if !target.is_array() {
            *target = Value::Array(Vec::new());
        }
        let Value::Array(items) = target else { unreachable!() };

        match next {
            None => items.push(Value::String(value)),
            Some(next) => {
                let mut item = Value::Object(Map::new());
                insert(&mut item, next, rest, value);
                items.push(item);
            }
        }
        return;
    }

    if !target.is_object() {
        *target = Value::Object(Map::new());
    }
    let Value::Object(map) = target else { unreachable!() };

    match next {
        None => {
            map.insert(segment, Value::String(value));
        }
        Some(next) => {
            let child = map.entry(segment).or_insert(Value::Null);
            insert(child, next, rest, value);
        }
    }
}

pub fn get<'a>(input: &'a Map<String, Value>, path: &str) -> Option<&'a Value> {
    let mut segments = path.split('.');
    let mut value = input.get(segments.next()?)?;

    for segment in segments {
        value = match value {
            Value::Object(object) => object.get(segment)?,
            Value::Array(items) => items.get(segment.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }

    Some(value)
}

/// Remove the value at a dot-notation path. A list item becomes `null`
/// instead, so the items after it keep their indexes.
pub fn forget(input: &mut Map<String, Value>, path: &str) {
    let Some((parent, key)) = path.rsplit_once('.') else {
        input.remove(path);
        return;
    };

    let mut segments = parent.split('.');
    let Some(mut value) = segments.next().and_then(|first| input.get_mut(first)) else {
        return;
    };

    for segment in segments {
        let child = match value {
            Value::Object(object) => object.get_mut(segment),
            Value::Array(items) => segment.parse::<usize>().ok().and_then(|index| items.get_mut(index)),
            _ => None,
        };
        let Some(child) = child else {
            return;
        };
        value = child;
    }

    match value {
        Value::Object(object) => {
            object.remove(key);
        }
        Value::Array(items) => {
            if let Some(item) = key.parse::<usize>().ok().and_then(|index| items.get_mut(index)) {
                *item = Value::Null;
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parses_flat_and_bracketed_keys() {
        let input = parse_form("name=Taylor&tags[]=a&tags[]=b&user[address][city]=Little+Rock&empty=");

        assert_eq!(
            Value::Object(input),
            json!({
                "name": "Taylor",
                "tags": ["a", "b"],
                "user": { "address": { "city": "Little Rock" } },
                "empty": "",
            })
        );
    }

    #[test]
    fn fields_without_a_name_are_dropped() {
        let input = parse_form("name=Taylor&=x&[role]=admin&[]=y");

        assert_eq!(Value::Object(input), json!({ "name": "Taylor" }));
    }

    #[test]
    fn keys_nested_too_deeply_are_dropped() {
        let allowed = format!("ok{}=1", "[a]".repeat(MAX_NESTING));
        let too_deep = format!("deep{}=1", "[a]".repeat(MAX_NESTING + 1));
        let input = parse_form(&format!("{allowed}&{too_deep}&name=Taylor"));

        assert!(input.contains_key("ok"));
        assert!(!input.contains_key("deep"));
        assert_eq!(input.get("name"), Some(&json!("Taylor")));
    }

    #[test]
    fn a_very_deep_key_does_not_overflow_the_stack() {
        let query = format!("a{}=1", "[b]".repeat(20_000));
        let input = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || parse_form(&query))
            .expect("the thread spawns")
            .join()
            .expect("parsing doesn't panic");

        assert!(input.is_empty());
    }

    fn user() -> Map<String, Value> {
        let Value::Object(input) = json!({ "user": { "roles": ["admin"] } }) else {
            unreachable!("the input is an object")
        };
        input
    }

    #[test]
    fn looks_up_dot_paths_through_objects_and_arrays() {
        assert_eq!(get(&user(), "user.roles.0"), Some(&json!("admin")));
    }

    #[test]
    fn missing_dot_paths_are_none() {
        assert_eq!(get(&user(), "user.missing"), None);
    }

    #[test]
    fn forgets_dot_paths_through_arrays_and_keeps_list_indexes() {
        let Value::Object(mut input) = json!({ "cards": [{ "cvc": "123", "name": "a" }, { "cvc": "456" }] }) else {
            unreachable!("the input is an object")
        };

        forget(&mut input, "cards.1.cvc");
        forget(&mut input, "cards.0");
        forget(&mut input, "cards.0.name");
        forget(&mut input, "cards.5.cvc");

        assert_eq!(Value::Object(input), json!({ "cards": [null, {}] }));
    }
}
