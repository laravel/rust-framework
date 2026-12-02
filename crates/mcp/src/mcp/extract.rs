//! Running Laravel extractors, input validation, and route-model binding for MCP handlers.

use std::future::Future;

use axum::extract::FromRequestParts;
use axum::response::IntoResponse;
use futures_util::future::BoxFuture;
use http::request::Parts;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::errors::report::PendingError;
use crate::routing::{__Parameter, RouteModel, parse_params};
use crate::validation::{Valid, ValidatesRequest};
use crate::{Error, Result};

pub(crate) fn rejected(rejection: impl IntoResponse) -> Error {
    let mut response = rejection.into_response();
    if let Some(PendingError(error)) = response.extensions_mut().remove::<PendingError>() {
        return error;
    }
    crate::abort(response.status())
}

#[doc(hidden)]
pub async fn __extract<T: FromRequestParts<()>>(parts: &mut Parts) -> Result<T> {
    T::from_request_parts(parts, &()).await.map_err(rejected)
}

#[doc(hidden)]
pub async fn __input<T: DeserializeOwned + ValidatesRequest + Send>(parts: &Parts, arguments: Value) -> Result<T> {
    let request = crate::http::Request::__with_input(parts.clone(), arguments);
    Ok(request.validate::<T>().await?)
}

#[doc(hidden)]
pub async fn __valid<T: DeserializeOwned + ValidatesRequest + Send>(
    parts: &Parts,
    arguments: Value,
) -> Result<Valid<T>> {
    __input(parts, arguments).await.map(Valid)
}

/// A handler's return value: the value itself, or a `laravel::Result` of it.
pub trait IntoOutcome<O> {
    #[doc(hidden)]
    fn __into_outcome(self) -> Result<O>;
}

impl<O> IntoOutcome<O> for O {
    fn __into_outcome(self) -> Result<O> {
        Ok(self)
    }
}

impl<O> IntoOutcome<O> for Result<O> {
    fn __into_outcome(self) -> Result<O> {
        self
    }
}

/// An async function whose arguments are extractors, returning `O` or `laravel::Result<O>`.
pub trait Extracts<T, O>: Clone + Send + Sync + 'static {
    #[doc(hidden)]
    fn __call(&self, parts: Parts) -> BoxFuture<'static, Result<O>>;
}

/// An async completion function: the value typed so far, followed by extractors.
pub trait Completes<T>: Clone + Send + Sync + 'static {
    #[doc(hidden)]
    fn __call(&self, parts: Parts, value: String) -> BoxFuture<'static, Result<super::Completion>>;
}

macro_rules! impl_extractors {
    ($($arg:ident),*) => {
        #[allow(non_snake_case, unused_mut, unused_variables)]
        impl<F, Fut, O, $($arg,)*> Extracts<($($arg,)*), O> for F
        where
            F: Fn($($arg),*) -> Fut + Clone + Send + Sync + 'static,
            Fut: Future + Send + 'static,
            Fut::Output: IntoOutcome<O>,
            O: Send + 'static,
            $($arg: FromRequestParts<()> + Send + 'static,)*
        {
            fn __call(&self, mut parts: Parts) -> BoxFuture<'static, Result<O>> {
                let f = self.clone();
                Box::pin(async move {
                    $(let $arg = __extract::<$arg>(&mut parts).await?;)*
                    f($($arg),*).await.__into_outcome()
                })
            }
        }

        #[allow(non_snake_case, unused_mut, unused_variables)]
        impl<F, Fut, $($arg,)*> Completes<($($arg,)*)> for F
        where
            F: Fn(String, $($arg),*) -> Fut + Clone + Send + Sync + 'static,
            Fut: Future + Send + 'static,
            Fut::Output: IntoOutcome<super::Completion>,
            $($arg: FromRequestParts<()> + Send + 'static,)*
        {
            fn __call(&self, mut parts: Parts, value: String) -> BoxFuture<'static, Result<super::Completion>> {
                let f = self.clone();
                Box::pin(async move {
                    $(let $arg = __extract::<$arg>(&mut parts).await?;)*
                    f(value, $($arg),*).await.__into_outcome()
                })
            }
        }
    };
}

impl_extractors!();
impl_extractors!(A1);
impl_extractors!(A1, A2);
impl_extractors!(A1, A2, A3);
impl_extractors!(A1, A2, A3, A4);
impl_extractors!(A1, A2, A3, A4, A5);
impl_extractors!(A1, A2, A3, A4, A5, A6);
impl_extractors!(A1, A2, A3, A4, A5, A6, A7);
impl_extractors!(A1, A2, A3, A4, A5, A6, A7, A8);

/// Autoref helper that binds a URI template variable as a [`RouteModel`] when implemented, or
/// parses it via Laravel's route-parameter deserializer otherwise.
#[doc(hidden)]
#[derive(Debug)]
pub struct __Bind<T>(std::marker::PhantomData<T>);

impl<T> __Bind<T> {
    #[must_use]
    pub const fn new() -> Self {
        Self(std::marker::PhantomData)
    }
}

impl<T> Default for __Bind<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[doc(hidden)]
pub trait __BindModel<T> {
    fn __bind(
        &self,
        name: &'static str,
        value: String,
        field: Option<&'static str>,
    ) -> BoxFuture<'static, Result<T>>;
}

impl<T: RouteModel> __BindModel<T> for &&__Bind<T> {
    fn __bind(
        &self,
        name: &'static str,
        value: String,
        field: Option<&'static str>,
    ) -> BoxFuture<'static, Result<T>> {
        Box::pin(async move {
            let param = __Parameter {
                name: name.to_owned(),
                value: value.clone(),
                field: field.map(str::to_owned),
            };
            T::__find_in_route(&param, &[])
                .await?
                .ok_or_else(|| crate::abort_with(404, format!("`{value}` was not found.")))
        })
    }
}

#[doc(hidden)]
pub trait __BindValue<T> {
    fn __bind(
        &self,
        name: &'static str,
        value: String,
        field: Option<&'static str>,
    ) -> BoxFuture<'static, Result<T>>;
}

impl<T: DeserializeOwned + Send + 'static> __BindValue<T> for &__Bind<T> {
    fn __bind(
        &self,
        name: &'static str,
        value: String,
        _field: Option<&'static str>,
    ) -> BoxFuture<'static, Result<T>> {
        Box::pin(async move {
            parse_params(&[(name.to_owned(), value.clone())], |error| {
                format!("the `{name}` variable `{value}` is invalid: {error}")
            })
        })
    }
}

pub(crate) async fn allowed(when: Option<&super::primitives::When>, parts: &Parts) -> Result<bool> {
    match when {
        Some(when) => when(parts.clone()).await,
        None => Ok(true),
    }
}
