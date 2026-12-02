//! Array columns: native arrays on PostgreSQL, JSON arrays elsewhere.

use std::borrow::Cow;
use std::ops::{Deref, DerefMut};

use serde::Serialize;
use serde::de::DeserializeOwned;
use sqlx::Row as _;
use uuid::Uuid;

use crate::Result;

use super::super::Json;
use super::AnyRow;
use super::row::{Decode, native};
use super::value::{Nullable, Value};

/// An array column, such as PostgreSQL's `text[]` or `bigint[]`.
///
/// On PostgreSQL, an `Array` binds and reads as a native array, so raw SQL can use array operators such as
/// `= ANY(..)`. MySQL and SQLite have no array columns, so there it's a JSON array, like a `Vec` in a JSON column.
/// (A plain `Vec<T>` always binds as JSON.)
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// use laravel::db::{self, Array};
///
/// let tags = Array(vec!["rust".to_string(), "laravel".to_string()]);
/// db::query!("INSERT INTO posts (title, tags) VALUES ('Hello', {tags})").insert().await?;
///
/// let wanted = Array(vec!["rust".to_string()]);
/// let rows = db::query!("SELECT title FROM posts WHERE tags && {wanted}").select().await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct Array<T>(pub Vec<T>);

impl<T> Deref for Array<T> {
    type Target = Vec<T>;

    fn deref(&self) -> &Vec<T> {
        &self.0
    }
}

impl<T> DerefMut for Array<T> {
    fn deref_mut(&mut self) -> &mut Vec<T> {
        &mut self.0
    }
}

impl<T> From<Vec<T>> for Array<T> {
    fn from(values: Vec<T>) -> Self {
        Self(values)
    }
}

impl<T> From<Array<T>> for Vec<T> {
    fn from(array: Array<T>) -> Self {
        array.0
    }
}

impl<T> FromIterator<T> for Array<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        Self(iter.into_iter().collect())
    }
}

impl<T> IntoIterator for Array<T> {
    type Item = T;
    type IntoIter = std::vec::IntoIter<T>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl<'a, T> IntoIterator for &'a Array<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

/// The values of an array as a query binds them, or the typed NULL of its element type.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ArrayValue<'a> {
    /// `boolean[]`.
    Boolean(Option<Cow<'a, [bool]>>),
    /// `smallint[]`.
    SmallInteger(Option<Cow<'a, [i16]>>),
    /// `integer[]`.
    Integer(Option<Cow<'a, [i32]>>),
    /// `bigint[]`.
    BigInteger(Option<Cow<'a, [i64]>>),
    /// `double precision[]`.
    Double(Option<Cow<'a, [f64]>>),
    /// `text[]`.
    Text(Option<Cow<'a, [String]>>),
    /// `uuid[]`.
    Uuid(Option<Cow<'a, [Uuid]>>),
}

impl ArrayValue<'_> {
    pub(crate) fn into_owned(self) -> ArrayValue<'static> {
        fn owned<T: Clone>(values: Option<Cow<'_, [T]>>) -> Option<Cow<'static, [T]>> {
            values.map(|values| Cow::Owned(values.into_owned()))
        }
        match self {
            Self::Boolean(values) => ArrayValue::Boolean(owned(values)),
            Self::SmallInteger(values) => ArrayValue::SmallInteger(owned(values)),
            Self::Integer(values) => ArrayValue::Integer(owned(values)),
            Self::BigInteger(values) => ArrayValue::BigInteger(owned(values)),
            Self::Double(values) => ArrayValue::Double(owned(values)),
            Self::Text(values) => ArrayValue::Text(owned(values)),
            Self::Uuid(values) => ArrayValue::Uuid(owned(values)),
        }
    }

    pub(crate) const fn is_null(&self) -> bool {
        match self {
            Self::Boolean(values) => values.is_none(),
            Self::SmallInteger(values) => values.is_none(),
            Self::Integer(values) => values.is_none(),
            Self::BigInteger(values) => values.is_none(),
            Self::Double(values) => values.is_none(),
            Self::Text(values) => values.is_none(),
            Self::Uuid(values) => values.is_none(),
        }
    }

    /// The array as JSON: what MySQL and SQLite store.
    pub(crate) fn to_json(&self) -> serde_json::Result<serde_json::Value> {
        match self {
            Self::Boolean(values) => serde_json::to_value(values),
            Self::SmallInteger(values) => serde_json::to_value(values),
            Self::Integer(values) => serde_json::to_value(values),
            Self::BigInteger(values) => serde_json::to_value(values),
            Self::Double(values) => serde_json::to_value(values),
            Self::Text(values) => serde_json::to_value(values),
            Self::Uuid(values) => serde_json::to_value(values),
        }
    }
}

/// A type an [`Array`] can hold: `bool`, `i16`, `i32`, `i64`, `f64`, `String`, or `Uuid`.
pub trait ArrayElement: Clone + Serialize + DeserializeOwned + Send + Sync + 'static {
    #[doc(hidden)]
    fn __values(values: Option<&[Self]>) -> ArrayValue<'_>;

    #[doc(hidden)]
    #[cfg(feature = "database-postgres")]
    fn __decode_postgres(row: &sqlx::postgres::PgRow, index: usize) -> Result<Vec<Self>>;
}

macro_rules! element {
    ($($type:ty => $variant:ident),+ $(,)?) => { $(
        impl ArrayElement for $type {
            fn __values(values: Option<&[Self]>) -> ArrayValue<'_> {
                ArrayValue::$variant(values.map(Cow::Borrowed))
            }

            #[cfg(feature = "database-postgres")]
            fn __decode_postgres(row: &sqlx::postgres::PgRow, index: usize) -> Result<Vec<Self>> {
                row.try_get::<Vec<Self>, _>(index).map_err(native)
            }
        }
    )+ };
}

element!(bool => Boolean, i16 => SmallInteger, i32 => Integer, i64 => BigInteger, f64 => Double, String => Text, Uuid => Uuid);

impl<T: ArrayElement> Nullable for Array<T> {
    fn null() -> Value<'static> {
        Value::Array(T::__values(None).into_owned())
    }
}

impl<T: ArrayElement> From<Array<T>> for Value<'_> {
    fn from(array: Array<T>) -> Self {
        Value::Array(T::__values(Some(&array.0)).into_owned())
    }
}

impl<'a, T: ArrayElement> From<&'a Array<T>> for Value<'a> {
    fn from(array: &'a Array<T>) -> Self {
        Value::Array(T::__values(Some(&array.0)))
    }
}

impl<'a, T: ArrayElement> From<&&'a Array<T>> for Value<'a> {
    fn from(array: &&'a Array<T>) -> Self {
        (*array).into()
    }
}

/// A native array on PostgreSQL, and a JSON array on MySQL and SQLite.
impl<T: ArrayElement> Decode for Array<T> {
    fn decode(row: &AnyRow, index: usize) -> Result<Self> {
        match row {
            #[cfg(feature = "database-postgres")]
            AnyRow::Postgres(row) => T::__decode_postgres(row, index).map(Self),
            #[allow(unreachable_patterns)]
            _ => Json::<Vec<T>>::decode(row, index).map(|json| Self(json.0)),
        }
    }
}
