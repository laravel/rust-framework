//! The scopes that have feature flags without an implementation of their own: a user, and `()`
//! for the application. Only the crate that defines `Authenticatable` can implement a trait for
//! both, so the feature flags, which sit above it, read them through this trait.

use std::future::Future;

use super::Authenticatable;
use crate::Result;
use crate::http::Request;

#[doc(hidden)]
pub trait __FeatureScope: Sized + Send + Sync + 'static {
    /// The scope's type name and ID, or `None` for the application.
    ///
    /// # Panics
    ///
    /// Panics when a user's ID doesn't serialize to JSON.
    fn identity(&self) -> Option<(&'static str, String)>;

    /// The request's scope. `None` is a guest.
    fn of(request: &Request) -> impl Future<Output = Result<Option<Self>>> + Send;
}

impl __FeatureScope for () {
    fn identity(&self) -> Option<(&'static str, String)> {
        None
    }

    async fn of(_request: &Request) -> Result<Option<Self>> {
        Ok(Some(()))
    }
}

impl<U: Authenticatable> __FeatureScope for U {
    fn identity(&self) -> Option<(&'static str, String)> {
        let id = super::id_string(&self.auth_id())
            .unwrap_or_else(|error| panic!("the user's ID doesn't serialize: {error}"));

        Some((std::any::type_name::<U>(), id))
    }

    async fn of(request: &Request) -> Result<Option<Self>> {
        request.user::<U>().await
    }
}
