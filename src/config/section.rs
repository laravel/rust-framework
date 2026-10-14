//! The application's own config sections, stored by type.

use std::any::type_name;
use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

use axum::extract::FromRequestParts;
use http::request::Parts;

use crate::error::{Error, abort_with};
use crate::http::request::config_of;

use crate::type_map::TypeMap;

/// Config sections, keyed by their type.
pub(super) type Sections = TypeMap;

/// A config section of the application's own, as a handler argument.
///
/// ```
/// use laravel::config::Section;
///
/// pub struct Services {
///     pub stripe_key: String,
/// }
///
/// async fn checkout(services: Section<Services>) -> String {
///     format!("Charging with {}", services.stripe_key)
/// }
/// ```
///
/// Responds with a server error when the section was never
/// [set](super::Config::set).
pub struct Section<T>(Arc<T>);

impl<T> Deref for Section<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> Clone for Section<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T: fmt::Debug> fmt::Debug for Section<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<S, T> FromRequestParts<S> for Section<T>
where
    S: Send + Sync,
    T: Send + Sync + 'static,
{
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        config_of(&parts.extensions)
            .sections
            .shared()
            .map(Section)
            .ok_or_else(|| abort_with(500, missing::<T>()))
    }
}

impl<T: Send + Sync + 'static> crate::container::__Dependency for Section<T> {
    async fn resolve(resolver: &crate::container::Resolver) -> Result<Self, Error> {
        resolver
            .config()
            .sections
            .shared()
            .map(Section)
            .ok_or_else(|| abort_with(500, missing::<T>()))
    }
}

/// Why a section can't be found, and how to add it.
pub(super) fn missing<T>() -> String {
    format!(
        "The config section `{}` isn't set: add it in your config files with `config.set(..)`",
        type_name::<T>()
    )
}
