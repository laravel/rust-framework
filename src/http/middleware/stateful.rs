//! Sessions on `api` routes for the application's own frontend, which
//! [`MiddlewareConfig::stateful_api`](crate::http::MiddlewareConfig::stateful_api) turns on.

use std::any::TypeId;
use std::sync::{Arc, Mutex, PoisonError};

use http::header;
use tower::ServiceExt;

use super::PreventRequestForgery;
use super::pipeline::MiddlewareGroup;
use crate::cookie::EncryptCookies;
use crate::error::Result;
use crate::http::{Middleware, Next, Request, Response};
use crate::session::StartSession;

/// Runs the `web` group's cookie, session, and CSRF middleware for an `api` request that carries
/// the session or remember cookie, has no `Authorization` header, and isn't cross-site.
pub(crate) struct StatefulApi {
    /// The `web` group's middleware, around a handler that runs the request's [`Next`].
    stack: axum::Router,
}

/// The rest of the `api` route's stack, for the end of [`StatefulApi::stack`] to run.
#[derive(Clone)]
struct Rest(Arc<Mutex<Option<Next>>>);

impl StatefulApi {
    pub(crate) fn new(web: &MiddlewareGroup) -> Self {
        let session = web.only(&[
            TypeId::of::<EncryptCookies>(),
            TypeId::of::<StartSession>(),
            TypeId::of::<PreventRequestForgery>(),
        ]);
        let rest = axum::Router::new().fallback(|mut request: axum::extract::Request| async move {
            let next = request
                .extensions_mut()
                .remove::<Rest>()
                .and_then(|rest| rest.0.lock().unwrap_or_else(PoisonError::into_inner).take())
                .expect("the stateful API middleware passes the rest of the stack");

            next.run(Request::from_http(request)).await.into_http()
        });

        Self {
            stack: session.apply_to_router(rest),
        }
    }
}

impl Middleware for StatefulApi {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        if !is_from_frontend(&request) {
            return Ok(next.run(request).await);
        }

        request.extensions_mut().insert(Rest(Arc::new(Mutex::new(Some(next)))));
        let response = match self.stack.clone().oneshot(request.into_http()).await {
            Ok(response) => response,
            Err(never) => match never {},
        };

        Ok(Response::from_http(response))
    }
}

/// Whether the request comes from a browser that the session or remember cookie authenticates.
/// A request with an `Authorization` header authenticates with that instead, and a cross-site
/// request never gets the session's authority.
fn is_from_frontend(request: &Request) -> bool {
    if request.headers().contains_key(header::AUTHORIZATION) || request.header("sec-fetch-site") == Some("cross-site") {
        return false;
    }
    let session = request.shared_config().session.cookie.clone();

    crate::cookie::parse(request.headers())
        .any(|cookie| cookie.name() == session || cookie.name() == crate::auth::REMEMBER_COOKIE)
}
