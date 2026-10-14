//! Validation of absolute signed URLs.

use super::{Middleware, Next};
use crate::error::{Error, Result};
use crate::http::{Request, Response};

/// Rejects requests whose URL isn't [signed](crate::url::signed_route), or whose
/// signature has expired, with a `403 Forbidden`.
///
/// ```
/// # use laravel::routing::Router;
/// use laravel::http::middleware::ValidateSignature;
///
/// # async fn unsubscribe() {}
/// # fn routes(route: &mut Router) {
/// route.get("/unsubscribe/{user}", unsubscribe).middleware(ValidateSignature::new());
/// # }
/// ```
///
/// The error is an [`InvalidSignature`](crate::url::InvalidSignature),
/// which says whether the link was expired or never valid, so you can
/// render a page offering a new link for the first.
#[derive(Debug, Clone, Default)]
pub struct ValidateSignature {
    ignore: Vec<String>,
}

impl ValidateSignature {
    /// Validate the whole URL.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Let these query parameters be added or changed, such as the
    /// `utm_source` an email service adds to links. Your handler can't trust
    /// them. `expires` is always validated.
    #[must_use]
    pub fn ignore<I, S>(mut self, parameters: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.ignore.extend(parameters.into_iter().map(Into::into));
        self
    }
}

impl Middleware for ValidateSignature {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        request
            .validate_signature(&self.ignore)
            .map_err(|invalid| Error::new(403, invalid))?;

        Ok(next.run(request).await)
    }
}
