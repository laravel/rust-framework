//! The middleware that validates signed URLs.

use crate::error::{Error, Result};
use crate::http::{Middleware, Next};
use crate::http::{Request, Response};
use crate::routing::signed::Signed;

/// Rejects requests whose URL isn't [signed](crate::url::signed_route), or whose signature has
/// expired, with a `403 Forbidden`.
///
/// ```
/// # use laravel::routing::Router;
/// use laravel::http::middleware::ValidateSignature;
///
/// # async fn unsubscribe() {}
/// # fn routes(route: &mut Router) {
/// route.get("/unsubscribe/{user}", unsubscribe).middleware(ValidateSignature);
/// # }
/// ```
///
/// To allow specific query parameters to be added or changed, such as `utm_source`, use
/// [`ValidateSignature::ignore`].
///
/// The error is an [`InvalidSignature`](crate::url::InvalidSignature), which says whether the link
/// expired or was never valid. When the link expired, you may render a page that offers a new one.
#[derive(Debug, Clone, Copy, Default)]
pub struct ValidateSignature;

impl ValidateSignature {
    /// Allow these query parameters to be added or changed, such as the `utm_source` that an email
    /// service adds to links. Your handler can't trust their values. The middleware always
    /// validates `expires`, even when you list it.
    ///
    /// ```
    /// # use laravel::routing::Router;
    /// use laravel::http::middleware::ValidateSignature;
    ///
    /// # async fn unsubscribe() {}
    /// # fn routes(route: &mut Router) {
    /// route
    ///     .get("/unsubscribe/{user}", unsubscribe)
    ///     .middleware(ValidateSignature::ignore(["utm_source", "utm_campaign"]));
    /// # }
    /// ```
    #[must_use]
    pub fn ignore<I, S>(parameters: I) -> ValidateSignatureIgnoring
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        ValidateSignatureIgnoring {
            ignore: parameters.into_iter().map(Into::into).collect(),
        }
    }

    /// Validate [relative signed URLs](crate::url::relative_signed_route), whose signature covers
    /// the path and query string but not the scheme and host.
    ///
    /// ```
    /// # use laravel::routing::Router;
    /// use laravel::http::middleware::ValidateSignature;
    ///
    /// # async fn unsubscribe() {}
    /// # fn routes(route: &mut Router) {
    /// route
    ///     .get("/unsubscribe/{user}", unsubscribe)
    ///     .middleware(ValidateSignature::relative().ignore(["utm_source"]));
    /// # }
    /// ```
    #[must_use]
    pub fn relative() -> ValidateRelativeSignature {
        ValidateRelativeSignature::default()
    }
}

impl Middleware for ValidateSignature {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        request
            .validate_signature(&[])
            .map_err(|invalid| Error::new(403, invalid))?;

        Ok(next.run(request).await)
    }
}

/// Validates signed URLs while ignoring specific query parameters. See
/// [`ValidateSignature::ignore`].
#[derive(Debug, Clone, Default)]
pub struct ValidateSignatureIgnoring {
    ignore: Vec<String>,
}

impl ValidateSignatureIgnoring {
    /// Allow additional query parameters to be added or changed.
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

impl Middleware for ValidateSignatureIgnoring {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        request
            .validate_signature(&self.ignore)
            .map_err(|invalid| Error::new(403, invalid))?;

        Ok(next.run(request).await)
    }
}

/// Validates relative signed URLs. See [`ValidateSignature::relative`].
#[derive(Debug, Clone, Default)]
pub struct ValidateRelativeSignature {
    ignore: Vec<String>,
}

impl ValidateRelativeSignature {
    /// Allow these query parameters to be added or changed, as
    /// [`ValidateSignature::ignore`] does.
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

impl Middleware for ValidateRelativeSignature {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        request
            .check_signature(&self.ignore, Signed::Relative)
            .map_err(|invalid| Error::new(403, invalid))?;

        Ok(next.run(request).await)
    }
}
