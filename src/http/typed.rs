//! Reading input into types, for `Request::parse`, `json` and `get`.
//!
//! Forms and query strings send every value as text, so text is read as the
//! number or boolean a type asks for: `age=42` is a `u32`, and a checkbox's
//! `on` is `true`. Every field that doesn't fit is reported at once with
//! validation messages, rather than only the first serde stops at.
//!
//! serde stops at the first error a type's `Deserialize` returns, such as a
//! missing field. So a field this deserializer can't carry on from is noted,
//! and the input read again with a placeholder in its place, until it reads
//! through. Should the type reject the placeholder too, such as a `NonZeroU32`
//! its `0`, the field is left out of the next reading instead. Values that
//! don't fit their type are caught before the type sees them, so they need
//! no second reading: a placeholder is read instead.

use std::cell::{Cell, RefCell};
use std::fmt;

use indexmap::IndexMap;
use serde::de::{self, DeserializeOwned, DeserializeSeed, Visitor};
use serde_json::{Map, Value};

use crate::validation::{InvalidInput, messages::Message};

/// The most fields read again with a placeholder: a bound on the readings,
/// though the type's own fields bound them anyway.
const MAX_READINGS: usize = 256;

/// The most values read, over every reading. Each reading reads the input
/// again, so a large input missing many fields would otherwise be read
/// hundreds of times; past this, the fields found so far are reported. An
/// input of up to 1,024 values is never cut short.
const MAX_VALUES_READ: usize = MAX_READINGS * 1024;

/// Read all input into a type.
pub(crate) fn deserialize_input<T: DeserializeOwned>(input: &Map<String, Value>) -> Result<T, InvalidInput> {
    read(Slot::Object(input), &[], &default_message)
}

/// Read a value, at the given path in the input (`[]` for a body that's all
/// one value), into a type.
pub(crate) fn deserialize<T: DeserializeOwned>(value: &Value, path: &[String]) -> Result<T, InvalidInput> {
    read(Slot::Value(value), path, &default_message)
}

pub(crate) fn deserialize_input_with<T: DeserializeOwned>(
    input: &Map<String, Value>,
    format: &dyn Fn(&[String], &Message) -> String,
) -> Result<T, InvalidInput> {
    read(Slot::Object(input), &[], format)
}

fn default_message(path: &[String], message: &Message) -> String {
    message.default_message(&key(path))
}

fn read<T: DeserializeOwned>(
    slot: Slot<'_>,
    path: &[String],
    format: &dyn Fn(&[String], &Message) -> String,
) -> Result<T, InvalidInput> {
    let mut failed: IndexMap<Vec<String>, Failed> = IndexMap::new();
    let values_read = Cell::new(0);

    loop {
        let state = State {
            errors: RefCell::new(InvalidInput::new()),
            failed: &failed,
            format,
            values_read: &values_read,
        };
        let input = Input {
            slot,
            path: path.to_vec(),
            state: &state,
        };

        let failure = match T::deserialize(input) {
            Ok(value) => {
                let errors = state.errors.into_inner();
                return if errors.is_empty() { Ok(value) } else { Err(errors) };
            }
            Err(failure) => failure,
        };

        // Retain errors collected before deserialization stopped...
        let mut errors = state.errors.into_inner();
        let (path, message) = failure.resolve();
        let under_skipped = failed
            .iter()
            .any(|(failed, entry)| entry.skip && path.starts_with(failed));
        let can_read_again =
            !path.is_empty() && !under_skipped && failed.len() < MAX_READINGS && values_read.get() < MAX_VALUES_READ;

        match failed.get_mut(&path) {
            None if can_read_again => {
                failed.insert(path, Failed { message, skip: false });
            }
            Some(entry) if !entry.skip => entry.skip = true,
            entry => {
                // Report the current reading's errors, including fields that failed in earlier readings...
                let message = entry.map_or(message, |entry| entry.message.clone());
                let reported = (0..=path.len()).any(|len| errors.errors().contains_key(&key(&path[..len])));
                if !reported {
                    errors.add(key(&path), format(&path, &message));
                }
                return Err(errors);
            }
        }
    }
}

/// A field an earlier reading couldn't carry on from.
struct Failed {
    message: Message,
    /// Whether the type rejected even the placeholder, so the field is left
    /// out.
    skip: bool,
}

/// What a reading shares: the errors it finds, the fields an earlier
/// reading couldn't carry on from, with their messages, and how many values
/// every reading so far has read.
struct State<'f> {
    errors: RefCell<InvalidInput>,
    failed: &'f IndexMap<Vec<String>, Failed>,
    format: &'f dyn Fn(&[String], &Message) -> String,
    values_read: &'f Cell<usize>,
}

impl State<'_> {
    fn record(&self, path: &[String], message: &Message) {
        let message = (self.format)(path, message);
        self.errors.borrow_mut().add(key(path), message);
    }

    fn failed(&self, path: &[String]) -> Option<&Failed> {
        self.failed.get(path)
    }
}

/// A field's key in the errors: its dot-notation path.
fn key(path: &[String]) -> String {
    if path.is_empty() {
        "input".to_owned()
    } else {
        path.join(".")
    }
}

/// The value read for a field: the input's, or a placeholder, for a field
/// that failed, read only so the rest of the input can be.
#[derive(Clone, Copy)]
enum Slot<'a> {
    Value(&'a Value),
    /// All input, which is a map rather than a value.
    Object(&'a Map<String, Value>),
    Placeholder,
}

struct Input<'a, 's> {
    slot: Slot<'a>,
    path: Vec<String>,
    state: &'s State<'s>,
}

impl<'a, 's> Input<'a, 's> {
    fn child(&self, segment: impl Into<String>, slot: Slot<'a>) -> Self {
        self.state.values_read.set(self.state.values_read.get() + 1);

        let mut path = self.path.clone();
        path.push(segment.into());
        Input {
            slot,
            path,
            state: self.state,
        }
    }

    /// Record why the value doesn't fit, so the reading carries on with a
    /// placeholder.
    fn mismatch(&self, message: Message) {
        let message = match self.slot {
            Slot::Value(Value::Null) => Message::new("required"),
            _ => message,
        };
        self.state.record(&self.path, &message);
    }

    fn placeholder(self) -> Self {
        Input {
            slot: Slot::Placeholder,
            ..self
        }
    }

    /// The value's errors are the field's, unless they name another.
    fn at<T>(&self, result: Result<T, Failure>) -> Result<T, Failure> {
        result.map_err(|failure| failure.at(&self.path))
    }
}

macro_rules! integer {
    ($($method:ident => $kind:ty, $visit:ident;)*) => {
        $(
            fn $method<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
                let read = match self.slot {
                    Slot::Placeholder => Some(Ok(0)),
                    Slot::Value(Value::Number(number)) => {
                        number.as_i128()
                            .map(|number| <$kind>::try_from(number).map_err(|_| ()))
                            .or_else(|| number.as_u128().map(|number| <$kind>::try_from(number).map_err(|_| ())))
                    }
                    Slot::Value(Value::String(text)) => match text.trim().parse::<$kind>() {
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
                            Message::new("between")
                                .with("min", <$kind>::MIN.to_string())
                                .with("max", <$kind>::MAX.to_string()),
                        );
                        0
                    }
                    None => {
                        self.mismatch(Message::new("integer"));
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
                    Slot::Placeholder => Some(0.0),
                    Slot::Value(Value::Number(number)) => number.as_f64(),
                    Slot::Value(Value::String(text)) => text.trim().parse::<f64>().ok().filter(|number| number.is_finite()),
                    Slot::Value(_) | Slot::Object(_) => None,
                };

                let value = read.unwrap_or_else(|| {
                    self.mismatch(Message::new("numeric"));
                    0.0
                });
                #[allow(clippy::cast_possible_truncation, trivial_numeric_casts, reason = "an `f32` asked for one")]
                let value = value as $kind;
                let value = if value.is_finite() {
                    value
                } else {
                    self.mismatch(Message::new("finite"));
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
            Slot::Placeholder => return self.at(visitor.visit_unit()),
        };

        let result = match value {
            Value::Null => visitor.visit_unit(),
            Value::Bool(value) => visitor.visit_bool(*value),
            Value::Number(number) => {
                // Decimal's deserialize_any has no exact-number hint; keep its text out of the float visitor...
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
            Value::String(text) => visitor.visit_borrowed_str(text),
            Value::Array(items) => {
                let items = items.iter().enumerate().map(|(index, item)| (index.to_string(), item));
                return self.at(visitor.visit_seq(Items::new(&self, items)));
            }
            Value::Object(map) => return self.at(visitor.visit_map(Fields::new(&self, map, &[]))),
        };
        self.at(result)
    }

    fn deserialize_bool<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        let read = match self.slot {
            Slot::Placeholder => Some(false),
            Slot::Value(Value::Bool(value)) => Some(*value),
            Slot::Value(Value::Number(number)) => match number.as_u64() {
                Some(1) => Some(true),
                Some(0) => Some(false),
                _ => None,
            },
            Slot::Value(Value::String(text)) => match text.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "on" | "yes" => Some(true),
                "0" | "false" | "off" | "no" => Some(false),
                _ => None,
            },
            Slot::Value(_) | Slot::Object(_) => None,
        };

        let value = read.unwrap_or_else(|| {
            self.mismatch(Message::new("boolean"));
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
            Slot::Value(Value::String(text)) => Some(text.chars()),
            _ => None,
        };
        let read = match chars.as_mut().map(|chars| (chars.next(), chars.next())) {
            Some((Some(char), None)) => Some(char),
            _ if matches!(self.slot, Slot::Placeholder) => Some(' '),
            _ => None,
        };

        let value = read.unwrap_or_else(|| {
            self.mismatch(Message::new("character"));
            ' '
        });
        self.at(visitor.visit_char(value))
    }

    fn deserialize_str<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Value(Value::String(text)) => self.at(visitor.visit_borrowed_str(text)),
            Slot::Placeholder => self.at(visitor.visit_borrowed_str("")),
            Slot::Value(_) | Slot::Object(_) => {
                self.mismatch(Message::new("string"));
                self.at(visitor.visit_borrowed_str(""))
            }
        }
    }

    fn deserialize_string<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_str(visitor)
    }

    fn deserialize_bytes<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Value(Value::String(text)) => self.at(visitor.visit_borrowed_bytes(text.as_bytes())),
            _ => self.deserialize_seq(visitor),
        }
    }

    fn deserialize_byte_buf<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_bytes(visitor)
    }

    fn deserialize_option<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Value(Value::Null) | Slot::Placeholder => self.at(visitor.visit_none()),
            Slot::Value(_) | Slot::Object(_) => visitor.visit_some(self),
        }
    }

    fn deserialize_unit<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.at(visitor.visit_unit())
    }

    fn deserialize_unit_struct<V: Visitor<'a>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'a>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Failure> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Value(Value::Array(items)) => {
                let items = items.iter().enumerate().map(|(index, item)| (index.to_string(), item));
                self.at(visitor.visit_seq(Items::new(&self, items)))
            }
            // Forms encode indexed lists as objects, such as items[0]=a&items[1]=b...
            Slot::Value(Value::Object(map)) | Slot::Object(map)
                if map.keys().all(|key| key.parse::<usize>().is_ok()) =>
            {
                let items = map.iter().map(|(key, item)| (key.clone(), item));
                self.at(visitor.visit_seq(Items::new(&self, items)))
            }
            Slot::Placeholder => self.at(visitor.visit_seq(Items::new(&self, std::iter::empty()))),
            Slot::Value(_) | Slot::Object(_) => {
                self.mismatch(Message::new("array"));
                let placeholder = self.placeholder();
                placeholder.at(visitor.visit_seq(Items::new(&placeholder, std::iter::empty())))
            }
        }
    }

    fn deserialize_tuple<V: Visitor<'a>>(self, len: usize, visitor: V) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Placeholder => self.at(visitor.visit_seq(Placeholders::new(&self, len))),
            Slot::Value(Value::Array(_) | Value::Object(_)) | Slot::Object(_) => self.deserialize_seq(visitor),
            Slot::Value(_) => {
                self.mismatch(Message::new("array"));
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
            Slot::Value(Value::Object(map)) | Slot::Object(map) => {
                self.at(visitor.visit_map(Fields::new(&self, map, fields)))
            }
            Slot::Placeholder => self.at(visitor.visit_map(Fields::placeholder(&self, fields))),
            Slot::Value(_) => {
                self.mismatch(Message::new("array"));
                // Read placeholder fields quietly because only the enclosing value has the wrong shape...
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
        let (variant, content) = match self.slot {
            Slot::Value(Value::String(variant)) => (variant.as_str(), None),
            Slot::Value(Value::Object(map)) | Slot::Object(map) if map.len() == 1 => {
                let (variant, content) = map.iter().next().expect("one entry");
                (variant.as_str(), Some(Slot::Value(content)))
            }
            Slot::Placeholder => (variants.first().copied().unwrap_or_default(), Some(Slot::Placeholder)),
            Slot::Value(_) | Slot::Object(_) => {
                self.mismatch(Message::new("invalid"));
                (variants.first().copied().unwrap_or_default(), Some(Slot::Placeholder))
            }
        };

        let content = content.map(|slot| Input {
            slot,
            path: self.path.clone(),
            state: self.state,
        });
        self.at(visitor.visit_enum(Variant { variant, content }))
    }

    fn deserialize_identifier<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_str(visitor)
    }

    fn deserialize_ignored_any<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.at(visitor.visit_unit())
    }
}

/// A list's items, by index.
struct Items<'p, 'a, 's, I> {
    parent: &'p Input<'a, 's>,
    items: I,
}

impl<'p, 'a, 's, I> Items<'p, 'a, 's, I> {
    fn new(parent: &'p Input<'a, 's>, items: I) -> Self {
        Self { parent, items }
    }
}

impl<'a, I: Iterator<Item = (String, &'a Value)>> de::SeqAccess<'a> for Items<'_, 'a, '_, I> {
    type Error = Failure;

    fn next_element_seed<T: DeserializeSeed<'a>>(&mut self, seed: T) -> Result<Option<T::Value>, Failure> {
        loop {
            let Some((index, item)) = self.items.next() else {
                return Ok(None);
            };

            let child = self.parent.child(index, Slot::Value(item));
            let child = match self.parent.state.failed(&child.path) {
                Some(failed) => {
                    self.parent.state.record(&child.path, &failed.message);
                    if failed.skip {
                        continue;
                    }
                    child.placeholder()
                }
                None => child,
            };
            let path = child.path.clone();
            return seed.deserialize(child).map(Some).map_err(|failure| failure.at(&path));
        }
    }
}

/// A tuple's placeholder items.
struct Placeholders<'p, 'a, 's> {
    parent: &'p Input<'a, 's>,
    index: usize,
    len: usize,
}

impl<'p, 'a, 's> Placeholders<'p, 'a, 's> {
    fn new(parent: &'p Input<'a, 's>, len: usize) -> Self {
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
        let child = self.parent.child((self.index - 1).to_string(), Slot::Placeholder);
        let path = child.path.clone();
        seed.deserialize(child).map(Some).map_err(|failure| failure.at(&path))
    }
}

/// An object's fields: the type's own first, in the order it declares them,
/// with a placeholder for each that failed in an earlier reading, then the
/// rest of the input's.
struct Fields<'p, 'a, 's> {
    parent: &'p Input<'a, 's>,
    /// `None` for a field left out, whose placeholder its type rejected.
    entries: std::vec::IntoIter<(&'a str, Option<Slot<'a>>)>,
    value: Option<(&'a str, Slot<'a>)>,
}

impl<'p, 'a, 's> Fields<'p, 'a, 's> {
    fn new(parent: &'p Input<'a, 's>, map: &'a Map<String, Value>, fields: &'static [&'static str]) -> Self {
        let mut entries: Vec<(&'a str, Option<Slot<'a>>)> = Vec::with_capacity(map.len());
        let mut push = |key: &'a str, slot: Option<Slot<'a>>| match (parent.state.failed(&path_of(parent, key)), slot) {
            (Some(failed), _) if failed.skip => entries.push((key, None)),
            (Some(_), _) => entries.push((key, Some(Slot::Placeholder))),
            (None, Some(slot)) => entries.push((key, Some(slot))),
            (None, None) => {}
        };

        for &field in fields {
            push(field, map.get(field).map(Slot::Value));
        }
        for (key, value) in map {
            if !fields.contains(&key.as_str()) {
                push(key.as_str(), Some(Slot::Value(value)));
            }
        }
        Self {
            parent,
            entries: entries.into_iter(),
            value: None,
        }
    }

    /// Every field as a placeholder: for a struct that's itself a
    /// placeholder, quietly, since it's the struct that failed.
    fn placeholder(parent: &'p Input<'a, 's>, fields: &'static [&'static str]) -> Self {
        Self {
            parent,
            entries: fields
                .iter()
                .map(|&field| match parent.state.failed(&path_of(parent, field)) {
                    Some(failed) if failed.skip => (field, None),
                    _ => (field, Some(Slot::Placeholder)),
                })
                .collect::<Vec<_>>()
                .into_iter(),
            value: None,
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
            match self.entries.next() {
                None => return Ok(None),
                Some((key, Some(slot))) => break (key, slot),
                // Report skipped fields where they would have been read...
                Some((key, None)) => {
                    let path = path_of(self.parent, key);
                    if let Some(failed) = self.parent.state.failed(&path)
                        && !matches!(self.parent.slot, Slot::Placeholder)
                    {
                        self.parent.state.record(&path, &failed.message);
                    }
                }
            }
        };
        self.value = Some((key, slot));

        // An unknown field names itself; any other key's failure is its own...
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

        // Inside a placeholder struct, only the struct is reported...
        if let Some(failed) = self.parent.state.failed(&child.path)
            && !matches!(self.parent.slot, Slot::Placeholder)
        {
            self.parent.state.record(&child.path, &failed.message);
        }
        // A type may reject its parsed value after returning from the deserializer...
        let path = child.path.clone();
        seed.deserialize(child).map_err(|failure| failure.at(&path))
    }
}

/// A map key, read as a number for a map with numeric keys.
struct Key<'a>(&'a str);

macro_rules! key_integer {
    ($($method:ident => $kind:ty, $visit:ident;)*) => {
        $(
            fn $method<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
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
        visitor.visit_borrowed_str(self.0)
    }

    key_integer! {
        deserialize_i8 => i8, visit_i8;
        deserialize_i16 => i16, visit_i16;
        deserialize_i32 => i32, visit_i32;
        deserialize_i64 => i64, visit_i64;
        deserialize_u8 => u8, visit_u8;
        deserialize_u16 => u16, visit_u16;
        deserialize_u32 => u32, visit_u32;
        deserialize_u64 => u64, visit_u64;
    }

    serde::forward_to_deserialize_any! {
        <W: Visitor<'a>>
        bool i128 u128 f32 f64 char str string bytes byte_buf option unit unit_struct newtype_struct seq tuple
        tuple_struct map struct enum identifier ignored_any
    }
}

/// An enum's variant, and what it holds.
struct Variant<'a, 's> {
    variant: &'a str,
    content: Option<Input<'a, 's>>,
}

impl<'a, 's> de::EnumAccess<'a> for Variant<'a, 's> {
    type Error = Failure;
    type Variant = Content<'a, 's>;

    fn variant_seed<V: DeserializeSeed<'a>>(self, seed: V) -> Result<(V::Value, Content<'a, 's>), Failure> {
        let variant = seed.deserialize(de::value::StrDeserializer::<Failure>::new(self.variant))?;
        Ok((variant, Content(self.content)))
    }
}

/// What an enum's variant holds, if anything.
struct Content<'a, 's>(Option<Input<'a, 's>>);

impl<'a> de::VariantAccess<'a> for Content<'a, '_> {
    type Error = Failure;

    fn unit_variant(self) -> Result<(), Failure> {
        Ok(())
    }

    fn newtype_variant_seed<T: DeserializeSeed<'a>>(self, seed: T) -> Result<T::Value, Failure> {
        match self.0 {
            Some(content) => seed.deserialize(content),
            None => Err(Failure::new(Kind::Invalid)),
        }
    }

    fn tuple_variant<V: Visitor<'a>>(self, len: usize, visitor: V) -> Result<V::Value, Failure> {
        match self.0 {
            Some(content) => de::Deserializer::deserialize_tuple(content, len, visitor),
            None => Err(Failure::new(Kind::Invalid)),
        }
    }

    fn struct_variant<V: Visitor<'a>>(self, fields: &'static [&'static str], visitor: V) -> Result<V::Value, Failure> {
        match self.0 {
            Some(content) => de::Deserializer::deserialize_struct(content, "", fields, visitor),
            None => Err(Failure::new(Kind::Invalid)),
        }
    }
}

/// Why a type couldn't be read from a field, as the type's `Deserialize`
/// says it: the field it was reading, once known, and what went wrong.
#[derive(Debug)]
pub(crate) struct Failure {
    path: Option<Vec<String>>,
    kind: Kind,
}

#[derive(Debug)]
enum Kind {
    /// A field of the struct at the path is missing.
    Missing(&'static str),
    /// A field of the struct at the path isn't one it takes, with
    /// `#[serde(deny_unknown_fields)]`.
    Unknown(String),
    /// The value isn't one of an enum's variants.
    Selected,
    /// Anything else: the type rejected the value.
    Invalid,
}

impl Failure {
    fn new(kind: Kind) -> Self {
        Self { path: None, kind }
    }

    fn at(mut self, path: &[String]) -> Self {
        self.path.get_or_insert_with(|| path.to_vec());
        self
    }

    /// The field that failed, and the message for it.
    fn resolve(self) -> (Vec<String>, Message) {
        let mut path = self.path.unwrap_or_default();

        let message = match self.kind {
            Kind::Missing(field) => {
                path.push(field.to_owned());
                Message::new("required")
            }
            Kind::Unknown(field) => {
                path.push(field);
                Message::new("prohibited")
            }
            Kind::Selected => Message::new("selected"),
            Kind::Invalid => Message::new("invalid"),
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
            Kind::Invalid => f.write_str("invalid value"),
        }
    }
}

impl std::error::Error for Failure {}

impl de::Error for Failure {
    // Hide type-provided messages that may expose submitted values or developer-only details...
    fn custom<T: fmt::Display>(_message: T) -> Self {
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
        deserialize_input(input.as_object().unwrap())
    }

    fn errors(invalid: &InvalidInput) -> Vec<(&str, &str)> {
        invalid
            .errors()
            .iter()
            .flat_map(|(field, messages)| messages.iter().map(move |message| (field.as_str(), message.as_str())))
            .collect()
    }

    #[derive(Debug, PartialEq, Deserialize)]
    struct NewUser {
        name: String,
        age: u8,
        #[serde(default)]
        subscribe: bool,
        nickname: Option<String>,
        score: Option<f64>,
    }

    #[test]
    fn text_is_read_as_the_type_asks() {
        let user: NewUser =
            read(&json!({ "name": "Taylor", "age": "40", "subscribe": "on", "score": " 9.5 " })).unwrap();

        assert_eq!(
            user,
            NewUser {
                name: "Taylor".to_owned(),
                age: 40,
                subscribe: true,
                nickname: None,
                score: Some(9.5),
            }
        );
        assert!(
            !read::<NewUser>(&json!({ "name": "Taylor", "age": 40 }))
                .unwrap()
                .subscribe
        );
    }

    #[test]
    fn every_field_that_doesnt_fit_is_reported_at_once() {
        let invalid = read::<NewUser>(&json!({ "age": "forty", "subscribe": "maybe", "score": "NaN" })).unwrap_err();

        assert_eq!(
            errors(&invalid),
            [
                ("name", "The name field is required."),
                ("age", "The age field must be an integer."),
                ("subscribe", "The subscribe field must be true or false."),
                ("score", "The score field must be a number."),
            ]
        );
    }

    #[test]
    fn values_out_of_the_types_range_say_so() {
        let invalid = read::<NewUser>(&json!({ "name": "Taylor", "age": "300" })).unwrap_err();

        assert_eq!(errors(&invalid), [("age", "The age field must be between 0 and 255.")]);
    }

    #[test]
    fn null_is_missing() {
        // As `ConvertEmptyStringsToNull` leaves an empty field...
        let invalid = read::<NewUser>(&json!({ "name": null, "age": 40, "nickname": null })).unwrap_err();

        assert_eq!(errors(&invalid), [("name", "The name field is required.")]);
    }

    #[derive(Debug, Deserialize)]
    #[expect(dead_code, reason = "only deserialized")]
    struct Order {
        customer: Customer,
        items: Vec<Item>,
    }

    #[derive(Debug, Deserialize)]
    #[expect(dead_code, reason = "only deserialized")]
    struct Customer {
        email_address: String,
    }

    #[derive(Debug, Deserialize)]
    #[expect(dead_code, reason = "only deserialized")]
    struct Item {
        sku: String,
        quantity: NonZeroU32,
    }

    #[test]
    fn nested_fields_are_named_by_their_path() {
        // `items[0][sku]=A&items[1][quantity]=0`, as a form sends it...
        let invalid = read::<Order>(&json!({
            "customer": {},
            "items": { "0": { "sku": "A", "quantity": "2" }, "1": { "quantity": "0" } },
        }))
        .unwrap_err();

        assert_eq!(
            errors(&invalid),
            [
                (
                    "customer.email_address",
                    "The customer.email address field is required."
                ),
                ("items.1.sku", "The items.1.sku field is required."),
                ("items.1.quantity", "The items.1.quantity field is invalid."),
            ]
        );
    }

    #[test]
    fn a_field_of_the_wrong_shape_is_reported_once() {
        let invalid = read::<Order>(&json!({ "customer": "Taylor", "items": [] })).unwrap_err();

        assert_eq!(errors(&invalid), [("customer", "The customer field must be an array.")]);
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

        // A long list whose last lines miss fields, each of which would cost another full reading...
        let lines = (0..10_000).map(|_| json!({ "sku": "A", "quantity": 1 }));
        let lines: Vec<Value> = lines.chain((0..10).map(|_| json!({}))).collect();

        let invalid = deserialize::<Vec<Line>>(&Value::Array(lines), &[]).unwrap_err();

        let errors = errors(&invalid);
        assert_eq!(errors[0], ("10000.sku", "The 10000.sku field is required."));
        assert!(errors.len() < 20, "only some missing fields are read again: {errors:?}");
    }

    #[test]
    fn values_are_read_at_their_path() {
        let invalid = deserialize::<u32>(&json!("two"), &["page".to_owned()]).unwrap_err();
        assert_eq!(errors(&invalid), [("page", "The page field must be an integer.")]);

        let invalid = deserialize::<Vec<Item>>(&json!([{ "sku": "A", "quantity": 1 }, {}]), &[]).unwrap_err();
        assert_eq!(
            errors(&invalid),
            [
                ("1.sku", "The 1.sku field is required."),
                ("1.quantity", "The 1.quantity field is required."),
            ]
        );
    }
}
