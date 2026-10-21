//! Cross-site request forgery protection.

use http::{Method, header};
use subtle::ConstantTimeEq;

use super::{Middleware, Next};
use crate::cookie::{to_header, validate_prefix};
use crate::error::{Result, abort_with};
use crate::http::{Request, Response, upload};
use crate::session::{Session, session_cookie};

/// The cookie JavaScript clients read the CSRF token from.
const XSRF_COOKIE: &str = "XSRF-TOKEN";

/// Rejects cross-site requests that change state.
///
/// A `POST`, `PUT`, `PATCH` or `DELETE` is allowed when the browser says it
/// comes from the same origin (`Sec-Fetch-Site: same-origin`). Otherwise it
/// must carry the session's CSRF token: in a `_token` field, an
/// `X-CSRF-TOKEN` header, or the `X-XSRF-TOKEN` header that JavaScript
/// clients (including Inertia's) send from the `XSRF-TOKEN` cookie.
///
/// ```
/// use laravel::http::middleware::{MiddlewareConfig, PreventRequestForgery};
///
/// fn configure(middleware: &mut MiddlewareConfig) {
///     middleware.replace(PreventRequestForgery::new().except(["webhooks/*"]));
/// }
/// ```
#[derive(Debug, Clone, Default)]
pub struct PreventRequestForgery {
    except: Vec<String>,
    origin_only: bool,
    allow_same_site: bool,
}

impl PreventRequestForgery {
    /// The default protection.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Don't protect these paths, where `*` is a wildcard: `webhooks/*`.
    #[must_use]
    pub fn except<I, S>(mut self, paths: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.except.extend(paths.into_iter().map(Into::into));
        self
    }

    /// Only check the origin, without the CSRF token fallback. Browsers only
    /// send `Sec-Fetch-Site` over HTTPS.
    #[must_use]
    pub const fn origin_only(mut self) -> Self {
        self.origin_only = true;
        self
    }

    /// Also allow requests from the same site, such as other subdomains.
    #[must_use]
    pub const fn allow_same_site(mut self) -> Self {
        self.allow_same_site = true;
        self
    }

    /// Whether the browser says the request comes from the same origin.
    fn has_valid_origin(&self, request: &Request) -> Result<bool> {
        match request.header("sec-fetch-site") {
            Some("same-origin") => Ok(true),
            Some("same-site") if self.allow_same_site => Ok(true),
            _ if self.origin_only => Err(abort_with(403, "Origin mismatch.")),
            _ => Ok(false),
        }
    }

    /// Whether the request carries the session's CSRF token: in its `_token`
    /// field, or else its `X-CSRF-TOKEN` header, or else its `X-XSRF-TOKEN`
    /// header, in that order.
    async fn tokens_match(request: &mut Request, session: &Session) -> Result<bool> {
        let token = Self::token(request).await?;

        Ok(token.is_some_and(|token| bool::from(token.as_bytes().ct_eq(session.token().as_bytes()))))
    }

    async fn token(request: &mut Request) -> Result<Option<String>> {
        // A route without a body limit streams its body itself, so its token comes in a header...
        let may_read_body = request.max_body().is_some();
        let is_unread_multipart =
            request.media_type().eq_ignore_ascii_case("multipart/form-data") && !request.is_loaded();

        let field = if is_unread_multipart {
            // Peek, so a route that streams the form itself still gets the whole body...
            let content_type = request.header(header::CONTENT_TYPE).unwrap_or_default().to_owned();
            let (token, body) = upload::peek_field(request.take_body(), &content_type, "_token").await;
            request.set_body(body);
            token
        } else {
            // Leave other bodies unread, so a route that streams one doesn't have it buffered first...
            if may_read_body && has_input_body(request) {
                request.load_input().await?;
            }
            request.string("_token").map(str::to_owned)
        };

        if let Some(token) = field.filter(|token| !token.is_empty()) {
            return Ok(Some(token));
        }
        if let Some(token) = request.header("x-csrf-token").filter(|token| !token.is_empty()) {
            return Ok(Some(token.to_owned()));
        }
        if let Some(token) = xsrf_token(request)? {
            return Ok(Some(token));
        }

        // A `_token` after the form's first file isn't peeked at, so read the whole form for it...
        if is_unread_multipart && may_read_body {
            request.load_input().await?;
            return Ok(request.string("_token").map(str::to_owned));
        }

        Ok(None)
    }
}

impl Middleware for PreventRequestForgery {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        let session = request.extension::<Session>().cloned().ok_or_else(|| {
            abort_with(
                500,
                "PreventRequestForgery needs a session: it must run after StartSession",
            )
        })?;

        let is_reading = matches!(*request.method(), Method::GET | Method::HEAD | Method::OPTIONS);
        let is_excepted = self.except.iter().any(|pattern| request.resembles(pattern));

        let allowed = is_reading
            || is_excepted
            || self.has_valid_origin(&request)?
            || Self::tokens_match(&mut request, &session).await?;

        if !allowed {
            crate::abort!(419, "CSRF token mismatch.");
        }

        let config = request.shared_config();
        let mut response = next.run(request).await;

        // JavaScript reads this non-HttpOnly cookie and sends its token back in X-XSRF-TOKEN...
        if !self.origin_only {
            let cookie = session_cookie(&config, XSRF_COOKIE, session.token())
                .http_only(false)
                .build();

            if let Some(value) = to_header(&cookie) {
                response.headers_mut().append(header::SET_COOKIE, value);
            }
        }

        Ok(response)
    }
}

/// Whether the body is a form or JSON, the bodies with input that may
/// hold a `_token` field.
fn has_input_body(request: &Request) -> bool {
    let media_type = request.media_type().to_ascii_lowercase();

    matches!(
        media_type.as_str(),
        "application/x-www-form-urlencoded" | "multipart/form-data" | "application/json"
    ) || media_type.ends_with("+json")
}

/// The token in the `X-XSRF-TOKEN` header, which holds the encrypted
/// `XSRF-TOKEN` cookie.
fn xsrf_token(request: &Request) -> Result<Option<String>> {
    let Some(encrypted) = request.header("x-xsrf-token") else {
        return Ok(None);
    };

    // Validate the encrypted cookie's name prefix so only the XSRF-TOKEN cookie's value is accepted...
    let encrypter = request.encrypter()?;
    let token = encrypter
        .decrypt_string(encrypted)
        .ok()
        .and_then(|value| validate_prefix(XSRF_COOKIE, &value, encrypter).map(str::to_owned));

    Ok(token)
}
