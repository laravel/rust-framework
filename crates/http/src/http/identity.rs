//! The request's user, for code that doesn't know the user's type and sits below authentication:
//! [`Throttle`](super::middleware::Throttle) counts each user's requests, and the `current_password` validation
//! rule checks the user's password.

use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::Request;
use crate::container::Services;
use crate::error::Result;
use crate::hash::Password;

/// Answers questions about the request's user. Authentication implements it, and the application binds that
/// implementation in the container.
pub trait Identify: Send + Sync + 'static {
    /// The user's type and ID, for code that counts each user, or `None` for a guest. Users of different types
    /// with the same ID get different keys.
    fn user_key<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<Option<String>>>;

    /// Whether the password is the request's user's.
    fn check_password<'a>(&'a self, request: &'a Request, password: &'a Password) -> BoxFuture<'a, Result<bool>>;
}

/// The request's user's key. See [`Identify::user_key`].
pub(crate) async fn user_key(request: &Request) -> Result<Option<String>> {
    identify(request).await?.user_key(request).await
}

/// Whether the password is the request's user's. See [`Identify::check_password`].
pub(crate) async fn check_password(request: &Request, password: &Password) -> Result<bool> {
    identify(request).await?.check_password(request, password).await
}

async fn identify(request: &Request) -> Result<Arc<dyn Identify>> {
    request
        .extension::<Services>()
        .ok_or_else(|| crate::error::fail("authentication needs the application's services"))?
        .resolve::<dyn Identify>()
        .await
}
