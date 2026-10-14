//! Route parameters, as a handler argument.

use std::ops::{Deref, DerefMut};

use axum::extract::rejection::RawPathParamsRejection;
use axum::extract::{FromRequestParts, RawPathParams};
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
/// `404`: there's no such page. Domain parameters precede path parameters in tuples.
/// Parameters that don't fit the type at all, such as two for one, a
/// struct field the route has no parameter for, or an absent parameter
/// for a tuple element that isn't an `Option`, are a mistake in the route,
/// so they're a `500`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Params<T>(pub T);

impl<T, S> FromRequestParts<S> for Params<T>
where
    T: DeserializeOwned + Send,
    S: Send + Sync,
{
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        // A value that isn't UTF-8 can't be any type's, so there's no such page...
        if let Err(RawPathParamsRejection::InvalidUtf8InPathParam(_)) =
            RawPathParams::from_request_parts(parts, state).await
        {
            return Err(abort(404));
        }
        let Some(route) = parts.extensions.get::<CurrentRoute>() else {
            return Err(Error::msg(500, "`Params` can only be extracted for a route's handler"));
        };

        T::deserialize(Parameters(route.params())).map(Self).map_err(|error| {
            if error.programmer_error {
                Error::msg(
                    500,
                    format!("The route's parameters don't fit the handler's `Params`: {error}"),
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
