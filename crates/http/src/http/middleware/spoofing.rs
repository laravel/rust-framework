//! Method spoofing: HTML forms that `PUT`, `PATCH` or `DELETE`.

use http::Method;

use crate::error::Result;
use crate::http::request::BodyKind;
use crate::http::{Middleware, Next};
use crate::http::{Request, Response, header};

/// Lets HTML forms, which can only send `GET` and `POST`, send `PUT`, `PATCH`, and `DELETE`
/// requests, from a hidden `_method` field:
///
/// ```html
/// <form method="POST" action="/posts/1">
///     <input type="hidden" name="_method" value="DELETE">
/// </form>
/// ```
///
/// The field may be in a URL-encoded or `multipart/form-data` body, or in the query string.
/// JavaScript clients may send the `X-HTTP-Method-Override` header instead, which wins over the
/// field. The value is case-insensitive. Only a `POST` changes method, and only into one of those
/// three, so [`PreventRequestForgery`](crate::session::PreventRequestForgery) still checks it.
///
/// It's global middleware, so it runs before routing. In a multipart form, it reads only the
/// fields before the first file and leaves the whole body for the route, so put `_method` before
/// the form's file inputs. It doesn't read `_method` from a URL-encoded body that has no
/// `Content-Length` or is over the global [`LimitBody`](super::LimitBody), 2 MB by default. For
/// those requests, send the header, or `_method` in the query string.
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

async fn spoofed(request: &mut Request) -> Result<Option<Method>> {
    if let Some(method) = request.header("x-http-method-override") {
        return Ok(spoofable(method));
    }

    if let Some(method) = request.peek_field("_method").await {
        return Ok(spoofable(&method));
    }

    if request.body_kind() == BodyKind::Form && is_within_limit(request) {
        request.load_input().await?;
    }

    Ok(request.string("_method").and_then(spoofable))
}

fn is_within_limit(request: &Request) -> bool {
    let length = request
        .header(header::CONTENT_LENGTH)
        .and_then(|length| length.parse::<usize>().ok());

    match (request.max_body(), length) {
        (None, _) => true,
        (Some(max), Some(length)) => length <= max,
        (Some(_), None) => false,
    }
}

fn spoofable(method: &str) -> Option<Method> {
    Method::from_bytes(method.to_ascii_uppercase().as_bytes())
        .ok()
        .filter(|method| matches!(*method, Method::PUT | Method::PATCH | Method::DELETE))
}
