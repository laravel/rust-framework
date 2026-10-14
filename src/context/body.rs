//! Response bodies read in their request's context.

use std::panic::{self, AssertUnwindSafe};
use std::pin::Pin;
use std::task::{self, Poll};

use axum::body::{Body, Bytes};
use http_body::{Body as HttpBody, Frame, SizeHint};
use tracing::Span;

use super::Context;

/// A response body that's read in its request's context and span.
///
/// The kernel runs the handler in the request's context, but a body may be
/// produced as it's read, after the handler returns, by the server: an
/// event stream, or a body of known length read lazily, such as a file's.
/// Reading it here keeps helpers such as `view()` and `url()` working while
/// it streams, and tags what it logs with the request.
///
/// A body that panics is reported, and fails the response, as its status
/// has already been sent. It also stops when the server cuts off requests
/// at the end of its grace period, failing the response so the connection
/// closes.
pub struct InContext {
    body: Body,
    context: Context,
    span: Span,
    cut_off: Pin<Box<dyn Future<Output = ()> + Send>>,
}

impl InContext {
    /// The body, read in the context.
    pub(crate) fn wrap(body: Body, context: Context, span: Span) -> Body {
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
    type Error = axum::Error;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut task::Context<'_>) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let this = self.get_mut();

        let frame = {
            let _entered = this.span.enter();
            this.context.clone().sync_scope(|| {
                let polled = panic::catch_unwind(AssertUnwindSafe(|| Pin::new(&mut this.body).poll_frame(cx)));

                polled.unwrap_or_else(|panicked| {
                    // A body that panicked can't be read again, so the response ends here...
                    this.body = Body::empty();
                    this.context.report(crate::exceptions::panic::into_error(&*panicked));

                    Poll::Ready(Some(Err(axum::Error::new("the response's body panicked"))))
                })
            })
        };

        // Cut off only pending bodies so ready responses, including shutdown errors, can still be sent...
        if frame.is_pending() && this.cut_off.as_mut().poll(cx).is_ready() {
            #[cfg(feature = "otel")]
            {
                crate::telemetry::failure(&this.span, "shutdown");
                crate::telemetry::end(&this.span);
            }
            return Poll::Ready(Some(Err(axum::Error::new(
                "the server stopped before the response was sent",
            ))));
        }

        #[cfg(feature = "otel")]
        if let Poll::Ready(frame) = &frame {
            if matches!(frame, Some(Err(_))) {
                crate::telemetry::failure(&this.span, "response_body_error");
            }
            if frame.is_none() || matches!(frame, Some(Err(_))) || this.body.is_end_stream() {
                crate::telemetry::end(&this.span);
            }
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

#[cfg(feature = "otel")]
impl Drop for InContext {
    fn drop(&mut self) {
        crate::telemetry::end(&self.span);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::sync::Notify;

    use super::*;
    use crate::Application;
    use crate::routing::Router;
    use crate::testing::MakesHttpRequests;

    /// A body of known length, produced as it's read: whether it's read in
    /// a context.
    struct Lazy(bool);

    impl HttpBody for Lazy {
        type Data = Bytes;
        type Error = std::convert::Infallible;

        fn poll_frame(
            self: Pin<&mut Self>,
            _cx: &mut task::Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
            if std::mem::replace(&mut self.get_mut().0, true) {
                return Poll::Ready(None);
            }
            let read_in = if Context::current().is_some() { "ctx" } else { "no!" };
            Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(read_in.as_bytes())))))
        }

        fn size_hint(&self) -> SizeHint {
            SizeHint::with_exact(3)
        }
    }

    /// Holds a request part way: its handler says when it has started, then
    /// waits to be released, so a test can stop the server while it runs.
    #[derive(Default)]
    struct Gate {
        started: Notify,
        released: Notify,
    }

    fn app(gate: &Arc<Gate>) -> Application {
        let gate = Arc::clone(gate);

        Application::configure()
            .with_env(crate::config::Env::from_iter([("APP_KEY", "")]))
            .with_routing(|routing, _| {
                routing.api(move |route: &mut Router| {
                    route.get("/lazy", || async { Body::new(Lazy(false)) });
                    route.get("/empty", || async { http::StatusCode::NO_CONTENT });
                    route.get("/held", move || {
                        let gate = Arc::clone(&gate);
                        async move {
                            gate.started.notify_one();
                            gate.released.notified().await;
                            "finished"
                        }
                    });
                    route.get("/pending-body", || async {
                        Body::from_stream(futures_util::stream::pending::<Result<Bytes, std::io::Error>>())
                    });
                    route.get("/panicking-body", || async {
                        let chunks = futures_util::stream::iter([false, true]);
                        crate::http::Streamed::new(futures_util::StreamExt::map(chunks, |fail| {
                            assert!(!fail, "the stream broke");
                            "partial"
                        }))
                    });
                });
            })
            .create()
    }

    /// A request straight to the router, so a test can read its body as it streams.
    fn get(uri: &str) -> http::Request<Body> {
        http::Request::get(uri)
            .header("host", "localhost")
            .body(Body::empty())
            .unwrap()
    }

    #[tokio::test]
    async fn bodies_keep_their_length_and_end() {
        let router = app(&Arc::default()).into_router();

        let lazy = tower::ServiceExt::oneshot(router.clone(), get("/api/lazy"))
            .await
            .unwrap();
        assert_eq!(lazy.body().size_hint().exact(), Some(3));
        assert!(!lazy.body().is_end_stream());

        let empty = tower::ServiceExt::oneshot(router, get("/api/empty")).await.unwrap();
        assert!(empty.body().is_end_stream());
    }

    #[tokio::test]
    async fn bodies_of_known_length_are_read_in_the_context() {
        app(&Arc::default())
            .get("/api/lazy")
            .await
            .assert_ok()
            .assert_see("ctx");
    }

    #[tokio::test]
    async fn a_body_that_panics_is_reported_and_fails() {
        let reports = crate::exceptions::RecordReports::default();
        let mut request = get("/api/panicking-body");
        request.extensions_mut().insert(reports.clone());

        let response = tower::ServiceExt::oneshot(app(&Arc::default()).into_router(), request)
            .await
            .unwrap();
        let body = http_body_util::BodyExt::collect(response.into_body()).await;

        assert!(body.is_err(), "the client can tell the response was cut short");
        let reports = reports.0.lock().unwrap();
        assert_eq!(reports.len(), 1, "{reports:?}");
        let message = reports[0].to_string();
        assert!(message.starts_with("Panic at src/context/body.rs:"), "{message}");
        assert!(message.ends_with(": the stream broke"), "{message}");
    }

    #[tokio::test]
    async fn requests_running_when_the_server_begins_to_stop_finish() {
        let gate = Arc::default();
        let app = app(&gate);

        let stop = async {
            gate.started.notified().await;
            app.begin_shutdown();
            gate.released.notify_one();
        };
        let (response, ()) = tokio::join!(app.get("/api/held").send(), stop);

        response.assert_ok().assert_see("finished");
    }

    #[tokio::test]
    async fn requests_still_running_are_cut_off() {
        let gate = Arc::default();
        let app = app(&gate);

        let cut_off = async {
            gate.started.notified().await;
            app.cut_off_requests();
        };
        let handled = tokio::time::timeout(Duration::from_secs(5), app.get("/api/held").send());
        let (response, ()) = tokio::join!(handled, cut_off);

        response.expect("the request is cut off").assert_status(503);
    }

    #[tokio::test]
    async fn bodies_still_streaming_are_cut_off() {
        let app = app(&Arc::default());
        let response = tower::ServiceExt::oneshot(app.clone().into_router(), get("/api/pending-body"))
            .await
            .unwrap();

        app.cut_off_requests();
        let body = tokio::time::timeout(
            Duration::from_secs(5),
            http_body_util::BodyExt::collect(response.into_body()),
        )
        .await;

        assert!(body.expect("the body is cut off").is_err());
    }
}
