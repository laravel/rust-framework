use std::cell::{Cell, RefCell};
use std::fmt;

use indexmap::IndexMap;
use serde::de::{self, DeserializeOwned, DeserializeSeed, Visitor};
use serde_json::Value;

use super::messages::Message;
use super::{InvalidInput, Sometimes};
use crate::http::input::{InputObject, InputValue};

const MAX_READINGS: usize = 256;

/// The most values read, over every reading. Each reading reads the input
/// again, so a large input missing many fields would otherwise be read
/// hundreds of times. Past this limit, the fields found so far are reported. An
/// input of up to 1,024 values is never cut short.
const MAX_VALUES_READ: usize = MAX_READINGS * 1024;

/// The text a placeholder offers in place of a value that failed, one per reading. Serde reports
/// only a struct's first missing field, so a placeholder must decode for the fields after it to be
/// read. The empty text suits most types, and the rest are zero values of common types that parse
/// text: numbers and decimals, dates, timestamps, times, UUIDs, ULIDs, IP addresses, and spans. The
/// field's own error is already recorded, so a placeholder never makes input valid...
const PLACEHOLDER_TEXT: [&str; 11] = [
    "",
    "0",
    "1970-01-01",
    "1970-01-01T00:00:00Z",
    "00:00:00",
    "1970-01-01T00:00:00",
    "00000000-0000-0000-0000-000000000000",
    "00000000000000000000000000",
    "0.0.0.0",
    "::",
    "PT0S",
];

pub fn deserialize_input<T: DeserializeOwned>(input: &InputObject) -> Result<T, InvalidInput> {
    read(Slot::Object(input), &default_message).0
}

pub fn deserialize_input_passwords<T: DeserializeOwned>(
    input: &InputObject,
) -> (Result<T, InvalidInput>, Vec<Vec<String>>) {
    read(Slot::Object(input), &default_message)
}

pub fn deserialize<T: DeserializeOwned>(value: &InputValue) -> Result<T, InvalidInput> {
    read(Slot::Value(value), &default_message).0
}

pub fn deserialize_passwords<T: DeserializeOwned>(value: &InputValue) -> (Result<T, InvalidInput>, Vec<Vec<String>>) {
    read(Slot::Value(value), &default_message)
}

pub fn deserialize_value<T: DeserializeOwned>(value: &InputValue) -> Result<T, Message> {
    let first = RefCell::new(None);
    let format = |path: &[String], message: &Message| {
        if first.borrow().is_none() {
            *first.borrow_mut() = Some(message.clone());
        }
        default_message(path, message)
    };
    read(Slot::Value(value), &format)
        .0
        .map_err(|_| first.into_inner().unwrap_or_else(|| Message::rule("invalid")))
}

pub fn deserialize_input_with<T: DeserializeOwned>(
    input: &InputObject,
    format: &dyn Fn(&[String], &Message) -> String,
) -> Result<T, InvalidInput> {
    read(Slot::Object(input), format).0
}

pub fn deserialize_input_with_passwords<T: DeserializeOwned>(
    input: &InputObject,
    format: &dyn Fn(&[String], &Message) -> String,
) -> (Result<T, InvalidInput>, Vec<Vec<String>>) {
    read(Slot::Object(input), format)
}

fn default_message(path: &[String], message: &Message) -> String {
    message.default_message(&key(path))
}

fn is_wrapped_target<T>(target: &str) -> bool {
    fn peel_prefix<'a>(name: &'a str, wrapper_example: &str) -> Option<&'a str> {
        let open = wrapper_example.find('<')?;
        let prefix = &wrapper_example[..=open];
        let inner = name.strip_prefix(prefix)?.strip_suffix('>')?;
        if let Some((_, rest)) = inner.split_once(',')
            && inner.trim_start().starts_with('\'')
        {
            return Some(rest.trim());
        }
        Some(inner.trim())
    }

    let mut name = std::any::type_name::<T>();
    loop {
        if name == target {
            return true;
        }
        if let Some(inner) = peel_prefix(name, std::any::type_name::<std::marker::PhantomData<()>>())
            .or_else(|| peel_prefix(name, std::any::type_name::<Option<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<Box<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<std::sync::Arc<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<std::rc::Rc<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<Cell<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<RefCell<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<std::sync::Mutex<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<std::sync::RwLock<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<std::borrow::Cow<'static, ()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<Sometimes<()>>()))
        {
            name = inner;
            continue;
        }
        return false;
    }
}

fn is_ulid_target<T>() -> bool {
    is_wrapped_target::<T>(std::any::type_name::<ulid::Ulid>())
}

fn is_decimal_target<T>() -> bool {
    is_wrapped_target::<T>(std::any::type_name::<crate::numeric::Decimal>())
}

fn is_decimal_output<T>() -> bool {
    std::any::type_name::<T>() == std::any::type_name::<crate::numeric::Decimal>()
}

fn check_ulid_slot(slot: Slot<'_>) -> Result<(), Failure> {
    if let Slot::Value(InputValue::String(text)) = slot
        && !super::text::ulid(text)
    {
        return Err(Failure::new(Kind::Invalid));
    }
    Ok(())
}

fn check_decimal_slot(slot: Slot<'_>) -> Result<(), Failure> {
    if let Slot::Value(InputValue::String(text)) = slot
        && text.contains('_')
    {
        return Err(Failure::new(Kind::Invalid));
    }
    Ok(())
}

fn read<T: DeserializeOwned>(
    slot: Slot<'_>,
    format: &dyn Fn(&[String], &Message) -> String,
) -> (Result<T, InvalidInput>, Vec<Vec<String>>) {
    let mut value = None;
    let (result, passwords) = read_with(slot, format, &mut |input| {
        if is_ulid_target::<T>() {
            check_ulid_slot(input.slot)?;
        }
        if is_decimal_target::<T>() {
            check_decimal_slot(input.slot)?;
        }
        value = Some(T::deserialize(input)?);
        Ok(())
    });

    let result =
        result.map(|()| value.unwrap_or_else(|| unreachable!("a reading that succeeds deserialized the value")));
    (result, passwords)
}

/// Read the input with `deserialize` until a reading succeeds or a failure can't be worked around.
/// It names no type to read, so it compiles once for every type.
fn read_with<'a>(
    slot: Slot<'a>,
    format: &dyn Fn(&[String], &Message) -> String,
    deserialize: &mut dyn for<'s> FnMut(Input<'a, 's>) -> Result<(), Failure>,
) -> (Result<(), InvalidInput>, Vec<Vec<String>>) {
    let mut failed: IndexMap<Vec<String>, Failed> = IndexMap::new();
    let mut password_paths: Vec<Vec<String>> = Vec::new();
    let values_read = Cell::new(0);

    loop {
        let state = State {
            errors: RefCell::new(InvalidInput::new()),
            served: RefCell::new(None),
            password_paths: RefCell::new(Vec::new()),
            failed: &failed,
            format,
            values_read: &values_read,
        };
        let input = Input {
            slot,
            path: Vec::new(),
            input_path: Vec::new(),
            mismatched_ancestor: None,
            state: &state,
        };

        let (reading, report) = crate::hash::track_password_decoding(|| deserialize(input));
        for path in state
            .password_paths
            .into_inner()
            .into_iter()
            .chain(report.buffered_paths.iter().cloned())
        {
            if !path.is_empty() && !password_paths.contains(&path) {
                password_paths.push(path);
            }
        }
        if !report.buffered_root_values.is_empty() {
            collect_matching_string_paths(slot, &report.buffered_root_values, &mut password_paths);
        }

        let failure = match reading {
            Ok(()) => {
                let errors = state.errors.into_inner();
                let result = if errors.is_empty() { Ok(()) } else { Err(errors) };
                return (result, password_paths);
            }
            Err(mut failure) => {
                if matches!(failure.kind, Kind::UntaggedMismatch) {
                    let failure_path = failure.path.as_deref().unwrap_or(&[]);
                    if report
                        .buffered_too_long
                        .iter()
                        .any(|path| path.as_slice() == failure_path || path.starts_with(failure_path))
                    {
                        failure.kind = Kind::PasswordTooLong;
                    }
                }
                failure
            }
        };

        let served = state.served.into_inner();
        let mut errors = state.errors.into_inner();
        let (path, message) = failure.resolve();
        let under_skipped = failed
            .iter()
            .any(|(failed, entry)| entry.skip && path.starts_with(failed));
        let can_read_again =
            !path.is_empty() && !under_skipped && failed.len() < MAX_READINGS && values_read.get() < MAX_VALUES_READ;

        match failed.get_mut(&path) {
            None if can_read_again => {
                failed.insert(
                    path,
                    Failed {
                        message,
                        attempt: 0,
                        skip: false,
                    },
                );
            }
            Some(entry) if !entry.skip => {
                let alternatives = served
                    .filter(|(at, _)| *at == path)
                    .map_or(1, |(_, alternatives)| alternatives);
                if entry.attempt + 1 < alternatives && values_read.get() < MAX_VALUES_READ {
                    entry.attempt += 1;
                } else {
                    entry.skip = true;
                }
            }
            entry => {
                let message = entry.map_or(message, |entry| entry.message.clone());
                let reported = (0..=path.len()).any(|len| errors.errors().contains_key(&key(&path[..len])));
                if !reported && !errors.is_full() {
                    errors.add(key(&path), format(&path, &message));
                }
                return (Err(errors), password_paths);
            }
        }
    }
}

fn collect_matching_string_paths(slot: Slot<'_>, secrets: &[String], out: &mut Vec<Vec<String>>) {
    fn walk_value(value: &InputValue, secrets: &[String], segments: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
        match value {
            InputValue::String(text) => {
                if !segments.is_empty() && secrets.iter().any(|secret| secret == text) && !out.contains(segments) {
                    out.push(segments.clone());
                }
            }
            InputValue::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    segments.push(index.to_string());
                    walk_value(item, secrets, segments, out);
                    segments.pop();
                }
            }
            InputValue::Object(map) => walk_object(map, secrets, segments, out),
            InputValue::Null | InputValue::Bool(_) | InputValue::Number(_) | InputValue::File(_) => {}
        }
    }

    fn walk_object(map: &InputObject, secrets: &[String], segments: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
        for (key, value) in map {
            segments.push(key.clone());
            walk_value(value, secrets, segments, out);
            segments.pop();
        }
    }

    let mut segments = Vec::new();
    match slot {
        Slot::Object(map) => walk_object(map, secrets, &mut segments, out),
        Slot::Value(value) => walk_value(value, secrets, &mut segments, out),
        Slot::Placeholder(_) => {}
    }
}

struct Failed {
    message: Message,
    /// Which placeholder the next reading offers in place of the value...
    attempt: usize,
    /// Whether the next reading leaves the value out, once no placeholder decodes...
    skip: bool,
}

struct State<'f> {
    errors: RefCell<InvalidInput>,
    /// The last placeholder a type read, by its path, and how many values it can offer...
    served: RefCell<Option<(Vec<String>, usize)>>,
    /// Input-tree paths where `Password` was deserialized during this reading...
    password_paths: RefCell<Vec<Vec<String>>>,
    failed: &'f IndexMap<Vec<String>, Failed>,
    format: &'f dyn Fn(&[String], &Message) -> String,
    values_read: &'f Cell<usize>,
}

impl State<'_> {
    fn record(&self, path: &[String], message: &Message) {
        if self.errors.borrow().is_full() {
            return;
        }
        let message = (self.format)(path, message);
        self.errors.borrow_mut().add(key(path), message);
    }

    fn record_password(&self, path: &[String]) {
        if path.is_empty() {
            return;
        }
        let mut paths = self.password_paths.borrow_mut();
        if !paths.iter().any(|existing| existing == path) {
            paths.push(path.to_vec());
        }
    }

    fn failed(&self, path: &[String]) -> Option<&Failed> {
        self.failed.get(path)
    }
}

fn key(path: &[String]) -> String {
    if path.is_empty() {
        "input".to_owned()
    } else {
        path.join(".")
    }
}

#[derive(Clone, Copy)]
enum Slot<'a> {
    Value(&'a InputValue),
    Object(&'a InputObject),
    /// A stand-in for a value that failed, with its attempt: the index into [`PLACEHOLDER_TEXT`]...
    Placeholder(usize),
}

struct Input<'a, 's> {
    slot: Slot<'a>,
    path: Vec<String>,
    /// Exact segment path inside the raw input tree (includes externally tagged enum variant keys)...
    input_path: Vec<String>,
    /// Prefix length of `input_path` whose shape mismatched and fell back to placeholders...
    mismatched_ancestor: Option<usize>,
    state: &'s State<'s>,
}

impl<'a> Input<'a, '_> {
    fn child(&self, segment: impl Into<String>, slot: Slot<'a>) -> Self {
        self.state.values_read.set(self.state.values_read.get() + 1);

        let segment = segment.into();
        let mut path = self.path.clone();
        path.push(segment.clone());
        let mut input_path = self.input_path.clone();
        input_path.push(segment);
        Input {
            slot,
            path,
            input_path,
            mismatched_ancestor: self.mismatched_ancestor,
            state: self.state,
        }
    }

    fn mismatch(&self, message: Message) {
        let message = match self.slot {
            Slot::Value(InputValue::Null) => Message::rule("required"),
            _ => message,
        };
        self.state.record(&self.path, &message);
    }

    fn placeholder(self) -> Self {
        let mismatched_ancestor = self
            .mismatched_ancestor
            .or_else(|| (!matches!(self.slot, Slot::Placeholder(_))).then_some(self.input_path.len()));
        Input {
            slot: Slot::Placeholder(0),
            mismatched_ancestor,
            ..self
        }
    }

    /// Record that this placeholder offers the type one of `alternatives` values...
    fn serve(&self, alternatives: usize) {
        *self.state.served.borrow_mut() = Some((self.path.clone(), alternatives));
    }

    fn at<T>(&self, result: Result<T, Failure>) -> Result<T, Failure> {
        result.map_err(|failure| failure.at(&self.path))
    }
}

macro_rules! integer {
    ($($method:ident => $kind:ty, $visit:ident;)*) => {
        $(
            fn $method<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
                let read = match self.slot {
                    Slot::Placeholder(attempt) => {
                        self.serve(2);
                        Some(Ok(if attempt == 0 { 0 } else { 1 }))
                    }
                    Slot::Value(InputValue::Number(number)) => {
                        number.as_i128()
                            .map(|number| <$kind>::try_from(number).map_err(|_| ()))
                            .or_else(|| number.as_u128().map(|number| <$kind>::try_from(number).map_err(|_| ())))
                    }
                    Slot::Value(InputValue::String(text)) => match text.trim().parse::<$kind>() {
                        Ok(value) => Some(Ok(value)),
                        Err(error) if matches!(
                            error.kind(),
                            std::num::IntErrorKind::PosOverflow | std::num::IntErrorKind::NegOverflow
                        ) => Some(Err(())),
                        Err(_) => None,
                    }
                    Slot::Value(_) | Slot::Object(_) => None,
                };

                let value = match read {
                    Some(Ok(value)) => value,
                    Some(Err(_)) => {
                        self.mismatch(
                            Message::rule("between")
                                .with("min", <$kind>::MIN.to_string())
                                .with("max", <$kind>::MAX.to_string())
                                .implied_by_type(),
                        );
                        0
                    }
                    None => {
                        self.mismatch(Message::rule("integer").implied_by_type());
                        0
                    }
                };
                self.at(visitor.$visit(value))
            }
        )*
    };
}

macro_rules! float {
    ($($method:ident => $kind:ty, $visit:ident;)*) => {
        $(
            fn $method<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
                let read = match self.slot {
                    Slot::Placeholder(_) => Some(0.0),
                    Slot::Value(InputValue::Number(number)) => number.as_f64(),
                    Slot::Value(InputValue::String(text)) => text.trim().parse::<f64>().ok().filter(|number| number.is_finite()),
                    Slot::Value(_) | Slot::Object(_) => None,
                };

                let value = read.unwrap_or_else(|| {
                    self.mismatch(Message::rule("numeric").implied_by_type());
                    0.0
                });
                #[allow(clippy::cast_possible_truncation, trivial_numeric_casts, reason = "an `f32` asked for one")]
                let value = value as $kind;
                let value = if value.is_finite() {
                    value
                } else {
                    self.mismatch(Message::rule("finite").implied_by_type());
                    0.0
                };
                self.at(visitor.$visit(value))
            }
        )*
    };
}

impl<'a> de::Deserializer<'a> for Input<'a, '_> {
    type Error = Failure;

    fn deserialize_any<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        let value = match self.slot {
            Slot::Value(value) => value,
            Slot::Object(map) => return self.at(visitor.visit_map(Fields::new(&self, map, &[]))),
            Slot::Placeholder(_) => return self.at(visitor.visit_unit()),
        };

        let result = match value {
            InputValue::Null => visitor.visit_unit(),
            InputValue::Bool(value) => visitor.visit_bool(*value),
            InputValue::Number(number) => {
                // Decimal's deserialize_any has no exact-number hint, so keep its text out of the float visitor...
                let output = std::any::type_name::<V::Value>();
                if output == std::any::type_name::<crate::numeric::Decimal>() {
                    visitor.visit_str(number.as_str())
                } else if output == std::any::type_name::<Value>()
                    || output == std::any::type_name::<serde_json::Number>()
                {
                    de::Deserializer::deserialize_any(number, visitor).map_err(de::Error::custom)
                } else if let Some(value) = number.as_u64() {
                    visitor.visit_u64(value)
                } else if let Some(value) = number.as_i64() {
                    visitor.visit_i64(value)
                } else if let Some(value) = number.as_f64().filter(|value| value.is_finite()) {
                    // Untagged enums buffer ordinary numeric tokens, not serde_json's private number map...
                    visitor.visit_f64(value)
                } else {
                    Err(de::Error::custom("JSON number exceeds the finite numeric range"))
                }
            }
            InputValue::File(_) => {
                self.mismatch(Message::rule("invalid"));
                visitor.visit_borrowed_str("")
            }
            InputValue::String(text) => {
                if is_decimal_output::<V::Value>() && text.contains('_') {
                    Err(Failure::new(Kind::Invalid))
                } else {
                    visitor.visit_borrowed_str(text)
                }
            }
            InputValue::Array(items) => {
                let items = items.iter().enumerate().map(|(index, item)| (index.to_string(), item));
                return self.at(visitor.visit_seq(Items::new(&self, items)));
            }
            InputValue::Object(map) => return self.at(visitor.visit_map(Fields::new(&self, map, &[]))),
        };
        self.at(result)
    }

    fn deserialize_bool<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        let read = match self.slot {
            Slot::Placeholder(_) => Some(false),
            Slot::Value(value) => super::presence::parse_bool(value),
            Slot::Object(_) => None,
        };

        let value = read.unwrap_or_else(|| {
            self.mismatch(Message::rule("boolean").implied_by_type());
            false
        });
        self.at(visitor.visit_bool(value))
    }

    integer! {
        deserialize_i8 => i8, visit_i8;
        deserialize_i16 => i16, visit_i16;
        deserialize_i32 => i32, visit_i32;
        deserialize_i64 => i64, visit_i64;
        deserialize_i128 => i128, visit_i128;
        deserialize_u8 => u8, visit_u8;
        deserialize_u16 => u16, visit_u16;
        deserialize_u32 => u32, visit_u32;
        deserialize_u64 => u64, visit_u64;
        deserialize_u128 => u128, visit_u128;
    }

    float! {
        deserialize_f32 => f32, visit_f32;
        deserialize_f64 => f64, visit_f64;
    }

    fn deserialize_char<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        let mut chars = match self.slot {
            Slot::Value(InputValue::String(text)) => Some(text.chars()),
            _ => None,
        };
        let read = match chars.as_mut().map(|chars| (chars.next(), chars.next())) {
            Some((Some(char), None)) => Some(char),
            _ if matches!(self.slot, Slot::Placeholder(_)) => Some(' '),
            _ => None,
        };

        let value = read.unwrap_or_else(|| {
            self.mismatch(Message::rule("character").implied_by_type());
            ' '
        });
        self.at(visitor.visit_char(value))
    }

    fn deserialize_str<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Value(InputValue::String(text)) => {
                if is_decimal_output::<V::Value>() && text.contains('_') {
                    return Err(Failure::new(Kind::Invalid).at(&self.path));
                }
                self.at(visitor.visit_borrowed_str(text))
            }
            Slot::Placeholder(attempt) => {
                self.serve(PLACEHOLDER_TEXT.len());
                self.at(visitor.visit_borrowed_str(PLACEHOLDER_TEXT[attempt.min(PLACEHOLDER_TEXT.len() - 1)]))
            }
            Slot::Value(_) | Slot::Object(_) => {
                self.mismatch(Message::rule("string").implied_by_type());
                self.at(visitor.visit_borrowed_str(""))
            }
        }
    }

    fn deserialize_string<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_str(visitor)
    }

    fn deserialize_bytes<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Value(InputValue::String(text)) => self.at(visitor.visit_borrowed_bytes(text.as_bytes())),
            _ => self.deserialize_seq(visitor),
        }
    }

    fn deserialize_byte_buf<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_bytes(visitor)
    }

    fn deserialize_option<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        if is_ulid_target::<V::Value>() {
            check_ulid_slot(self.slot).map_err(|failure| failure.at(&self.path))?;
        }
        if is_decimal_target::<V::Value>() {
            check_decimal_slot(self.slot).map_err(|failure| failure.at(&self.path))?;
        }
        match self.slot {
            Slot::Value(InputValue::Null) | Slot::Placeholder(_) => self.at(visitor.visit_none()),
            Slot::Value(_) | Slot::Object(_) => visitor.visit_some(self),
        }
    }

    fn deserialize_unit<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        if !matches!(self.slot, Slot::Value(InputValue::Null) | Slot::Placeholder(_)) {
            self.mismatch(Message::rule("invalid"));
        }
        self.at(visitor.visit_unit())
    }

    fn deserialize_unit_struct<V: Visitor<'a>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'a>>(self, name: &'static str, visitor: V) -> Result<V::Value, Failure> {
        if name == crate::http::upload::UPLOADED_FILE_NEWTYPE {
            return match self.slot {
                Slot::Value(InputValue::File(file)) => self
                    .at(crate::http::upload::with_decoding_file(file.clone(), || {
                        visitor.visit_unit()
                    })),
                _ => Err(Failure::new(Kind::Invalid).at(&self.path)),
            };
        }
        if name == crate::hash::PASSWORD_NEWTYPE {
            if let Some(ancestor) = self.mismatched_ancestor {
                self.state.record_password(&self.input_path[..ancestor]);
            } else if !matches!(self.slot, Slot::Placeholder(_)) {
                self.state.record_password(&self.input_path);
            }
            if let Slot::Value(InputValue::String(text)) = self.slot
                && text.len() > crate::hash::MAX_PASSWORD_BYTES
            {
                self.mismatch(Message::rule("max_bytes").with("max", crate::hash::MAX_PASSWORD_BYTES.to_string()));
            }
            return crate::hash::with_direct_password_decoding(|| visitor.visit_newtype_struct(self));
        }
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Value(InputValue::Array(items)) => {
                let items = items.iter().enumerate().map(|(index, item)| (index.to_string(), item));
                self.at(visitor.visit_seq(Items::new(&self, items)))
            }
            Slot::Value(InputValue::Object(map)) | Slot::Object(map)
                if map.keys().all(|key| super::is_list_index(key)) =>
            {
                // Form fields may number entries in any order, so a list follows their indices...
                let mut items: Vec<_> = map.iter().collect();
                items.sort_by_key(|(key, _)| key.parse::<usize>().unwrap_or(usize::MAX));
                let items = items.into_iter().map(|(key, item)| (key.clone(), item));
                self.at(visitor.visit_seq(Items::new(&self, items)))
            }
            Slot::Placeholder(_) => self.at(visitor.visit_seq(Items::new(&self, std::iter::empty()))),
            Slot::Value(_) | Slot::Object(_) => {
                self.mismatch(Message::rule("array").implied_by_type());
                let placeholder = self.placeholder();
                placeholder.at(visitor.visit_seq(Items::new(&placeholder, std::iter::empty())))
            }
        }
    }

    fn deserialize_tuple<V: Visitor<'a>>(self, len: usize, visitor: V) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Placeholder(_) => self.at(visitor.visit_seq(Placeholders::new(&self, len))),
            Slot::Value(InputValue::Array(items)) => {
                if items.len() > len {
                    self.mismatch(Message::rule("invalid"));
                }
                let items = items.iter().enumerate().map(|(index, item)| (index.to_string(), item));
                self.at(visitor.visit_seq(Items::new(&self, items)))
            }
            Slot::Value(InputValue::Object(map)) | Slot::Object(map)
                if map.keys().all(|key| super::is_list_index(key)) =>
            {
                if map.len() > len {
                    self.mismatch(Message::rule("invalid"));
                }
                let mut items: Vec<_> = map.iter().collect();
                items.sort_by_key(|(key, _)| key.parse::<usize>().unwrap_or(usize::MAX));
                let items = items.into_iter().map(|(key, item)| (key.clone(), item));
                self.at(visitor.visit_seq(Items::new(&self, items)))
            }
            Slot::Value(_) | Slot::Object(_) => {
                self.mismatch(Message::rule("array").implied_by_type());
                let placeholder = self.placeholder();
                placeholder.at(visitor.visit_seq(Placeholders::new(&placeholder, len)))
            }
        }
    }

    fn deserialize_tuple_struct<V: Visitor<'a>>(
        self,
        _name: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Failure> {
        self.deserialize_tuple(len, visitor)
    }

    fn deserialize_map<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_struct("", &[], visitor)
    }

    fn deserialize_struct<V: Visitor<'a>>(
        self,
        _name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Value(InputValue::Object(map)) | Slot::Object(map) => {
                self.at(visitor.visit_map(Fields::new(&self, map, fields)))
            }
            Slot::Placeholder(_) => self.at(visitor.visit_map(Fields::placeholder(&self, fields))),
            Slot::Value(_) => {
                self.mismatch(Message::rule("array").implied_by_type());
                let placeholder = self.placeholder();
                placeholder.at(visitor.visit_map(Fields::placeholder(&placeholder, fields)))
            }
        }
    }

    fn deserialize_enum<V: Visitor<'a>>(
        self,
        _name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Failure> {
        let (variant, content, variant_segment, mismatched_ancestor) = match self.slot {
            Slot::Value(InputValue::String(variant)) => (variant.as_str(), None, None, self.mismatched_ancestor),
            Slot::Value(InputValue::Object(map)) | Slot::Object(map) if map.len() == 1 => {
                let (variant, content) = map.iter().next().expect("one entry");
                (
                    variant.as_str(),
                    Some(Slot::Value(content)),
                    Some(variant.as_str()),
                    self.mismatched_ancestor,
                )
            }
            Slot::Placeholder(_) => (
                variants.first().copied().unwrap_or_default(),
                Some(Slot::Placeholder(0)),
                None,
                self.mismatched_ancestor,
            ),
            Slot::Value(_) | Slot::Object(_) => {
                self.mismatch(Message::rule("invalid"));
                let mismatched = self.mismatched_ancestor.or(Some(self.input_path.len()));
                (
                    variants.first().copied().unwrap_or_default(),
                    Some(Slot::Placeholder(0)),
                    None,
                    mismatched,
                )
            }
        };

        let content = content.map(|slot| {
            let mut input_path = self.input_path.clone();
            if let Some(segment) = variant_segment {
                input_path.push(segment.to_owned());
            }
            Input {
                slot,
                path: self.path.clone(),
                input_path,
                mismatched_ancestor,
                state: self.state,
            }
        });
        self.at(visitor.visit_enum(Variant {
            variant,
            content,
            variant_segment,
        }))
    }

    fn deserialize_identifier<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_str(visitor)
    }

    fn deserialize_ignored_any<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.at(visitor.visit_unit())
    }
}

struct Items<'p, 'a, 's, I> {
    parent: &'p Input<'a, 's>,
    items: I,
}

impl<'p, 'a, 's, I> Items<'p, 'a, 's, I> {
    const fn new(parent: &'p Input<'a, 's>, items: I) -> Self {
        Self { parent, items }
    }
}

impl<'a, I: Iterator<Item = (String, &'a InputValue)>> de::SeqAccess<'a> for Items<'_, 'a, '_, I> {
    type Error = Failure;

    fn next_element_seed<T: DeserializeSeed<'a>>(&mut self, seed: T) -> Result<Option<T::Value>, Failure> {
        loop {
            let Some((index, item)) = self.items.next() else {
                return Ok(None);
            };

            let child = self.parent.child(&index, Slot::Value(item));
            let child = match self.parent.state.failed(&child.path) {
                Some(failed) => {
                    self.parent.state.record(&child.path, &failed.message);
                    if failed.skip {
                        continue;
                    }
                    Input {
                        slot: Slot::Placeholder(failed.attempt),
                        ..child
                    }
                }
                None => child,
            };
            let path = child.path.clone();
            if is_ulid_target::<T>() {
                check_ulid_slot(child.slot).map_err(|failure| failure.at(&path))?;
            }
            if is_decimal_target::<T>() {
                check_decimal_slot(child.slot).map_err(|failure| failure.at(&path))?;
            }
            return crate::hash::with_password_decoding_segment(&index, || {
                let result = seed.deserialize(child).map(Some).map_err(|failure| failure.at(&path));
                if result.is_ok() {
                    crate::hash::clear_buffered_password_too_long();
                }
                result
            });
        }
    }
}

struct Placeholders<'p, 'a, 's> {
    parent: &'p Input<'a, 's>,
    index: usize,
    len: usize,
}

impl<'p, 'a, 's> Placeholders<'p, 'a, 's> {
    const fn new(parent: &'p Input<'a, 's>, len: usize) -> Self {
        Self { parent, index: 0, len }
    }
}

impl<'a> de::SeqAccess<'a> for Placeholders<'_, 'a, '_> {
    type Error = Failure;

    fn next_element_seed<T: DeserializeSeed<'a>>(&mut self, seed: T) -> Result<Option<T::Value>, Failure> {
        if self.index == self.len {
            return Ok(None);
        }
        self.index += 1;
        let child = self.parent.child((self.index - 1).to_string(), Slot::Placeholder(0));
        let path = child.path.clone();
        seed.deserialize(child).map(Some).map_err(|failure| failure.at(&path))
    }
}

/// A map's entries, found one at a time as the visitor asks for them, so a reading that fails
/// early doesn't walk the rest of a large map. Declared fields come first, then the map's others...
struct Fields<'p, 'a, 's> {
    parent: &'p Input<'a, 's>,
    fields: &'static [&'static str],
    declared: std::slice::Iter<'static, &'static str>,
    source: Source<'a>,
    value: Option<(&'a str, Slot<'a>)>,
}

/// What a [`Fields`] reads: a map, with its entries still to read, or a placeholder, which offers
/// only the declared fields...
enum Source<'a> {
    Map(&'a InputObject, indexmap::map::Iter<'a, String, InputValue>),
    Placeholder,
}

impl<'p, 'a, 's> Fields<'p, 'a, 's> {
    fn new(parent: &'p Input<'a, 's>, map: &'a InputObject, fields: &'static [&'static str]) -> Self {
        Self {
            parent,
            fields,
            declared: fields.iter(),
            source: Source::Map(map, map.iter()),
            value: None,
        }
    }

    fn placeholder(parent: &'p Input<'a, 's>, fields: &'static [&'static str]) -> Self {
        Self {
            parent,
            fields,
            declared: fields.iter(),
            source: Source::Placeholder,
            value: None,
        }
    }

    /// The next entry, with `None` for a value left out of this reading.
    fn next_entry(&mut self) -> Option<(&'a str, Option<Slot<'a>>)> {
        loop {
            let (key, slot) = match (self.declared.next(), &mut self.source) {
                (Some(&field), Source::Map(map, _)) => (field, map.get(field).map(Slot::Value)),
                (Some(&field), Source::Placeholder) => (field, Some(Slot::Placeholder(0))),
                (None, Source::Map(_, others)) => {
                    let fields = self.fields;
                    let (key, value) = others.find(|(key, _)| !fields.contains(&key.as_str()))?;
                    (key.as_str(), Some(Slot::Value(value)))
                }
                (None, Source::Placeholder) => return None,
            };

            match (self.parent.state.failed(&path_of(self.parent, key)), slot) {
                (Some(failed), _) if failed.skip => return Some((key, None)),
                (Some(failed), _) => return Some((key, Some(Slot::Placeholder(failed.attempt)))),
                (None, Some(slot)) => return Some((key, Some(slot))),
                (None, None) => {}
            }
        }
    }
}

fn path_of(parent: &Input<'_, '_>, field: &str) -> Vec<String> {
    let mut path = parent.path.clone();
    path.push(field.to_owned());
    path
}

impl<'a> de::MapAccess<'a> for Fields<'_, 'a, '_> {
    type Error = Failure;

    fn next_key_seed<K: DeserializeSeed<'a>>(&mut self, seed: K) -> Result<Option<K::Value>, Failure> {
        let (key, slot) = loop {
            match self.next_entry() {
                None => return Ok(None),
                Some((key, Some(slot))) => break (key, slot),
                Some((key, None)) => {
                    let path = path_of(self.parent, key);
                    if let Some(failed) = self.parent.state.failed(&path)
                        && !matches!(self.parent.slot, Slot::Placeholder(_))
                    {
                        self.parent.state.record(&path, &failed.message);
                    }
                }
            }
        };
        self.value = Some((key, slot));

        if is_ulid_target::<K>() && !super::text::ulid(key) {
            return Err(Failure::new(Kind::Invalid).at(&path_of(self.parent, key)));
        }
        if is_decimal_target::<K>() && key.contains('_') {
            return Err(Failure::new(Kind::Invalid).at(&path_of(self.parent, key)));
        }

        seed.deserialize(Key(key))
            .map(Some)
            .map_err(|failure| match failure.kind {
                Kind::Unknown(_) => failure.at(&self.parent.path),
                _ => failure.at(&path_of(self.parent, key)),
            })
    }

    fn next_value_seed<V: DeserializeSeed<'a>>(&mut self, seed: V) -> Result<V::Value, Failure> {
        let (key, slot) = self.value.take().expect("a key before its value");
        let child = self.parent.child(key, slot);

        // Serde reported this field missing on an earlier reading, and a left-out `Sometimes` field is `Missing`...
        if matches!(self.source, Source::Map(map, _) if !map.contains_key(key)) && is_sometimes::<V::Value>() {
            return seed.deserialize(LeftOut).map_err(|failure| failure.at(&child.path));
        }

        if let Some(failed) = self.parent.state.failed(&child.path)
            && !matches!(self.parent.slot, Slot::Placeholder(_))
        {
            self.parent.state.record(&child.path, &failed.message);
        }
        let path = child.path.clone();
        if is_ulid_target::<V>() {
            check_ulid_slot(child.slot).map_err(|failure| failure.at(&path))?;
        }
        if is_decimal_target::<V>() {
            check_decimal_slot(child.slot).map_err(|failure| failure.at(&path))?;
        }
        crate::hash::with_password_decoding_segment(key, || {
            let result = seed.deserialize(child).map_err(|failure| failure.at(&path));
            if result.is_ok() {
                crate::hash::clear_buffered_password_too_long();
            }
            result
        })
    }
}

fn is_sometimes<T>() -> bool {
    let sometimes = std::any::type_name::<Sometimes<()>>();
    let generic = sometimes.strip_suffix("()>").expect("a generic type name");
    std::any::type_name::<T>().starts_with(generic)
}

/// The input of a [`Sometimes`] field that the input leaves out, which decodes as `Missing`.
struct LeftOut;

impl<'a> de::Deserializer<'a> for LeftOut {
    type Error = Failure;

    fn deserialize_any<V: Visitor<'a>>(self, _visitor: V) -> Result<V::Value, Failure> {
        Err(Failure::new(Kind::Invalid))
    }

    fn deserialize_newtype_struct<V: Visitor<'a>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Failure> {
        visitor.visit_none()
    }

    serde::forward_to_deserialize_any! {
        <W: Visitor<'a>>
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf option unit
        unit_struct seq tuple tuple_struct map struct enum identifier ignored_any
    }
}

struct Key<'a>(&'a str);

/// Whether `key` is a canonical base-10 integer spelling (no leading `+`, no `-0`, no leading zeros).
fn is_canonical_integer_key(key: &str, signed: bool) -> bool {
    let digits = match key.as_bytes() {
        [b'-', rest @ ..] if signed => {
            if !matches!(rest, [b'1'..=b'9', ..]) {
                return false;
            }
            rest
        }
        bytes => bytes,
    };
    match digits {
        [b'0'] => true,
        [b'1'..=b'9', rest @ ..] => rest.iter().all(u8::is_ascii_digit),
        _ => false,
    }
}

macro_rules! key_integer {
    ($($method:ident => $kind:ty, $visit:ident, $signed:expr;)*) => {
        $(
            fn $method<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
                if !is_canonical_integer_key(self.0, $signed) {
                    return Err(Failure::new(Kind::Invalid));
                }
                match self.0.parse::<$kind>() {
                    Ok(value) => visitor.$visit(value),
                    Err(_) => Err(Failure::new(Kind::Invalid)),
                }
            }
        )*
    };
}

impl<'a> de::Deserializer<'a> for Key<'a> {
    type Error = Failure;

    fn deserialize_any<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        if is_decimal_output::<V::Value>() && self.0.contains('_') {
            return Err(Failure::new(Kind::Invalid));
        }
        visitor.visit_borrowed_str(self.0)
    }

    key_integer! {
        deserialize_i8 => i8, visit_i8, true;
        deserialize_i16 => i16, visit_i16, true;
        deserialize_i32 => i32, visit_i32, true;
        deserialize_i64 => i64, visit_i64, true;
        deserialize_i128 => i128, visit_i128, true;
        deserialize_u8 => u8, visit_u8, false;
        deserialize_u16 => u16, visit_u16, false;
        deserialize_u32 => u32, visit_u32, false;
        deserialize_u64 => u64, visit_u64, false;
        deserialize_u128 => u128, visit_u128, false;
    }

    fn deserialize_newtype_struct<V: Visitor<'a>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Failure> {
        visitor.visit_newtype_struct(self)
    }

    serde::forward_to_deserialize_any! {
        <W: Visitor<'a>>
        bool f32 f64 char str string bytes byte_buf option unit unit_struct seq tuple
        tuple_struct map struct enum identifier ignored_any
    }
}

struct Variant<'a, 's> {
    variant: &'a str,
    content: Option<Input<'a, 's>>,
    variant_segment: Option<&'a str>,
}

impl<'a, 's> de::EnumAccess<'a> for Variant<'a, 's> {
    type Error = Failure;
    type Variant = Content<'a, 's>;

    fn variant_seed<V: DeserializeSeed<'a>>(self, seed: V) -> Result<(V::Value, Content<'a, 's>), Failure> {
        let variant = seed.deserialize(de::value::StrDeserializer::<Failure>::new(self.variant))?;
        Ok((
            variant,
            Content {
                input: self.content,
                variant_segment: self.variant_segment,
            },
        ))
    }
}

struct Content<'a, 's> {
    input: Option<Input<'a, 's>>,
    variant_segment: Option<&'a str>,
}

impl<'a> de::VariantAccess<'a> for Content<'a, '_> {
    type Error = Failure;

    fn unit_variant(self) -> Result<(), Failure> {
        match self.input {
            None
            | Some(Input {
                slot: Slot::Placeholder(_),
                ..
            }) => Ok(()),
            Some(_) => Err(Failure::new(Kind::Invalid)),
        }
    }

    fn newtype_variant_seed<T: DeserializeSeed<'a>>(self, seed: T) -> Result<T::Value, Failure> {
        let variant_segment = self.variant_segment;
        let Some(content) = self.input else {
            return Err(Failure::new(Kind::Invalid));
        };
        if is_ulid_target::<T>() {
            check_ulid_slot(content.slot).map_err(|failure| failure.at(&content.path))?;
        }
        if is_decimal_target::<T>() {
            check_decimal_slot(content.slot).map_err(|failure| failure.at(&content.path))?;
        }
        match variant_segment {
            Some(segment) => crate::hash::with_password_decoding_segment(segment, || {
                let result = seed.deserialize(content);
                if result.is_ok() {
                    crate::hash::clear_buffered_password_too_long();
                }
                result
            }),
            None => seed.deserialize(content),
        }
    }

    fn tuple_variant<V: Visitor<'a>>(self, len: usize, visitor: V) -> Result<V::Value, Failure> {
        let variant_segment = self.variant_segment;
        let Some(content) = self.input else {
            return Err(Failure::new(Kind::Invalid));
        };
        match variant_segment {
            Some(segment) => crate::hash::with_password_decoding_segment(segment, || {
                let result = de::Deserializer::deserialize_tuple(content, len, visitor);
                if result.is_ok() {
                    crate::hash::clear_buffered_password_too_long();
                }
                result
            }),
            None => de::Deserializer::deserialize_tuple(content, len, visitor),
        }
    }

    fn struct_variant<V: Visitor<'a>>(self, fields: &'static [&'static str], visitor: V) -> Result<V::Value, Failure> {
        let variant_segment = self.variant_segment;
        let Some(content) = self.input else {
            return Err(Failure::new(Kind::Invalid));
        };
        match variant_segment {
            Some(segment) => crate::hash::with_password_decoding_segment(segment, || {
                let result = de::Deserializer::deserialize_struct(content, "", fields, visitor);
                if result.is_ok() {
                    crate::hash::clear_buffered_password_too_long();
                }
                result
            }),
            None => de::Deserializer::deserialize_struct(content, "", fields, visitor),
        }
    }
}

#[derive(Debug)]
pub struct Failure {
    path: Option<Vec<String>>,
    kind: Kind,
}

#[derive(Debug)]
enum Kind {
    Missing(&'static str),
    Unknown(String),
    Selected,
    PasswordTooLong,
    UntaggedMismatch,
    Invalid,
}

impl Failure {
    const fn new(kind: Kind) -> Self {
        Self { path: None, kind }
    }

    fn at(mut self, path: &[String]) -> Self {
        self.path.get_or_insert_with(|| path.to_vec());
        self
    }

    fn resolve(self) -> (Vec<String>, Message) {
        let mut path = self.path.unwrap_or_default();

        let message = match self.kind {
            Kind::Missing(field) => {
                path.push(field.to_owned());
                Message::rule("required")
            }
            Kind::Unknown(field) => {
                path.push(field);
                Message::rule("prohibited")
            }
            Kind::Selected => Message::rule("selected").implied_by_type(),
            Kind::PasswordTooLong => {
                Message::rule("max_bytes").with("max", crate::hash::MAX_PASSWORD_BYTES.to_string())
            }
            Kind::UntaggedMismatch | Kind::Invalid => Message::rule("invalid"),
        };

        (path, message)
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            Kind::Missing(field) => write!(f, "missing field `{field}`"),
            Kind::Unknown(field) => write!(f, "unknown field `{field}`"),
            Kind::Selected => f.write_str("unknown variant"),
            Kind::PasswordTooLong => f.write_str("password too long"),
            Kind::UntaggedMismatch | Kind::Invalid => f.write_str("invalid value"),
        }
    }
}

impl std::error::Error for Failure {}

impl de::Error for Failure {
    // Hide type-provided messages that may expose submitted values or developer-only details...
    fn custom<T: fmt::Display>(message: T) -> Self {
        if crate::hash::take_just_failed_password_too_long() {
            return Self::new(Kind::PasswordTooLong);
        }
        if message
            .to_string()
            .starts_with("data did not match any variant of untagged enum")
        {
            return Self::new(Kind::UntaggedMismatch);
        }
        Self::new(Kind::Invalid)
    }

    fn missing_field(field: &'static str) -> Self {
        Self::new(Kind::Missing(field))
    }

    fn unknown_field(field: &str, _expected: &'static [&'static str]) -> Self {
        Self::new(Kind::Unknown(field.to_owned()))
    }

    fn unknown_variant(_variant: &str, _expected: &'static [&'static str]) -> Self {
        Self::new(Kind::Selected)
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use serde::Deserialize;
    use serde_json::json;

    use super::*;

    fn read<T: DeserializeOwned>(input: &Value) -> Result<T, InvalidInput> {
        let input = crate::http::input::from_json_map(input.as_object().unwrap().clone());
        deserialize_input(&input)
    }

    fn errors(invalid: &InvalidInput) -> Vec<(&str, &str)> {
        invalid
            .errors()
            .iter()
            .flat_map(|(field, messages)| messages.iter().map(move |message| (field.as_str(), message.as_str())))
            .collect()
    }

    #[derive(Debug, Deserialize)]
    #[expect(dead_code, reason = "only deserialized")]
    struct NewUser {
        name: String,
        age: u8,
    }

    #[test]
    fn values_out_of_the_types_range_say_so() {
        let invalid = read::<NewUser>(&json!({ "name": "Taylor", "age": "300" })).unwrap_err();

        assert_eq!(errors(&invalid), [("age", "The age field must be between 0 and 255.")]);
    }

    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Status {
        Active,
        Archived,
    }

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    #[expect(dead_code, reason = "only deserialized")]
    struct Filter {
        status: Status,
        page: u32,
    }

    #[test]
    fn variants_and_unknown_fields_have_laravels_messages() {
        let invalid = read::<Filter>(&json!({ "status": "deleted", "page": "2", "admin": "1" })).unwrap_err();

        assert_eq!(
            errors(&invalid),
            [
                ("status", "The selected status is invalid."),
                ("admin", "The admin field is prohibited."),
            ]
        );
    }

    #[test]
    fn reading_large_input_again_is_bounded() {
        #[derive(Debug, Deserialize)]
        #[expect(dead_code, reason = "only deserialized")]
        struct Line {
            sku: String,
            quantity: u32,
        }

        let lines = (0..10_000).map(|_| json!({ "sku": "A", "quantity": 1 }));
        let lines: Vec<InputValue> = lines.chain((0..10).map(|_| json!({}))).map(InputValue::from).collect();

        let invalid = deserialize::<Vec<Line>>(&InputValue::Array(lines)).unwrap_err();

        let errors = errors(&invalid);
        assert_eq!(errors[0], ("10000.sku", "The 10000.sku field is required."));
        assert!(errors.len() < 20, "only some missing fields are read again: {errors:?}");
    }

    #[test]
    fn a_value_that_fails_its_type_doesnt_hide_later_missing_fields() {
        #[derive(Debug, Deserialize)]
        #[expect(dead_code, reason = "only deserialized")]
        struct Event {
            starts_on: crate::time::civil::Date,
            address: std::net::IpAddr,
            seats: NonZeroU32,
            title: String,
            remember: bool,
        }

        let invalid =
            read::<Event>(&json!({ "starts_on": "2024-13-01", "address": "nowhere", "seats": "0" })).unwrap_err();

        assert_eq!(
            errors(&invalid),
            [
                ("starts_on", "The starts on field is invalid."),
                ("address", "The address field is invalid."),
                ("seats", "The seats field is invalid."),
                ("title", "The title field is required."),
                ("remember", "The remember field is required."),
            ]
        );
    }

    #[derive(Debug, Deserialize)]
    struct OrderLine {
        #[expect(dead_code, reason = "only decoding is under test")]
        name: String,
    }

    #[derive(Debug, Deserialize)]
    struct BigOrder {
        #[expect(dead_code, reason = "only decoding is under test")]
        items: Vec<OrderLine>,
    }

    #[test]
    fn input_the_type_never_reaches_doesnt_cost_a_reading_each() {
        let mut input = InputObject::new();
        input.insert(
            "items".to_owned(),
            InputValue::Array(vec![InputValue::from(json!({})); MAX_READINGS]),
        );
        input.extend((0..100_000).map(|key| (key.to_string(), InputValue::from(json!(0)))));

        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let invalid = deserialize_input::<BigOrder>(&input).unwrap_err();
            let _ = done.send(invalid.errors().len());
        });

        let errors = finished
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("each reading reads only the input it reaches");
        assert_eq!(errors, MAX_READINGS);
    }

    #[test]
    fn ulid_target_detects_wrapped_ulids() {
        use std::borrow::Cow;
        use std::marker::PhantomData;
        use std::rc::Rc;
        use std::sync::{Arc, Mutex, RwLock};

        assert!(is_ulid_target::<ulid::Ulid>());
        assert!(is_ulid_target::<PhantomData<ulid::Ulid>>());
        assert!(is_ulid_target::<Option<ulid::Ulid>>());
        assert!(is_ulid_target::<Box<ulid::Ulid>>());
        assert!(is_ulid_target::<Arc<ulid::Ulid>>());
        assert!(is_ulid_target::<Rc<ulid::Ulid>>());
        assert!(is_ulid_target::<Cell<ulid::Ulid>>());
        assert!(is_ulid_target::<RefCell<ulid::Ulid>>());
        assert!(is_ulid_target::<Mutex<ulid::Ulid>>());
        assert!(is_ulid_target::<RwLock<ulid::Ulid>>());
        assert!(is_ulid_target::<Cow<'static, ulid::Ulid>>());
        assert!(is_ulid_target::<Sometimes<ulid::Ulid>>());
        assert!(is_ulid_target::<PhantomData<Option<Box<ulid::Ulid>>>>());
        assert!(is_ulid_target::<PhantomData<Box<ulid::Ulid>>>());
        assert!(!is_ulid_target::<String>());
        assert!(!is_ulid_target::<Option<String>>());
    }

    #[test]
    fn decimal_target_detects_wrapped_decimals() {
        use std::borrow::Cow;
        use std::marker::PhantomData;
        use std::rc::Rc;
        use std::sync::{Arc, Mutex, RwLock};

        use crate::numeric::Decimal;

        assert!(is_decimal_target::<Decimal>());
        assert!(is_decimal_target::<PhantomData<Decimal>>());
        assert!(is_decimal_target::<Option<Decimal>>());
        assert!(is_decimal_target::<Box<Decimal>>());
        assert!(is_decimal_target::<Arc<Decimal>>());
        assert!(is_decimal_target::<Rc<Decimal>>());
        assert!(is_decimal_target::<Cell<Decimal>>());
        assert!(is_decimal_target::<RefCell<Decimal>>());
        assert!(is_decimal_target::<Mutex<Decimal>>());
        assert!(is_decimal_target::<RwLock<Decimal>>());
        assert!(is_decimal_target::<Cow<'static, Decimal>>());
        assert!(is_decimal_target::<Sometimes<Decimal>>());
        assert!(is_decimal_target::<PhantomData<Option<Box<Decimal>>>>());
        assert!(!is_decimal_target::<String>());
        assert!(!is_decimal_target::<Option<String>>());
    }
}
