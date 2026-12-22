//! The wrapper that binds and reads PostgreSQL arrays.

use std::ops::{Deref, DerefMut};

use serde::{Deserialize, Serialize};

use super::Nullable;
use super::value::Value;

/// A PostgreSQL array, such as a `text[]` or `int4[]` column. A plain `Vec` binds as JSON instead.
///
/// The elements may be any type that a query binds or a column reads as, except another `Array`. Use
/// `Array<Option<T>>` for an array that holds NULLs. PostgreSQL infers the array's type from the
/// column or operator beside it, so cast an array that has neither, as in `unnest({ids}::int8[])`.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// use laravel::db::{self, Array};
///
/// let ids = Array(vec![1, 2, 3]);
/// let tags: Vec<Array<String>> = db::query!("SELECT tags FROM posts WHERE id = ANY({ids})")
///     .select_as()
///     .await?;
/// # Ok(()) }
/// ```
///
/// Other databases have no array columns, so binding or reading an `Array` there returns an error.
#[derive(Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Array<T>(pub Vec<T>);

impl<T> From<Vec<T>> for Array<T> {
    fn from(elements: Vec<T>) -> Self {
        Self(elements)
    }
}

impl<T> Deref for Array<T> {
    type Target = Vec<T>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> DerefMut for Array<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<T> Nullable for Array<T> {
    fn null() -> Value<'static> {
        Value::Array(None)
    }
}

impl<'a, T: Into<Value<'a>>> From<Array<T>> for Value<'a> {
    fn from(array: Array<T>) -> Self {
        Self::Array(Some(array.0.into_iter().map(Into::into).collect()))
    }
}

impl<'a, T> From<&'a Array<T>> for Value<'a>
where
    &'a T: Into<Self>,
{
    fn from(array: &'a Array<T>) -> Self {
        Self::Array(Some(array.0.iter().map(Into::into).collect()))
    }
}

impl<'a, T> From<&&'a Array<T>> for Value<'a>
where
    &'a T: Into<Self>,
{
    fn from(array: &&'a Array<T>) -> Self {
        (*array).into()
    }
}
