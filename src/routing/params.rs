//! Route parameters, as a handler argument.

use std::ops::{Deref, DerefMut};

use axum::extract::FromRequestParts;
use axum::extract::path::ErrorKind;
use axum::extract::rejection::PathRejection;
use http::request::Parts;
use serde::de::DeserializeOwned;

use crate::error::{Error, abort};

/// Domain and path parameters, parsed into a type, with Laravel Omega's errors.
/// Optional parameters can be `Option` fields in a deserializable struct.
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
/// ```
///
/// A parameter that doesn't parse, such as `/users/taylor` for a `u64`, is a
/// `404`, as when a route's constraint doesn't match in PHP Laravel: there's
/// no such page. Domain parameters precede path parameters in tuples.
/// Parameters that don't fit the type at all, such as two for
/// one, are a mistake in the route, so they're a `500`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Params<T>(pub T);

impl<T, S> FromRequestParts<S> for Params<T>
where
    T: DeserializeOwned + Send,
    S: Send + Sync,
{
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        if let Some(route) = parts.extensions.get::<super::CurrentRoute>()
            && (route.domain().is_some() || route.uri().contains('?'))
        {
            if let Err(axum::extract::rejection::RawPathParamsRejection::InvalidUtf8InPathParam(_)) =
                axum::extract::RawPathParams::from_request_parts(parts, state).await
            {
                return Err(abort(404));
            }
            let route = parts.extensions.get::<super::CurrentRoute>().expect("route context");
            return T::deserialize(super::params_de::Parameters(route.params()))
                .map(Self)
                .map_err(|error| {
                    if error.programmer_error {
                        Error::msg(
                            500,
                            format!("The route's parameters don't fit the handler's `Params`: {error}"),
                        )
                    } else {
                        abort(404)
                    }
                });
        }
        match axum::extract::Path::<T>::from_request_parts(parts, state).await {
            Ok(axum::extract::Path(value)) => Ok(Self(value)),
            Err(PathRejection::FailedToDeserializePathParams(error)) => match error.kind() {
                ErrorKind::WrongNumberOfParameters { .. } | ErrorKind::UnsupportedType { .. } => Err(Error::msg(
                    500,
                    format!("The route's parameters don't fit the handler's `Params`: {error}"),
                )),
                _ => Err(abort(404)),
            },
            Err(rejection) => Err(Error::msg(500, rejection.body_text())),
        }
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
