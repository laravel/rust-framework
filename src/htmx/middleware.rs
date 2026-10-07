//! The `web` group's htmx middleware.

use http::{HeaderValue, header};

use super::vary;
use crate::context::Context;
use crate::error::Result;
use crate::http::middleware::{Middleware, Next};
use crate::http::{Request, Response};

/// Adds the htmx headers a response depends on to `Vary`, in the `web` group
/// by default. Reading [`Htmx`](super::Htmx) or [`Request::htmx`] records those
/// dependencies, keeping caches from mixing fragments and pages.
///
/// Status codes, bodies and navigation headers are left unchanged.
#[derive(Debug, Clone, Copy, Default)]
pub struct HandleHtmx;

impl Middleware for HandleHtmx {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let mut response = next.run(request).await;
        let varies = Context::current().map_or(0, |context| context.htmx_vary());

        for (flag, name) in vary::HEADERS {
            if varies & flag != 0 {
                response
                    .headers_mut()
                    .append(header::VARY, HeaderValue::from_static(name));
            }
        }

        Ok(response)
    }
}
