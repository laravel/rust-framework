//! What a searchable model declares: its index and the role of each marked field.

use serde_json::{Map, Number, Value as Json};

use super::Searchable;
use super::config::Search as Settings;
use crate::Result;
use crate::db::{Value, Vector};
use crate::model::Model;

/// A searchable model's index: its name, its key, and its marked fields, which every engine reads
/// to build its settings.
#[derive(Debug, Clone)]
pub struct Index {
    /// The index's name, with the configured prefix, such as `posts`.
    pub name: String,
    /// The model's struct name, such as `Post`, for messages.
    pub model: &'static str,
    /// The model's key column, which every document holds.
    pub key: &'static str,
    /// The type of the model's key.
    pub key_kind: Kind,
    /// The model's fields marked `#[search(..)]`, in field order.
    pub fields: &'static [Field],
}

impl Index {
    /// The index of `M`, named with the current application's prefix.
    #[must_use]
    pub fn of<M: Searchable>() -> Self {
        Self {
            name: format!("{}{}", Settings::current().prefix, M::__INDEX),
            model: M::META.name,
            key: M::META.key.name(),
            key_kind: M::__KEY,
            fields: M::__FIELDS,
        }
    }

    /// The marked field named `name`.
    #[must_use]
    pub fn field(&self, name: &str) -> Option<&Field> {
        self.fields.iter().find(|field| field.name == name)
    }

    /// Whether the field named `name` may hold no value, as an `Option` does. The key always has
    /// one.
    #[must_use]
    pub fn optional(&self, name: &str) -> bool {
        self.field(name).is_some_and(|field| field.optional)
    }

    /// The field marked `#[search(embedding, dimensions = N)]`, which holds each row's embedding,
    /// and its dimensions.
    #[must_use]
    pub fn embedding(&self) -> Option<(&Field, u32)> {
        self.fields.iter().find_map(|field| match field.kind {
            Kind::Vector { dimensions } => Some((field, dimensions)),
            _ => None,
        })
    }
}

/// A field marked `#[search(..)]`, with the roles its marks give it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    /// The column's name.
    pub name: &'static str,
    /// The type of the field's values, from the field's Rust type.
    pub kind: Kind,
    /// Whether the field's type is an `Option`.
    pub optional: bool,
    /// How a search matches the field as text, or `None` when it doesn't.
    pub text: Option<Text>,
    /// How much a match in this field counts against matches in other text fields. The default is 1.
    pub weight: u32,
    /// Whether a search may filter on the field.
    pub filter: bool,
    /// Whether a search may order by the field.
    pub sort: bool,
}

/// How a search matches a text field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Text {
    /// `#[search]`: the field contains the terms.
    Contains,
    /// `#[search(prefix)]`: the field starts with the terms.
    Prefix,
    /// `#[search(full_text)]`: the field has the terms' words, through a full-text index.
    FullText,
}

/// The type of a field's values in the index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A `String`.
    Text,
    /// A signed or unsigned integer.
    Integer,
    /// An `f32` or `f64`.
    Float,
    /// A `bool`.
    Bool,
    /// A `Timestamp`, stored as Unix seconds.
    Timestamp,
    /// A `Date`, stored as the Unix seconds of its midnight in UTC.
    Date,
    /// A `Uuid` or `Ulid`, stored as text.
    Id,
    /// An `Option<db::Vector>` marked `#[search(embedding, dimensions = N)]`, the row's embedding,
    /// stored as an array of numbers.
    Vector {
        /// How many numbers each embedding has.
        dimensions: u32,
    },
}

/// A document's field values by name, which the macros build.
#[doc(hidden)]
pub type __Values = Map<String, Json>;

/// What `#[model(searchable)]` declares about a model.
#[doc(hidden)]
pub trait __Declared {
    const __INDEX: &'static str;
    const __KEY: Kind;
    const __FIELDS: &'static [Field];
    /// The name of the document struct that builds the model's documents, from whose `From` any
    /// column may feed them.
    const __DOCUMENT: Option<&'static str>;

    /// The values of the marked fields, by column name.
    fn __fields(&self) -> Map<String, Json>;
}

/// What `#[derive(search::Document)]` declares about a document struct.
#[doc(hidden)]
pub trait __Document {
    const __FIELDS: &'static [Field];

    /// The values of the marked fields, by field name.
    fn __fields(&self) -> Map<String, Json>;
}

/// A type that a `#[search(..)]` field may have.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`#[search]` can't index a field of type `{Self}`",
    label = "a field marked `#[search(..)]`",
    note = "a searchable field is a `String`, an integer, a float, a `bool`, a `Timestamp`, a `Date`, a `Uuid`, a `Ulid`, or an `Option` of one; remove the mark from other fields"
)]
pub trait __FieldType {
    const KIND: Kind;
    const OPTIONAL: bool = false;

    /// The value as the index stores it.
    fn __json(&self) -> Json;
}

macro_rules! kinds {
    ($($kind:ident: $($ty:ty),* => $json:expr;)*) => { $($(
        impl __FieldType for $ty {
            const KIND: Kind = Kind::$kind;

            fn __json(&self) -> Json {
                let json: fn(&$ty) -> Json = $json;
                json(self)
            }
        }
    )*)* };
}

kinds! {
    Text: String => |text| Json::String(text.clone());
    Integer: i8, i16, i32, i64, u8, u16, u32, u64 => |number| Json::Number((*number).into());
    Float: f32 => |number| Number::from_f64(f64::from(*number)).map_or(Json::Null, Json::Number);
    Float: f64 => |number| Number::from_f64(*number).map_or(Json::Null, Json::Number);
    Bool: bool => |value| Json::Bool(*value);
    Timestamp: jiff::Timestamp => |time| json(&Value::Timestamp(Some(*time)));
    Date: jiff::civil::Date => |date| json(&Value::Date(Some(*date)));
    Id: uuid::Uuid => |id| Json::String(id.to_string());
    Id: ulid::Ulid => |id| Json::String(id.to_string());
}

impl<T: __FieldType> __FieldType for Option<T> {
    const KIND: Kind = T::KIND;
    const OPTIONAL: bool = true;

    fn __json(&self) -> Json {
        self.as_ref().map_or(Json::Null, T::__json)
    }
}

/// The type of a field marked `#[search(embedding, dimensions = N)]`.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`#[search(embedding)]` stores the row's embedding, and `{Self}` isn't an `Option<db::Vector>`",
    label = "a field marked `#[search(embedding, dimensions = N)]`",
    note = "mark an `Option<db::Vector>` field, which is `None` until the row is embedded"
)]
pub trait __Embedding {
    /// The embedding as the index stores it: an array of numbers, or `null`.
    fn __json(&self) -> Json;
}

impl __Embedding for Option<Vector> {
    fn __json(&self) -> Json {
        self.as_deref().map_or(Json::Null, vector_json)
    }
}

/// An embedding as an array of JSON numbers.
pub(crate) fn vector_json(vector: &[f32]) -> Json {
    Json::Array(
        vector
            .iter()
            .map(|number| Number::from_f64(f64::from(*number)).map_or(Json::Null, Json::Number))
            .collect(),
    )
}

/// The embedding that a document holds, or `None` when it holds `null`.
pub(crate) fn json_vector(json: &Json) -> Option<Vector> {
    let Json::Array(numbers) = json else {
        return None;
    };
    #[expect(clippy::cast_possible_truncation, reason = "the index stores each `f32` as an `f64`")]
    let vector: Vec<f32> = numbers
        .iter()
        .map(|number| number.as_f64().unwrap_or_default() as f32)
        .collect();

    Some(vector.into())
}

/// A type that `#[search]`, `#[search(prefix)]`, and `#[search(full_text)]` match as text.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`#[search]` matches text, and `{Self}` isn't text",
    label = "a field marked to match as text",
    note = "match a `String` field as text, or mark a field of another type `#[search(filter)]` or `#[search(sort)]`"
)]
pub trait __Text {}

impl __Text for String {}

impl<T: __Text> __Text for Option<T> {}

/// Fails to compile unless `T` is text, for a field that a search matches as text.
#[doc(hidden)]
pub const fn __text<T: __Text>() {}

/// The type of a search document's field marked to match as text: text, or a key type, which the
/// model checks is its key with [`__document_key`].
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`#[search]` matches text, and `{Self}` isn't a `String` or a key",
    label = "a field marked to match as text",
    note = "match a `String` field or the model's key as text, or mark a field of another type `#[search(filter)]` or \
            `#[search(sort)]`"
)]
pub trait __DocumentText {}

impl<T: __Text> __DocumentText for T {}

macro_rules! document_keys {
    ($($ty:ty),*) => { $(impl __DocumentText for $ty {})* };
}

document_keys!(i32, i64, u32, u64, uuid::Uuid, ulid::Ulid);

/// Fails to compile unless `T` is text or a key type, for a search document's field that a
/// search matches as text.
#[doc(hidden)]
pub const fn __document_text<T: __DocumentText>() {}

/// Panics, at compile time, when a search document marks a field that isn't text to match as text,
/// and the field isn't named `key`, the model's key.
#[doc(hidden)]
pub const fn __document_key(fields: &[Field], key: &str) {
    let mut i = 0;
    while i < fields.len() {
        let field = &fields[i];
        if field.text.is_some() && !matches!(field.kind, Kind::Text) && !same(field.name.as_bytes(), key.as_bytes()) {
            panic!(
                "a search document matches only `String` fields and the model's key as text; name the key's field \
                 after the model's key, or mark the field `#[search(filter)]` or `#[search(sort)]`"
            );
        }
        i += 1;
    }
}

/// A search document's `fields` followed by the model's `embedding` field, for a model with both.
///
/// # Panics
///
/// Panics, at compile time, when `N` isn't one more than the number of `fields`, or when the
/// document has a field with the embedding's name.
#[doc(hidden)]
#[must_use]
pub const fn __with_embedding<const N: usize>(fields: &[Field], embedding: Field) -> [Field; N] {
    assert!(
        N == fields.len() + 1,
        "one slot for each document field and the embedding"
    );
    let mut all = [embedding; N];
    let mut position = 0;
    while position < fields.len() {
        assert!(
            !same(fields[position].name.as_bytes(), embedding.name.as_bytes()),
            "the search document has a field with the name of the model's embedding field; rename one of them"
        );
        all[position] = fields[position];
        position += 1;
    }

    all
}

const fn same(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut position = 0;
    while position < left.len() {
        if left[position] != right[position] {
            return false;
        }
        position += 1;
    }

    true
}

/// A model's row as an index stores it: the key, and each marked field's value by its column
/// name. Times are Unix seconds, and UUIDs and ULIDs are text.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Document {
    /// The model's key, such as `5` or a UUID's text.
    pub key: Json,
    /// The marked fields' values, by column name. It holds the key's column too when the key is
    /// marked.
    pub fields: Map<String, Json>,
}

impl Document {
    pub(crate) fn of<M: Searchable>(model: &M) -> Result<Self> {
        Ok(Self {
            key: key_json::<M>(M::META.key.get(model))?,
            fields: model.__fields(),
        })
    }

    /// The value of the column `name`, which may be the key.
    pub(crate) fn get(&self, key: &str, name: &str) -> Option<&Json> {
        if name == key {
            Some(&self.key)
        } else {
            self.fields.get(name)
        }
    }
}

pub(crate) fn key_json<M: Model>(key: &M::Key) -> Result<Json> {
    Ok(serde_json::to_value(key)?)
}

/// A database value of a marked field as an index stores it. Times are Unix seconds, and IDs are
/// text.
pub(crate) fn json(value: &Value<'_>) -> Json {
    fn number<T: Into<Number>>(value: Option<T>) -> Json {
        value.map_or(Json::Null, |value| Json::Number(value.into()))
    }
    fn text(value: Option<impl ToString>) -> Json {
        value.map_or(Json::Null, |value| Json::String(value.to_string()))
    }

    match value {
        Value::Boolean(value) => value.map_or(Json::Null, Json::Bool),
        Value::SmallInteger(value) => number(*value),
        Value::Integer(value) => number(*value),
        Value::BigInteger(value) => number(*value),
        Value::UnsignedInteger(value) => number(*value),
        Value::Real(value) => value
            .and_then(|value| Number::from_f64(f64::from(value)))
            .map_or(Json::Null, Json::Number),
        Value::Double(value) => value.and_then(Number::from_f64).map_or(Json::Null, Json::Number),
        Value::Text(value) => text(value.as_deref()),
        Value::Timestamp(value) => number(value.map(|time| time.as_second())),
        Value::Date(value) => number(value.and_then(|date| {
            date.to_zoned_datetime(jiff::tz::TimeZone::UTC)
                .ok()
                .map(|midnight| midnight.timestamp().as_second())
        })),
        Value::Uuid(value) => text(*value),
        Value::Ulid(value) => text(*value),
        // `__FieldType` admits only the types above...
        _ => Json::Null,
    }
}
