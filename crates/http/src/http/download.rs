use crate::http::{IntoResponse, Response};
use axum::body::{Body, Bytes};
use futures_util::{Stream, StreamExt};
use http::{HeaderValue, header};

use crate::error::Error;

use super::file::content_disposition;
use super::response_headers::PendingHeaders;
use super::streamed::failed;

/// Content made by the application, rather than a file on disk, sent as a
/// download: an export, a generated PDF, a zip of a user's files. Its
/// content type comes from its name, unless you set one.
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
    headers: PendingHeaders,
}

impl Download {
    super::response_headers::header_methods!(headers);

    /// A download of content the application has: bytes, a string, or any body, such as
    /// `Body::from_stream` of a stream that may fail part way. Its content type comes from its
    /// name, and a non-ASCII name works as it does for [`File::name`](super::File::name).
    pub fn new(name: impl Into<String>, contents: impl Into<Body>) -> Self {
        Self {
            name: name.into(),
            body: contents.into(),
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
        Self::try_stream(name, chunks.map(Ok::<_, Error>))
    }

    /// A download made from a stream that can fail, such as rows read with a model's
    /// [`cursor`](crate::db::Builder::cursor). The first error is reported, and the download
    /// ends abruptly, so the browser marks it as failed rather than saving a file that looks
    /// complete.
    pub fn try_stream<S, T, E>(name: impl Into<String>, chunks: S) -> Self
    where
        S: Stream<Item = Result<T, E>> + Send + 'static,
        T: Into<Bytes>,
        E: Into<Error>,
    {
        let chunks = chunks.map(|chunk| chunk.map(Into::into).map_err(failed));
        Self::new(name, Body::from_stream(chunks))
    }

    /// Its content type, rather than the one its name suggests. A content
    /// type that isn't a valid header value fails the response.
    #[track_caller]
    pub fn content_type(mut self, content_type: impl Into<String>) -> Self {
        self.headers.content_type(&content_type.into());
        self
    }
}

impl IntoResponse for Download {
    fn into_response(self) -> Response {
        let content_type = mime_guess::from_path(&self.name).first_or_octet_stream().to_string();

        let mut response = Response::new(self.body);
        let headers = response.headers_mut();
        if let Ok(value) = HeaderValue::try_from(content_type) {
            headers.insert(header::CONTENT_TYPE, value);
        }
        headers.insert(
            header::CONTENT_DISPOSITION,
            content_disposition("attachment", &self.name),
        );
        self.headers.finish(response)
    }
}

impl std::fmt::Debug for Download {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Download")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}
