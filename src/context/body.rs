//! Response bodies read in their request's context.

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
/// It also stops when the server cuts off requests at the end of its grace
/// period, failing the response so the connection closes.
pub(crate) struct InContext {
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
            this.context
                .clone()
                .sync_scope(|| Pin::new(&mut this.body).poll_frame(cx))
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
    use std::time::Duration;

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

    fn app() -> Application {
        Application::configure()
            .with_env(crate::config::Env::from_iter([("APP_KEY", "")]))
            .with_routing(|routing, _| {
                routing.api(|route: &mut Router| {
                    route.get("/lazy", || async { Body::new(Lazy(false)) });
                    route.get("/empty", || async { http::StatusCode::NO_CONTENT });
                    route.get("/slow", || async {
                        tokio::time::sleep(Duration::from_secs(60)).await;
                        "finished"
                    });
                    route.get("/pause", || async {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        "finished"
                    });
                    route.get("/slow-body", || async {
                        Body::from_stream(futures_util::stream::pending::<Result<Bytes, std::io::Error>>())
                    });
                });
            })
            .create()
    }

    #[tokio::test]
    async fn bodies_keep_their_length_and_end() {
        let router = app().into_router();
        let request = |uri: &str| {
            http::Request::get(uri)
                .header("host", "localhost")
                .body(Body::empty())
                .unwrap()
        };

        let lazy = tower::ServiceExt::oneshot(router.clone(), request("/api/lazy"))
            .await
            .unwrap();
        assert_eq!(lazy.body().size_hint().exact(), Some(3));
        assert!(!lazy.body().is_end_stream());

        let empty = tower::ServiceExt::oneshot(router, request("/api/empty")).await.unwrap();
        assert!(empty.body().is_end_stream());
    }

    #[tokio::test]
    async fn bodies_of_known_length_are_read_in_the_context() {
        app().get("/api/lazy").await.assert_ok().assert_see("ctx");
    }

    #[tokio::test]
    async fn requests_running_when_the_server_begins_to_stop_finish() {
        let app = app();

        let stop = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            app.begin_shutdown();
        };
        let (response, ()) = tokio::join!(app.get("/api/pause").send(), stop);

        response.assert_ok().assert_see("finished");
    }

    #[tokio::test]
    async fn requests_still_running_are_cut_off() {
        let app = app();

        let cut_off = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            app.cut_off_requests();
        };
        let handled = tokio::time::timeout(Duration::from_secs(5), app.get("/api/slow").send());
        let (response, ()) = tokio::join!(handled, cut_off);

        response.expect("the request is cut off").assert_status(503);
    }

    #[tokio::test]
    async fn bodies_still_streaming_are_cut_off() {
        let app = app();

        let cut_off = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            app.cut_off_requests();
        };
        // Straight to the router: the test client fails on a broken body...
        let request = http::Request::get("/api/slow-body")
            .header("host", "localhost")
            .body(Body::empty())
            .unwrap();
        let router = app.clone().into_router();
        let read = async {
            let response = tower::ServiceExt::oneshot(router, request).await.unwrap();
            http_body_util::BodyExt::collect(response.into_body()).await
        };
        let (body, ()) = tokio::join!(tokio::time::timeout(Duration::from_secs(5), read), cut_off);

        assert!(body.expect("the body is cut off").is_err());
    }
}
