use std::sync::Arc;

use serde::{Serialize, Serializer};
use sqlx::types::Json;

use super::Value;
use super::value::Nullable;

/// A serializable element whose collections bind as JSON instead of binary bytes.
/// Implemented by `#[derive(db::Json)]` for custom types. `u8` is deliberately excluded.
pub trait JsonElement: Serialize {}

macro_rules! elements {
    ($($type:ty),+ $(,)?) => { $(impl JsonElement for $type {})+ };
}

elements!(
    bool,
    i8,
    i16,
    i32,
    i64,
    u16,
    u32,
    u64,
    usize,
    f32,
    f64,
    String,
    str,
    serde_json::Value,
    crate::numeric::Decimal,
    super::super::Uuid,
    super::super::Ulid,
    std::net::IpAddr,
    std::net::Ipv4Addr,
    std::net::Ipv6Addr
);

impl<T: JsonElement + ?Sized> JsonElement for &T {}
impl<T: Serialize> JsonElement for Option<T> {}
impl<T: Serialize> JsonElement for Vec<T> {}
impl<T: Serialize> JsonElement for [T] {}
impl<T: Serialize, const N: usize> JsonElement for [T; N] where [T; N]: Serialize {}

macro_rules! collection {
    ($type:ty $(, const $n:ident: usize)?) => {
        impl<T: JsonElement $(, const $n: usize)?> Nullable for $type where $type: Serialize {
            fn null() -> Value<'static> { Value::Json(None) }
        }
        impl<T: JsonElement $(, const $n: usize)?> From<&$type> for Value<'_> where $type: Serialize {
            fn from(value: &$type) -> Self { Self::json(value) }
        }
        impl<T: JsonElement $(, const $n: usize)?> From<&&$type> for Value<'_> where $type: Serialize {
            fn from(value: &&$type) -> Self { Self::json(*value) }
        }
    };
}

collection!(Vec<T>);
collection!([T]);
collection!([T; N], const N: usize);

impl<T: JsonElement> From<Vec<T>> for Value<'_> {
    fn from(value: Vec<T>) -> Self {
        Self::json(value)
    }
}

impl<T: JsonElement, const N: usize> From<[T; N]> for Value<'_>
where
    [T; N]: Serialize,
{
    fn from(value: [T; N]) -> Self {
        Self::json(value)
    }
}

impl Nullable for serde_json::Value {
    fn null() -> Value<'static> {
        Value::Json(None)
    }
}

impl From<serde_json::Value> for Value<'_> {
    fn from(value: serde_json::Value) -> Self {
        Self::Json(Some(Ok(value)))
    }
}

impl From<&serde_json::Value> for Value<'_> {
    fn from(value: &serde_json::Value) -> Self {
        Self::Json(Some(Ok(value.clone())))
    }
}

impl From<&&serde_json::Value> for Value<'_> {
    fn from(value: &&serde_json::Value) -> Self {
        Self::Json(Some(Ok((*value).clone())))
    }
}

impl<T: Serialize> Nullable for Json<T> {
    fn null() -> Value<'static> {
        Value::Json(None)
    }
}

impl<T: Serialize> From<Json<T>> for Value<'_> {
    fn from(value: Json<T>) -> Self {
        Self::json(value.0)
    }
}

impl<T: Serialize> From<&Json<T>> for Value<'_> {
    fn from(value: &Json<T>) -> Self {
        Self::json(&value.0)
    }
}

impl<T: Serialize> From<&&Json<T>> for Value<'_> {
    fn from(value: &&Json<T>) -> Self {
        Self::json(&value.0)
    }
}

#[derive(Debug)]
pub(super) struct JsonArgument(pub Result<serde_json::Value, Arc<serde_json::Error>>);

impl Serialize for JsonArgument {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match &self.0 {
            Ok(value) => value.serialize(serializer),
            Err(error) => Err(serde::ser::Error::custom(error)),
        }
    }
}
