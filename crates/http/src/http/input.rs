use std::fmt;
use std::sync::Arc;

use http::StatusCode;
use indexmap::IndexMap;
use serde_json::{Map, Value};

use super::upload::UploadedFile;
use crate::error::Error;

/// A map of submitted request fields to their [`InputValue`]s, preserving insertion order.
pub type InputObject = IndexMap<String, InputValue>;

/// A submitted request value: a JSON or form value, or an [`UploadedFile`].
///
/// Validation rules and typed decoding read the same `InputValue` tree, so text fields and
/// uploaded files share one structure without separate path lookups.
///
/// ```
/// use laravel::validation::{Field, InputValue, RuleError, ValidationRule};
///
/// struct ValidCsv;
///
/// impl ValidationRule for ValidCsv {
///     async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
///         let Some(file) = field.value.and_then(InputValue::as_file) else {
///             return Err(field.reject("The :attribute field must be a CSV file."));
///         };
///
///         if file.client_extension() != Some("csv") {
///             return Err(field.reject("The :attribute file must have a .csv extension."));
///         }
///
///         Ok(())
///     }
/// }
/// ```
#[derive(Debug, Clone)]
pub enum InputValue {
    /// A `null` value, including an empty string converted by
    /// [`ConvertEmptyStringsToNull`](crate::http::middleware::ConvertEmptyStringsToNull).
    Null,
    /// A JSON boolean.
    Bool(bool),
    /// A JSON number.
    Number(serde_json::Number),
    /// A text value from a query parameter, form field, or JSON string.
    String(String),
    /// A file uploaded with a `multipart/form-data` request.
    File(UploadedFile),
    /// A list of submitted values, such as a JSON array or `tags[]` form fields.
    Array(Vec<InputValue>),
    /// A nested object of submitted values, such as a JSON object or `user[name]` form fields.
    Object(InputObject),
}

impl InputValue {
    /// Returns whether this value is [`InputValue::Null`].
    #[must_use]
    pub const fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// Returns whether this value is [`InputValue::Bool`].
    #[must_use]
    pub const fn is_bool(&self) -> bool {
        matches!(self, Self::Bool(_))
    }

    /// Returns whether this value is [`InputValue::Number`].
    #[must_use]
    pub const fn is_number(&self) -> bool {
        matches!(self, Self::Number(_))
    }

    /// Returns whether this value is [`InputValue::String`].
    #[must_use]
    pub const fn is_string(&self) -> bool {
        matches!(self, Self::String(_))
    }

    /// Returns whether this value is [`InputValue::File`].
    #[must_use]
    pub const fn is_file(&self) -> bool {
        matches!(self, Self::File(_))
    }

    /// Returns whether this value is [`InputValue::Array`].
    #[must_use]
    pub const fn is_array(&self) -> bool {
        matches!(self, Self::Array(_))
    }

    /// Returns whether this value is [`InputValue::Object`].
    #[must_use]
    pub const fn is_object(&self) -> bool {
        matches!(self, Self::Object(_))
    }

    /// Returns the boolean if this value is [`InputValue::Bool`].
    #[must_use]
    pub const fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    /// Returns the number if this value is [`InputValue::Number`].
    #[must_use]
    pub const fn as_number(&self) -> Option<&serde_json::Number> {
        match self {
            Self::Number(number) => Some(number),
            _ => None,
        }
    }

    /// Returns the string slice if this value is [`InputValue::String`].
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(text) => Some(text),
            _ => None,
        }
    }

    /// Returns the uploaded file if this value is [`InputValue::File`].
    #[must_use]
    pub const fn as_file(&self) -> Option<&UploadedFile> {
        match self {
            Self::File(file) => Some(file),
            _ => None,
        }
    }

    /// Returns the slice of items if this value is [`InputValue::Array`].
    #[must_use]
    pub fn as_array(&self) -> Option<&[Self]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    /// Returns the map of entries if this value is [`InputValue::Object`].
    #[must_use]
    pub const fn as_object(&self) -> Option<&InputObject> {
        match self {
            Self::Object(object) => Some(object),
            _ => None,
        }
    }

    /// Returns the entry under `key` if this value is [`InputValue::Object`].
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Self> {
        self.as_object()?.get(key)
    }

    /// Converts this value into JSON, leaving out [`InputValue::File`] entries. Returns `None` for
    /// a file or for a non-empty list or object whose entries are all files.
    pub(crate) fn to_json(&self) -> Option<Value> {
        match self {
            Self::Null => Some(Value::Null),
            Self::Bool(value) => Some(Value::Bool(*value)),
            Self::Number(number) => Some(Value::Number(number.clone())),
            Self::String(text) => Some(Value::String(text.clone())),
            Self::File(_) => None,
            Self::Array(items) => {
                if items.is_empty() {
                    return Some(Value::Array(Vec::new()));
                }
                let values: Vec<Value> = items.iter().filter_map(Self::to_json).collect();
                (!values.is_empty()).then_some(Value::Array(values))
            }
            Self::Object(object) => {
                if object.is_empty() {
                    return Some(Value::Object(Map::new()));
                }
                let values = to_json_map(object);
                (!values.is_empty()).then_some(Value::Object(values))
            }
        }
    }
}

impl PartialEq for InputValue {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Null, Self::Null) => true,
            (Self::Bool(left), Self::Bool(right)) => left == right,
            (Self::Number(left), Self::Number(right)) => left == right,
            (Self::String(left), Self::String(right)) => left == right,
            (Self::File(left), Self::File(right)) => left.same(right),
            (Self::Array(left), Self::Array(right)) => left == right,
            (Self::Object(left), Self::Object(right)) => left == right,
            _ => false,
        }
    }
}

impl From<Value> for InputValue {
    fn from(value: Value) -> Self {
        match value {
            Value::Null => Self::Null,
            Value::Bool(value) => Self::Bool(value),
            Value::Number(number) => Self::Number(number),
            Value::String(text) => Self::String(text),
            Value::Array(items) => Self::Array(items.into_iter().map(Self::from).collect()),
            Value::Object(object) => Self::Object(from_json_map(object)),
        }
    }
}

impl From<UploadedFile> for InputValue {
    fn from(file: UploadedFile) -> Self {
        Self::File(file)
    }
}

impl From<String> for InputValue {
    fn from(text: String) -> Self {
        Self::String(text)
    }
}

impl From<&str> for InputValue {
    fn from(text: &str) -> Self {
        Self::String(text.to_owned())
    }
}

impl From<bool> for InputValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

pub(crate) fn from_json_map(map: Map<String, Value>) -> InputObject {
    map.into_iter()
        .map(|(key, value)| (key, InputValue::from(value)))
        .collect()
}

pub(crate) fn to_json_map(object: &InputObject) -> Map<String, Value> {
    object
        .iter()
        .filter_map(|(key, value)| value.to_json().map(|value| (key.clone(), value)))
        .collect()
}

/// Inserts an uploaded file at its bracket-parsed `segments` into `input`. If another value or
/// upload already occupies that path or a non-container prefix of it, leaves `input` untouched and
/// records the conflicting path segments in `conflicts`.
pub(crate) fn insert_file(
    input: &mut InputObject,
    segments: &[String],
    file: UploadedFile,
    conflicts: &mut Vec<Vec<String>>,
) {
    let Some((first, rest)) = segments.split_first() else {
        return;
    };
    if first.is_empty() {
        return;
    }

    if rest.is_empty() {
        if input.contains_key(first) {
            record_conflict(conflicts, vec![first.clone()]);
            return;
        }
        input.insert(first.clone(), InputValue::File(file));
        return;
    }

    let mut resolved = vec![first.clone()];
    let mut target = input.entry(first.clone()).or_insert_with(|| {
        if rest[0].is_empty() {
            InputValue::Array(Vec::new())
        } else {
            InputValue::Object(InputObject::new())
        }
    });

    for (index, segment) in rest.iter().enumerate() {
        let is_last = index + 1 == rest.len();
        let next_is_empty = rest.get(index + 1).is_some_and(String::is_empty);
        let new_container = || {
            if next_is_empty {
                InputValue::Array(Vec::new())
            } else {
                InputValue::Object(InputObject::new())
            }
        };

        if segment.is_empty() {
            match target {
                InputValue::Array(items) => {
                    resolved.push(items.len().to_string());
                    if is_last {
                        items.push(InputValue::File(file));
                        return;
                    }
                    items.push(new_container());
                    target = items.last_mut().expect("just pushed");
                }
                InputValue::Object(map) => {
                    let key = (0usize..)
                        .map(|n| n.to_string())
                        .find(|key| !map.contains_key(key))
                        .expect("unbounded range");
                    resolved.push(key.clone());
                    if is_last {
                        map.insert(key, InputValue::File(file));
                        return;
                    }
                    target = map.entry(key).or_insert_with(new_container);
                }
                _ => {
                    record_conflict(conflicts, resolved);
                    return;
                }
            }
            continue;
        }

        let descend_index = if let InputValue::Array(items) = &*target {
            segment.parse::<usize>().ok().filter(|position| *position < items.len())
        } else {
            None
        };
        if let Some(position) = descend_index {
            resolved.push(segment.clone());
            if is_last {
                record_conflict(conflicts, resolved);
                return;
            }
            let InputValue::Array(items) = target else {
                unreachable!()
            };
            target = &mut items[position];
            continue;
        }
        if let InputValue::Array(items) = target {
            let entries = std::mem::take(items)
                .into_iter()
                .enumerate()
                .map(|(position, item)| (position.to_string(), item))
                .collect();
            *target = InputValue::Object(entries);
        }

        match target {
            InputValue::Object(map) => {
                resolved.push(segment.clone());
                if is_last {
                    if map.contains_key(segment) {
                        record_conflict(conflicts, resolved);
                        return;
                    }
                    map.insert(segment.clone(), InputValue::File(file));
                    return;
                }
                target = map.entry(segment.clone()).or_insert_with(new_container);
            }
            _ => {
                record_conflict(conflicts, resolved);
                return;
            }
        }
    }
}

fn record_conflict(conflicts: &mut Vec<Vec<String>>, path: Vec<String>) {
    if !conflicts.contains(&path) {
        conflicts.push(path);
    }
}

/// Applies a JSON-map transform to the non-file entries of `input`, keeping any uploaded files in
/// place.
pub(crate) fn transform_object(input: &mut InputObject, transform: &(dyn Fn(&mut Map<String, Value>) + Send + Sync)) {
    let mut json = to_json_map(input);
    transform(&mut json);
    sync_json_object(input, json);
}

fn sync_json_object(target: &mut InputObject, mut updated: Map<String, Value>) {
    target.retain(|key, value| match updated.remove(key) {
        Some(next) => {
            sync_json_value(value, next);
            true
        }
        None => preserve_files(value),
    });
    for (key, value) in updated {
        target.insert(key, InputValue::from(value));
    }
}

fn sync_json_value(target: &mut InputValue, updated: Value) {
    match (target, updated) {
        (InputValue::Object(object), Value::Object(updated)) => sync_json_object(object, updated),
        (InputValue::Array(items), Value::Array(updated)) => {
            let mut next = updated.into_iter();
            let mut kept = Vec::with_capacity(items.len());
            for mut item in std::mem::take(items) {
                if item.is_file() {
                    kept.push(item);
                } else if let Some(value) = next.next() {
                    sync_json_value(&mut item, value);
                    kept.push(item);
                } else if preserve_files(&mut item) {
                    kept.push(item);
                }
            }
            kept.extend(next.map(InputValue::from));
            *items = kept;
        }
        (target, updated) if !target.is_file() => *target = InputValue::from(updated),
        _ => {}
    }
}

fn preserve_files(value: &mut InputValue) -> bool {
    match value {
        InputValue::File(_) => true,
        InputValue::Array(items) => {
            items.retain_mut(preserve_files);
            !items.is_empty()
        }
        InputValue::Object(object) => {
            object.retain(|_, item| preserve_files(item));
            !object.is_empty()
        }
        _ => false,
    }
}

/// The input names that always hold passwords: `Debug` redacts them, and nothing flashes them as
/// old input.
pub(crate) const PASSWORD_FIELDS: [&str; 3] = ["password", "password_confirmation", "current_password"];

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

/// Parses a JSON body into a [`Value`] without letting a JSON object with a
/// `"$serde_json::private::Number"` key spoof a [`Value::Number`] under `arbitrary_precision`.
pub(super) fn parse_json_body(bytes: &[u8]) -> Result<Value, Error> {
    let invalid = |error: &str| crate::abort_with(StatusCode::BAD_REQUEST, format!("Invalid JSON body: {error}"));
    // Only JSON objects containing literal or unicode-escaped `$serde_json::private::Number` can spoof a number...
    let may_spoof = bytes.windows(15).any(|w| w == b"private::Number") || bytes.windows(2).any(|w| w == b"\\u");
    if !may_spoof {
        return serde_json::from_slice(bytes).map_err(|error| invalid(&error.to_string()));
    }
    let text = std::str::from_utf8(bytes).map_err(|error| invalid(&error.to_string()))?;
    parse_json_safe(text).map_err(|error| invalid(&error))
}

fn parse_json_safe(input: &str) -> std::result::Result<Value, String> {
    struct Parser<'a> {
        src: &'a str,
        pos: usize,
        depth: usize,
    }

    impl<'a> Parser<'a> {
        fn skip_ws(&mut self) {
            while let Some(b) = self.src.as_bytes().get(self.pos) {
                if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }

        fn peek(&self) -> Option<u8> {
            self.src.as_bytes().get(self.pos).copied()
        }

        fn parse_value(&mut self) -> std::result::Result<Value, String> {
            self.skip_ws();
            match self.peek() {
                Some(b'{') => self.parse_object(),
                Some(b'[') => self.parse_array(),
                Some(b'"') => self.parse_string().map(Value::String),
                Some(b't') => self.eat_literal("true", Value::Bool(true)),
                Some(b'f') => self.eat_literal("false", Value::Bool(false)),
                Some(b'n') => self.eat_literal("null", Value::Null),
                Some(b'-' | b'0'..=b'9') => self.parse_number(),
                _ => Err("expected value".to_owned()),
            }
        }

        fn eat_literal(&mut self, lit: &str, value: Value) -> std::result::Result<Value, String> {
            if self.src[self.pos..].starts_with(lit) {
                self.pos += lit.len();
                Ok(value)
            } else {
                Err(format!("expected `{lit}`"))
            }
        }

        fn parse_string(&mut self) -> std::result::Result<String, String> {
            let start = self.pos;
            self.pos += 1;
            let bytes = self.src.as_bytes();
            while let Some(&b) = bytes.get(self.pos) {
                if b == b'\\' {
                    self.pos += 2;
                } else if b == b'"' {
                    self.pos += 1;
                    return serde_json::from_str(&self.src[start..self.pos]).map_err(|e| e.to_string());
                } else {
                    self.pos += 1;
                }
            }
            Err("unterminated string".to_owned())
        }

        fn parse_number(&mut self) -> std::result::Result<Value, String> {
            let start = self.pos;
            let bytes = self.src.as_bytes();
            while let Some(&b) = bytes.get(self.pos) {
                if matches!(b, b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E') {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            let slice = &self.src[start..self.pos];
            serde_json::from_str::<serde_json::Number>(slice)
                .map(Value::Number)
                .map_err(|e| e.to_string())
        }

        fn parse_array(&mut self) -> std::result::Result<Value, String> {
            if self.depth >= 128 {
                return Err("recursion limit exceeded".to_owned());
            }
            self.depth += 1;
            self.pos += 1;
            self.skip_ws();
            let mut items = Vec::new();
            if self.peek() == Some(b']') {
                self.pos += 1;
                self.depth -= 1;
                return Ok(Value::Array(items));
            }
            loop {
                items.push(self.parse_value()?);
                self.skip_ws();
                match self.peek() {
                    Some(b',') => self.pos += 1,
                    Some(b']') => {
                        self.pos += 1;
                        self.depth -= 1;
                        return Ok(Value::Array(items));
                    }
                    _ => return Err("expected `,` or `]`".to_owned()),
                }
            }
        }

        fn parse_object(&mut self) -> std::result::Result<Value, String> {
            if self.depth >= 128 {
                return Err("recursion limit exceeded".to_owned());
            }
            self.depth += 1;
            self.pos += 1;
            self.skip_ws();
            let mut map = Map::new();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                self.depth -= 1;
                return Ok(Value::Object(map));
            }
            loop {
                self.skip_ws();
                if self.peek() != Some(b'"') {
                    return Err("expected object key string".to_owned());
                }
                let key = self.parse_string()?;
                self.skip_ws();
                if self.peek() != Some(b':') {
                    return Err("expected `:`".to_owned());
                }
                self.pos += 1;
                let value = self.parse_value()?;
                map.insert(key, value);
                self.skip_ws();
                match self.peek() {
                    Some(b',') => self.pos += 1,
                    Some(b'}') => {
                        self.pos += 1;
                        self.depth -= 1;
                        return Ok(Value::Object(map));
                    }
                    _ => return Err("expected `,` or `}`".to_owned()),
                }
            }
        }
    }

    let mut parser = Parser {
        src: input,
        pos: 0,
        depth: 0,
    };
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos != parser.src.len() {
        return Err("trailing characters".to_owned());
    }
    Ok(value)
}

fn fields(form: &[u8]) -> impl Iterator<Item = (String, String)> {
    url::form_urlencoded::parse(form).map(|(name, value)| (name.into_owned(), value.into_owned()))
}

pub fn too_many_fields(max_fields: usize) -> Error {
    crate::http::middleware::limits::post_too_large(format!(
        "the form has more than {max_fields} fields (`SERVER_MAX_INPUT_VARS`)"
    ))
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

pub(crate) fn get_input<'a>(input: &'a InputObject, path: &str) -> Option<&'a InputValue> {
    let mut segments = path.split('.');
    let value = input.get(segments.next()?)?;
    descend_input(value, segments)
}

pub(crate) fn descend_input<'a, 's>(
    mut value: &'a InputValue,
    segments: impl Iterator<Item = &'s str>,
) -> Option<&'a InputValue> {
    for segment in segments {
        value = match value {
            InputValue::Object(object) => object.get(segment)?,
            InputValue::Array(items) => items.get(segment.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }

    Some(value)
}

pub(crate) fn get_mut_segments<'a, S: AsRef<str>>(
    input: &'a mut Map<String, Value>,
    segments: &[S],
) -> Option<&'a mut Value> {
    let (first, rest) = segments.split_first()?;
    let mut value = input.get_mut(first.as_ref())?;

    for segment in rest {
        let segment = segment.as_ref();
        value = match value {
            Value::Object(object) => object.get_mut(segment)?,
            Value::Array(items) => items.get_mut(segment.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }

    Some(value)
}

/// Remove the value at a dot-notation path. A list item becomes `null`
/// instead, so the items after it keep their indexes.
pub fn forget(input: &mut Map<String, Value>, path: &str) {
    forget_segments(input, &path.split('.').collect::<Vec<_>>());
}

/// Remove the value at exact path segments, without splitting map keys on `.`. A list item becomes
/// `null` instead, so the items after it keep their indexes.
pub(crate) fn forget_segments<S: AsRef<str>>(input: &mut Map<String, Value>, segments: &[S]) {
    let Some((last, parents)) = segments.split_last() else {
        return;
    };
    let last = last.as_ref();
    if parents.is_empty() {
        input.remove(last);
        return;
    }

    match get_mut_segments(input, parents) {
        Some(Value::Object(object)) => {
            object.remove(last);
        }
        Some(Value::Array(items)) => {
            if let Some(item) = last.parse::<usize>().ok().and_then(|index| items.get_mut(index)) {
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
