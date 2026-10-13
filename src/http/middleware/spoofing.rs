//! Method spoofing: HTML forms that `PUT`, `PATCH` or `DELETE`.

use http::Method;

use super::{Middleware, Next};
use crate::error::Result;
use crate::http::upload;
use crate::http::{Request, Response, header};

/// Lets HTML forms, which can only send `GET` and `POST`, send `PUT`,
/// `PATCH` and `DELETE` requests, from a hidden `_method` field:
///
/// ```html
/// <form method="POST" action="/posts/1">
///     <input type="hidden" name="_method" value="DELETE">
/// </form>
/// ```
///
/// The field may be in a URL-encoded or `multipart/form-data` body, as with
/// a form that uploads files, or in the query string.
/// JavaScript clients may send the `X-HTTP-Method-Override` header instead.
/// Only `POST` requests are spoofed, and only into those methods, so a
/// spoofed request is still checked for [forgery](super::PreventRequestForgery).
///
/// This runs before routing, so it only peeks at a form that uploads files:
/// it reads the fields before the first file, then leaves the whole body for
/// the route, which reads the upload under its own
/// [`BodyLimit`](super::BodyLimit). So `_method` must come before the
/// form's file inputs. A URL-encoded form over the global limit, 2 MB
/// unless the global middleware set another, isn't read for `_method`:
/// send the header, or `_method` in the query string, instead.
#[derive(Debug, Clone, Copy, Default)]
pub struct SpoofMethods;

impl Middleware for SpoofMethods {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        if request.method() == Method::POST
            && let Some(method) = spoofed(&mut request).await?
        {
            *request.method_mut() = method;
        }

        Ok(next.run(request).await)
    }
}

/// The method a `POST` asks for, if it's one that can be spoofed.
async fn spoofed(request: &mut Request) -> Result<Option<Method>> {
    if let Some(method) = request.header("x-http-method-override") {
        return Ok(spoofable(method));
    }

    let media_type = request.media_type().to_ascii_lowercase();

    // Peek for _method before files, leaving the multipart body for the route to read...
    if media_type == "multipart/form-data" && !request.is_loaded() {
        let content_type = request.header(header::CONTENT_TYPE).unwrap_or_default().to_owned();
        let (method, body) = upload::peek_method(request.take_body(), &content_type).await;
        request.set_body(body);

        return Ok(method
            .as_deref()
            .or_else(|| request.string("_method"))
            .and_then(spoofable));
    }

    // Only read form bodies for _method, leaving one over the limit for the route, which may allow more...
    if media_type == "application/x-www-form-urlencoded" && is_within_limit(request) {
        request.load_input().await?;
    }

    Ok(request.string("_method").and_then(spoofable))
}

/// Whether the body's declared length is within the limit known before
/// routing.
fn is_within_limit(request: &Request) -> bool {
    let length = request
        .header(header::CONTENT_LENGTH)
        .and_then(|length| length.parse::<usize>().ok());

    match (request.body_limit().max(), length) {
        (Some(max), Some(length)) => length <= max,
        _ => true,
    }
}

/// The method a `_method` asks for, if it's one that can be spoofed.
fn spoofable(method: &str) -> Option<Method> {
    Method::from_bytes(method.to_ascii_uppercase().as_bytes())
        .ok()
        .filter(|method| matches!(*method, Method::PUT | Method::PATCH | Method::DELETE))
}
