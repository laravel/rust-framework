//! Downloads of generated content.

use crate::http::response_headers::PendingHeaders;
use axum::body::{Body, Bytes};
use axum::response::{IntoResponse, Response};
use futures_util::{Stream, StreamExt};
use http::{HeaderValue, header};

use super::file::content_disposition;

/// Content made by the application, rather than a file on disk, sent as a
/// download: an export, a generated PDF, a zip of a user's files. Its
/// content type comes from its name, unless it's given one.
///
/// ```no_run
/// use laravel::http::Download;
/// use laravel::stream::{self, StreamExt};
///
/// # fn pdf_bytes() -> Vec<u8> { Vec::new() }
/// async fn invoice() -> Download {
///     Download::new("Invoice 1234.pdf", pdf_bytes())
/// }
///
/// async fn export() -> Download {
///     // Each row is sent as it's made, so the export needn't fit in memory...
///     let rows = stream::iter(["name,email\n", "Taylor,taylor@laravel.com\n"]);
///     Download::stream("users.csv", rows)
/// }
/// ```
///
/// For a file already on disk, use [`File::download`](super::File::download),
/// which also answers range requests.
#[must_use = "a download does nothing unless it is returned"]
pub struct Download {
    name: String,
    body: Body,
    content_type: Option<String>,
    headers: PendingHeaders,
}

impl Download {
    super::response_headers::header_methods!();

    /// A download of content the application has: bytes, a string, or any
    /// body, such as `Body::from_stream` of a stream that may fail part way.
    pub fn new(name: impl Into<String>, contents: impl Into<Body>) -> Self {
        Self {
            name: name.into(),
            body: contents.into(),
            content_type: None,
            headers: PendingHeaders::default(),
        }
    }

    /// A download of content made as it's sent, chunk by chunk, such as
    /// the rows of an export.
    pub fn stream<S>(name: impl Into<String>, chunks: S) -> Self
    where
        S: Stream + Send + 'static,
        S::Item: Into<Bytes>,
    {
        let chunks = chunks.map(|chunk| Ok::<_, std::convert::Infallible>(chunk.into()));
        Self::new(name, Body::from_stream(chunks))
    }

    /// Its content type, rather than the one its name suggests.
    pub fn content_type(mut self, content_type: impl Into<String>) -> Self {
        self.content_type = Some(content_type.into());
        self
    }
}

impl IntoResponse for Download {
    fn into_response(self) -> Response {
        let content_type = self
            .content_type
            .unwrap_or_else(|| mime_guess::from_path(&self.name).first_or_octet_stream().to_string());

        let mut response = Response::new(self.body);
        let headers = response.headers_mut();
        if let Ok(value) = HeaderValue::try_from(content_type) {
            headers.insert(header::CONTENT_TYPE, value);
        }
        if let Ok(value) = HeaderValue::try_from(content_disposition("attachment", &self.name)) {
            headers.insert(header::CONTENT_DISPOSITION, value);
        }
        self.headers.finish(response)
    }
}

impl std::fmt::Debug for Download {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Download")
            .field("name", &self.name)
            .field("content_type", &self.content_type)
            .finish_non_exhaustive()
    }
}

crate::http::response_headers::pending_headers!(Download);
