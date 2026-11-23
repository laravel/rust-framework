//! The middleware that validates signed URLs.

use crate::error::{Error, Result};
use crate::http::{Middleware, Next};
use crate::http::{Request, Response};

/// Rejects requests whose URL isn't [signed](crate::url::signed_route), or whose signature has
/// expired, with a `403 Forbidden`.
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
/// The error is an [`InvalidSignature`](crate::url::InvalidSignature), which says whether the link
/// expired or was never valid. When the link expired, you may render a page that offers a new one.
#[derive(Debug, Clone, Default)]
pub struct ValidateSignature {
    ignore: Vec<String>,
}

impl ValidateSignature {
    /// Validate the whole URL, including every query parameter.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Allow these query parameters to be added or changed, such as the `utm_source` that an email
    /// service adds to links. Your handler can't trust their values. The middleware always
    /// validates `expires`, even when you list it.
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
