//! Binding and decoding [`PasswordHash`] as text.

use std::borrow::Cow;

use sqlx::encode::IsNull;
use sqlx::error::BoxDynError;

use super::PasswordHash;
use crate::db::{AnyRow, Value};

impl crate::db::__Nullable for PasswordHash {
    fn null() -> Value<'static> {
        Value::Text(None)
    }
}

impl From<PasswordHash> for Value<'_> {
    fn from(hash: PasswordHash) -> Self {
        Self::Text(Some(Cow::Owned(hash.0)))
    }
}

impl<'a> From<&'a PasswordHash> for Value<'a> {
    fn from(hash: &'a PasswordHash) -> Self {
        Self::Text(Some(Cow::Borrowed(&hash.0)))
    }
}

impl<'a> From<&&'a PasswordHash> for Value<'a> {
    fn from(hash: &&'a PasswordHash) -> Self {
        (*hash).into()
    }
}

impl crate::db::__DecodeSealed for PasswordHash {}

impl crate::db::Decode for PasswordHash {
    fn decode(row: &AnyRow, index: usize) -> crate::Result<Self> {
        String::decode(row, index).map(Self)
    }
}

impl<DB: sqlx::Database> sqlx::Type<DB> for PasswordHash
where
    String: sqlx::Type<DB>,
{
    fn type_info() -> DB::TypeInfo {
        <String as sqlx::Type<DB>>::type_info()
    }

    fn compatible(ty: &DB::TypeInfo) -> bool {
        <String as sqlx::Type<DB>>::compatible(ty)
    }
}

impl<'q, DB: sqlx::Database> sqlx::Encode<'q, DB> for PasswordHash
where
    String: sqlx::Encode<'q, DB>,
{
    fn encode_by_ref(&self, buffer: &mut DB::ArgumentBuffer) -> Result<IsNull, BoxDynError> {
        self.0.encode_by_ref(buffer)
    }
}

impl<'r, DB: sqlx::Database> sqlx::Decode<'r, DB> for PasswordHash
where
    String: sqlx::Decode<'r, DB>,
{
    fn decode(value: DB::ValueRef<'r>) -> Result<Self, BoxDynError> {
        String::decode(value).map(Self)
    }
}
