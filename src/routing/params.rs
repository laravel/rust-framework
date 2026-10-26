use std::ops::{Deref, DerefMut};

use axum::extract::FromRequestParts;
use http::request::Parts;
use serde::de::DeserializeOwned;

use super::CurrentRoute;
use super::params_de::Parameters;
use crate::error::{Error, abort};

/// Domain and path parameters, parsed into a type, with Laravel Omega's errors.
/// Optional parameters can be `Option` fields in a deserializable struct,
/// or `Option` elements of a tuple, which are `None` when they're absent.
///
/// ```
/// use laravel::routing::Params;
///
/// pub async fn show(Params(id): Params<u64>) -> String {
///     format!("User {id}")
/// }
///
/// pub async fn show_comment(Params((post, comment)): Params<(u64, u64)>) -> String {
///     format!("Comment {comment} on post {post}")
/// }
///
/// // For `/archive/{year}/{month?}`...
/// pub async fn archive(Params((year, month)): Params<(u16, Option<u8>)>) -> String {
///     format!("Archive for {year}, month {month:?}")
/// }
/// ```
///
/// A parameter that doesn't parse, such as `/users/taylor` for a `u64`, is a
/// `404`, since there's no such page. Domain parameters precede path parameters in tuples.
/// Parameters that don't fit the type at all are a mistake in the route, so
/// they're a `500`. Examples are two parameters for one, a struct field the
/// route has no parameter for, or an absent parameter for a tuple element
/// that isn't an `Option`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Params<T>(pub T);

#[derive(Clone)]
pub(crate) struct CapturedParams(pub Vec<(String, String)>);

impl<T, S> FromRequestParts<S> for Params<T>
where
    T: DeserializeOwned + Send,
    S: Send + Sync,
{
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let params = if let Some(captures) = parts.extensions.get::<CapturedParams>() {
            captures.0.as_slice()
        } else if let Some(route) = parts.extensions.get::<CurrentRoute>() {
            route.params()
        } else {
            return Err(Error::msg(500, "`Params` can only be extracted for a route's handler"));
        };

        T::deserialize(Parameters(params)).map(Self).map_err(|error| {
            if error.programmer_error {
                Error::msg(
                    500,
                    format!("the route's parameters don't fit the handler's `Params`: {error}"),
                )
            } else {
                abort(404)
            }
        })
    }
}

impl<T> Deref for Params<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for Params<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}
