use std::pin::Pin;
use std::sync::{Mutex, PoisonError};
use std::task::{self, Poll};

use axum_core::body::Body;
use bytes::Bytes;
use futures_util::future::BoxFuture;
use http_body::{Body as HttpBody, Frame, SizeHint};
use tokio::runtime::Handle;

use crate::context::{Context, Internals};
use crate::foundation::shutdown::Background;

/// Work that a request deferred until its response is sent.
#[doc(hidden)]
pub struct Deferred {
    work: Background,
    future: BoxFuture<'static, crate::Result<()>>,
    always: bool,
}

impl std::fmt::Debug for Deferred {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Deferred")
            .field("always", &self.always)
            .finish_non_exhaustive()
    }
}

impl Deferred {
    pub(super) fn new(
        work: Background,
        future: impl Future<Output = crate::Result<()>> + Send + 'static,
        always: bool,
    ) -> Self {
        Self {
            work,
            future: Box::pin(future),
            always,
        }
    }
}

/// The work a request has deferred so far.
#[derive(Default)]
pub(super) struct Pending(Mutex<Vec<Deferred>>);

impl Pending {
    pub(super) fn push(&self, work: Deferred) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push(work);
    }

    fn take(&self) -> Vec<Deferred> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// Hold the work that the request in `context` deferred until `response` has been sent.
///
/// A response whose status is a client or server error keeps only the work deferred with
/// [`defer_always`](super::defer_always).
#[doc(hidden)]
pub fn after_response(context: &Context, response: http::Response<Body>) -> http::Response<Body> {
    let Some(pending) = context
        .request()
        .and_then(|request| request.existing_local::<Pending>())
    else {
        return response;
    };
    let mut deferred = pending.take();
    if response.status().is_client_error() || response.status().is_server_error() {
        deferred.retain(|work| work.always);
    }
    if deferred.is_empty() {
        return response;
    }

    let context = context.clone();
    response.map(|body| {
        Body::new(AfterResponse {
            body,
            deferred: Some((context, deferred)),
        })
    })
}

/// A response body that starts its request's deferred work once the server is done with it.
struct AfterResponse {
    body: Body,
    deferred: Option<(Context, Vec<Deferred>)>,
}

impl HttpBody for AfterResponse {
    type Data = Bytes;
    type Error = axum_core::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut task::Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum_core::Error>>> {
        Pin::new(&mut self.body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

impl Drop for AfterResponse {
    fn drop(&mut self) {
        let Some((context, deferred)) = self.deferred.take() else {
            return;
        };
        let Ok(runtime) = Handle::try_current() else {
            return;
        };
        for Deferred { work, future, .. } in deferred {
            super::run_background(context.clone(), &runtime, work, future);
        }
    }
}
