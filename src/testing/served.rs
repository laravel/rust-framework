use std::sync::{Arc, PoisonError};

use crate::Error;
use crate::errors::RecordReports;

/// The errors the application reports while it serves requests through a server of your own,
/// such as one that serves [`Application::into_router`](crate::Application::into_router) to a
/// browser during a test.
///
/// ```no_run
/// use laravel::testing::ServedReports;
///
/// # async fn serve(app: laravel::Application, mut request: laravel::axum::extract::Request) {
/// let reports = ServedReports::default();
///
/// reports.watch(&mut request);
/// let response = tower::ServiceExt::oneshot(app.into_router(), request).await.unwrap();
/// laravel::axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
///
/// assert!(reports.take().is_empty(), "the application reported an error");
/// # }
/// ```
#[derive(Clone, Debug, Default)]
pub struct ServedReports(RecordReports);

impl ServedReports {
    /// Record what the application reports while it serves `request`: the error it responds
    /// with, an error renderer that fails, and errors passed to [`laravel::report`](crate::report).
    pub fn watch<B>(&self, request: &mut http::Request<B>) {
        request.extensions_mut().insert(self.0.clone());
    }

    /// Take the errors recorded so far. A streamed body reports its failure while it's sent, so
    /// take them after reading the response's body.
    pub fn take(&self) -> Vec<Arc<Error>> {
        std::mem::take(&mut *self.0.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}
