use std::ops::{Deref, DerefMut};

use crate::http::{IntoResponse, Response};
use axum::body::Body;
use axum::extract::FromRequest;
use http::{HeaderValue, StatusCode, header};
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::Request;
use crate::error::{Error, Result};

/// JSON: a request body deserialized into `T`, or a response serialized from one.
///
/// As a handler argument, it reads the body, so it must be the last argument:
///
/// ```no_run
/// use laravel::http::Json;
/// # #[derive(serde::Deserialize, serde::Serialize)] struct Post { title: String }
///
/// async fn store(Json(post): Json<Post>) -> Json<Post> {
///     // Store the post...
///     Json(post)
/// }
/// ```
///
/// A body that isn't JSON is a `400`, and a request whose `Content-Type` isn't JSON is a
/// `415`. A body over its [`LimitBody`](crate::http::middleware::LimitBody) is a `413`. JSON
/// that doesn't fit `T` is an [`InvalidInput`](crate::validation::InvalidInput) `422` that
/// names each wrong field. The error handler renders each of them, as it does any error.
///
/// As a response, a value that can't be serialized, such as a map with keys that aren't
/// strings, is a reported `500`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[must_use = "a response does nothing unless it's returned"]
pub struct Json<T>(pub T);

impl<T> Deref for Json<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for Json<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T> From<T> for Json<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Json<T> {
    type Rejection = Error;

    async fn from_request(request: http::Request<Body>, _state: &S) -> Result<Self> {
        let mut request = Request::from_http(request);
        if request.body_kind() != super::request::BodyKind::Json {
            return Err(crate::abort_with(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "The request body must be JSON, with a `Content-Type` of `application/json`.",
            ));
        }

        request.load_input().await?;
        request.json().map(Self)
    }
}

impl<T: Serialize> IntoResponse for Json<T> {
    fn into_response(self) -> Response {
        match serde_json::to_vec(&self.0) {
            Ok(body) => (
                [(header::CONTENT_TYPE, HeaderValue::from_static("application/json"))],
                body,
            )
                .into_response(),
            Err(error) => Error::new(StatusCode::INTERNAL_SERVER_ERROR, error).into_response(),
        }
    }
}
