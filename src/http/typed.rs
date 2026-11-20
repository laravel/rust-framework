use std::cell::{Cell, RefCell};
use std::fmt;

use indexmap::IndexMap;
use serde::de::{self, DeserializeOwned, DeserializeSeed, Visitor};
use serde_json::{Map, Value};

use crate::validation::{InvalidInput, Sometimes, messages::Message};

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

pub fn deserialize_input<T: DeserializeOwned>(input: &Map<String, Value>) -> Result<T, InvalidInput> {
    read(Slot::Object(input), &[], &default_message)
}

pub fn deserialize<T: DeserializeOwned>(value: &Value, path: &[String]) -> Result<T, InvalidInput> {
    read(Slot::Value(value), path, &default_message)
}

pub fn deserialize_input_with<T: DeserializeOwned>(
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
    let mut value = None;
    read_with(slot, path, format, &mut |input| {
        value = Some(T::deserialize(input)?);
        Ok(())
    })?;

    Ok(value.unwrap_or_else(|| unreachable!("a reading that succeeds deserialized the value")))
}

/// Read the input with `deserialize` until a reading succeeds or a failure can't be worked around.
/// It names no type to read, so it compiles once for every type.
fn read_with<'a>(
    slot: Slot<'a>,
    path: &[String],
    format: &dyn Fn(&[String], &Message) -> String,
    deserialize: &mut dyn for<'s> FnMut(Input<'a, 's>) -> Result<(), Failure>,
) -> Result<(), InvalidInput> {
    let mut failed: IndexMap<Vec<String>, Failed> = IndexMap::new();
    let values_read = Cell::new(0);

    loop {
        let state = State {
            errors: RefCell::new(InvalidInput::new()),
            served: RefCell::new(None),
            failed: &failed,
            format,
            values_read: &values_read,
        };
        let input = Input {
            slot,
            path: path.to_vec(),
            state: &state,
        };

        let failure = match deserialize(input) {
            Ok(()) => {
                let errors = state.errors.into_inner();
                return if errors.is_empty() { Ok(()) } else { Err(errors) };
            }
            Err(failure) => failure,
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
                return Err(errors);
            }
        }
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
    Value(&'a Value),
    Object(&'a Map<String, Value>),
    /// A stand-in for a value that failed, with its attempt: the index into [`PLACEHOLDER_TEXT`]...
    Placeholder(usize),
}

struct Input<'a, 's> {
    slot: Slot<'a>,
    path: Vec<String>,
    state: &'s State<'s>,
}

impl<'a> Input<'a, '_> {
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

    fn mismatch(&self, message: Message) {
        let message = match self.slot {
            Slot::Value(Value::Null) => Message::rule("required"),
            _ => message,
        };
        self.state.record(&self.path, &message);
    }

    fn placeholder(self) -> Self {
        Input {
            slot: Slot::Placeholder(0),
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
                    Slot::Value(Value::Number(number)) => number.as_f64(),
                    Slot::Value(Value::String(text)) => text.trim().parse::<f64>().ok().filter(|number| number.is_finite()),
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
            Value::Null => visitor.visit_unit(),
            Value::Bool(value) => visitor.visit_bool(*value),
            Value::Number(number) => {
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
            Slot::Placeholder(_) => Some(false),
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
            Slot::Value(Value::String(text)) => Some(text.chars()),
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
            Slot::Value(Value::String(text)) => self.at(visitor.visit_borrowed_str(text)),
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
            Slot::Value(Value::String(text)) => self.at(visitor.visit_borrowed_bytes(text.as_bytes())),
            _ => self.deserialize_seq(visitor),
        }
    }

    fn deserialize_byte_buf<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_bytes(visitor)
    }

    fn deserialize_option<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Value(Value::Null) | Slot::Placeholder(_) => self.at(visitor.visit_none()),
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
            Slot::Value(Value::Object(map)) | Slot::Object(map)
                if map.keys().all(|key| key.parse::<usize>().is_ok()) =>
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
            Slot::Value(Value::Array(_) | Value::Object(_)) | Slot::Object(_) => self.deserialize_seq(visitor),
            Slot::Value(_) => {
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
            Slot::Value(Value::Object(map)) | Slot::Object(map) => {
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
        let (variant, content) = match self.slot {
            Slot::Value(Value::String(variant)) => (variant.as_str(), None),
            Slot::Value(Value::Object(map)) | Slot::Object(map) if map.len() == 1 => {
                let (variant, content) = map.iter().next().expect("one entry");
                (variant.as_str(), Some(Slot::Value(content)))
            }
            Slot::Placeholder(_) => (
                variants.first().copied().unwrap_or_default(),
                Some(Slot::Placeholder(0)),
            ),
            Slot::Value(_) | Slot::Object(_) => {
                self.mismatch(Message::rule("invalid"));
                (
                    variants.first().copied().unwrap_or_default(),
                    Some(Slot::Placeholder(0)),
                )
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

struct Items<'p, 'a, 's, I> {
    parent: &'p Input<'a, 's>,
    items: I,
}

impl<'p, 'a, 's, I> Items<'p, 'a, 's, I> {
    const fn new(parent: &'p Input<'a, 's>, items: I) -> Self {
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
                    Input {
                        slot: Slot::Placeholder(failed.attempt),
                        ..child
                    }
                }
                None => child,
            };
            let path = child.path.clone();
            return seed.deserialize(child).map(Some).map_err(|failure| failure.at(&path));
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
    Map(&'a Map<String, Value>, serde_json::map::Iter<'a>),
    Placeholder,
}

impl<'p, 'a, 's> Fields<'p, 'a, 's> {
    fn new(parent: &'p Input<'a, 's>, map: &'a Map<String, Value>, fields: &'static [&'static str]) -> Self {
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
        seed.deserialize(child).map_err(|failure| failure.at(&path))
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

struct Content<'a, 's>(Option<Input<'a, 's>>);

impl<'a> de::VariantAccess<'a> for Content<'a, '_> {
    type Error = Failure;

    fn unit_variant(self) -> Result<(), Failure> {
        Ok(())
    }

    fn newtype_variant_seed<T: DeserializeSeed<'a>>(self, seed: T) -> Result<T::Value, Failure> {
        self.0
            .map_or_else(|| Err(Failure::new(Kind::Invalid)), |content| seed.deserialize(content))
    }

    fn tuple_variant<V: Visitor<'a>>(self, len: usize, visitor: V) -> Result<V::Value, Failure> {
        self.0.map_or_else(
            || Err(Failure::new(Kind::Invalid)),
            |content| de::Deserializer::deserialize_tuple(content, len, visitor),
        )
    }

    fn struct_variant<V: Visitor<'a>>(self, fields: &'static [&'static str], visitor: V) -> Result<V::Value, Failure> {
        self.0.map_or_else(
            || Err(Failure::new(Kind::Invalid)),
            |content| de::Deserializer::deserialize_struct(content, "", fields, visitor),
        )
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
            Kind::Invalid => Message::rule("invalid"),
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
        let invalid = read::<NewUser>(&json!({ "name": null, "age": 40, "nickname": null })).unwrap_err();

        assert_eq!(errors(&invalid), [("name", "The name field is required.")]);
    }

    #[derive(Debug, PartialEq, Deserialize)]
    struct EditProfile {
        name: Sometimes<String>,
        bio: Sometimes<Option<String>>,
        age: Sometimes<u8>,
        email: String,
    }

    #[test]
    fn a_sometimes_field_tells_a_missing_value_from_null() {
        let profile: EditProfile = read(&json!({ "bio": null, "email": "taylor@laravel.com" })).unwrap();
        assert_eq!(
            profile,
            EditProfile {
                name: Sometimes::Missing,
                bio: Sometimes::Present(None),
                age: Sometimes::Missing,
                email: "taylor@laravel.com".to_owned(),
            }
        );

        let profile: EditProfile =
            read(&json!({ "name": "Taylor", "bio": "Hi", "age": "40", "email": "taylor@laravel.com" })).unwrap();
        assert_eq!(profile.name, Sometimes::Present("Taylor".to_owned()));
        assert_eq!(profile.bio, Sometimes::Present(Some("Hi".to_owned())));
        assert_eq!(profile.age, Sometimes::Present(40));
    }

    #[test]
    fn a_sometimes_field_reports_the_values_the_input_sends() {
        let invalid = read::<EditProfile>(&json!({ "name": null, "age": "forty" })).unwrap_err();

        assert_eq!(
            errors(&invalid),
            [
                ("name", "The name field is required."),
                ("age", "The age field must be an integer."),
                ("email", "The email field is required."),
            ]
        );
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

        let lines = (0..10_000).map(|_| json!({ "sku": "A", "quantity": 1 }));
        let lines: Vec<Value> = lines.chain((0..10).map(|_| json!({}))).collect();

        let invalid = deserialize::<Vec<Line>>(&Value::Array(lines), &[]).unwrap_err();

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
        let mut input = Map::new();
        input.insert("items".to_owned(), Value::Array(vec![json!({}); MAX_READINGS]));
        input.extend((0..100_000).map(|key| (key.to_string(), json!(0))));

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
}
