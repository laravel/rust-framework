use std::panic::{self, AssertUnwindSafe};
use std::pin::Pin;
use std::task::{self, Poll};

use axum_core::body::Body;
use bytes::Bytes;
use http_body::{Body as HttpBody, Frame, SizeHint};
use tracing::Span;

use super::Context;
use crate::context::Internals;

pub struct InContext {
    body: Body,
    context: Context,
    span: Span,
    cut_off: Pin<Box<dyn Future<Output = ()> + Send>>,
}

impl std::fmt::Debug for InContext {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("InContext").finish_non_exhaustive()
    }
}

impl InContext {
    pub fn wrap(body: Body, context: Context, span: Span) -> Body {
        let cut_off = Box::pin(context.cutting_off());

        Body::new(Self {
            body,
            context,
            span,
            cut_off,
        })
    }
}

impl HttpBody for InContext {
    type Data = Bytes;
    type Error = axum_core::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut task::Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum_core::Error>>> {
        let this = self.get_mut();

        let frame = {
            let _entered = this.span.enter();
            this.context.clone().sync_scope(|| {
                let polled = panic::catch_unwind(AssertUnwindSafe(|| Pin::new(&mut this.body).poll_frame(cx)));

                polled.unwrap_or_else(|panicked| {
                    this.body = Body::empty();
                    this.context.report(crate::exceptions::panic::into_error(&*panicked));

                    Poll::Ready(Some(Err(axum_core::Error::new("the response's body panicked"))))
                })
            })
        };

        if frame.is_pending() && this.cut_off.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Some(Err(axum_core::Error::new(
                "the server stopped before the response was sent",
            ))));
        }

        frame
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}
