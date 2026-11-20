//! The boundary around each handler, which reports and renders the errors it returns and serves the files it
//! responds with.

use std::convert::Infallible;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::Body;
use axum::response::{IntoResponse, Response};
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use http::{HeaderMap, HeaderName, StatusCode, header};
use tower::{Layer, Service};

use super::report::PendingError;
use super::{ExceptionHandler, Handled, append_missing, panic};
use crate::error::abort;
use crate::http::Request;
use crate::http::file::PendingFile;

#[cfg(feature = "inertia")]
#[derive(Clone)]
pub(crate) struct RenderRequest(pub(crate) Arc<http::request::Parts>);

#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct ResponseBoundary {
    handler: Arc<ExceptionHandler>,
}

impl ResponseBoundary {
    #[doc(hidden)]
    pub const fn new(handler: Arc<ExceptionHandler>) -> Self {
        Self { handler }
    }
}

impl<S> Layer<S> for ResponseBoundary {
    type Service = ResponseBoundaryService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        ResponseBoundaryService {
            inner,
            handler: Arc::clone(&self.handler),
        }
    }
}

#[derive(Clone)]
#[doc(hidden)]
pub struct ResponseBoundaryService<S> {
    inner: S,
    handler: Arc<ExceptionHandler>,
}

impl<S> std::fmt::Debug for ResponseBoundaryService<S> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResponseBoundaryService")
            .finish_non_exhaustive()
    }
}

impl<S> Service<axum::extract::Request> for ResponseBoundaryService<S>
where
    S: Service<axum::extract::Request, Response = Response, Error = Infallible> + Clone + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = Response;
    type Error = Infallible;
    type Future = BoxFuture<'static, Result<Response, Infallible>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: axum::extract::Request) -> Self::Future {
        let ready = self.inner.clone();
        let mut inner = std::mem::replace(&mut self.inner, ready);
        let handler = Arc::clone(&self.handler);

        Box::pin(async move {
            let (parts, body) = request.into_parts();
            let snapshot = parts.clone();

            let request = axum::extract::Request::from_parts(parts, body);
            let handled = AssertUnwindSafe(async move { inner.call(request).await })
                .catch_unwind()
                .await;
            let response = match handled {
                Ok(response) => response?,
                Err(panic) => panic::into_error(&*panic).into_response(),
            };
            let mut response = serve_pending_file(response, &snapshot).await;

            let Some(PendingError(error)) = response.extensions_mut().remove::<PendingError>() else {
                #[cfg(feature = "inertia")]
                if ::inertia::axum::is_render(&response) && response.extensions().get::<RenderRequest>().is_none() {
                    response.extensions_mut().insert(RenderRequest(Arc::new(snapshot)));
                }

                return Ok(response);
            };

            let request = Request::from_http(axum::extract::Request::from_parts(snapshot.clone(), Body::empty()));
            // Renderers and responders are application code, and nothing outside this boundary catches their panics...
            let mut rendered = std::panic::catch_unwind(AssertUnwindSafe(|| handler.respond(error, &request)))
                .unwrap_or_else(|panic| handler.render_panic(panic::into_error(&*panic), &request));
            keep_headers(response.headers(), rendered.headers_mut());

            let mut rendered = serve_pending_file(rendered, &snapshot).await;
            if let Some(PendingError(failed)) = rendered.extensions_mut().remove::<PendingError>() {
                let mut built_in = handler.render_failed_renderer(&failed, &request);
                keep_handled(&rendered, &mut built_in);
                rendered = built_in;
            }

            Ok(rendered)
        })
    }
}

async fn serve_pending_file(mut response: Response, request: &http::request::Parts) -> Response {
    if let Some(PendingFile(file)) = response.extensions_mut().remove::<PendingFile>() {
        let request = axum::extract::Request::from_parts(request.clone(), Body::empty());

        match file.serve(request).await {
            Some(served) => return in_place_of(response, served),
            None => {
                response.extensions_mut().insert(PendingError(abort(404)));
            }
        }
    }

    if let Some(crate::storage::web::PendingStorage(file)) = response.extensions_mut().remove() {
        match file.serve(&request.method, &request.headers).await {
            Ok(served) => return in_place_of(response, served),
            Err(error) => {
                response.extensions_mut().insert(PendingError(error));
            }
        }
    }

    response
}

/// The placeholder a handler returned, with the served file's body. The placeholder keeps its extensions,
/// such as flash data, and its headers win over the file's, except those that frame the file's body.
fn in_place_of(placeholder: Response, served: crate::http::Response) -> Response {
    let (served, body) = served.into_http().into_parts();
    let (mut parts, _) = placeholder.into_parts();

    if served.status != StatusCode::OK {
        parts.status = served.status;
    }
    for name in FRAMING_HEADERS {
        parts.headers.remove(name);
    }
    let mut headers = served.headers;
    crate::http::response_headers::apply(&mut headers, &parts.headers);
    parts.headers = headers;

    Response::from_parts(parts, body)
}

fn keep_handled(rendered: &Response, response: &mut Response) {
    if let Some(handled) = rendered.extensions().get::<Handled>() {
        response.extensions_mut().insert(handled.clone());
    }
}

const FRAMING_HEADERS: [HeaderName; 4] = [
    header::CONTENT_LENGTH,
    header::CONTENT_ENCODING,
    header::CONTENT_RANGE,
    header::TRANSFER_ENCODING,
];

fn keep_headers(placeholder: &HeaderMap, response: &mut HeaderMap) {
    let mut body_headers = FRAMING_HEADERS.to_vec();
    body_headers.push(header::CONTENT_TYPE);

    append_missing(placeholder, response, &body_headers);
}
