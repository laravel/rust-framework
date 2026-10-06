//! File responses and downloads.

use crate::http::response_headers::PendingHeaders;
use std::fmt::Write;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::response::{IntoResponse, Response};
use http::{HeaderMap, HeaderValue, Method, header};
use tower::ServiceExt;
use tower_http::services::ServeFile;

use super::request::config_of;

/// A file from disk, as a response. Its content type comes from its
/// extension, and it supports conditional and range requests, so browsers
/// can cache it and resume downloads.
///
/// Relative paths are in the application's [base path](crate::config::App::base_path),
/// such as `storage/invoices/1234.pdf`; absolute paths are used as they are.
///
/// ```no_run
/// use laravel::http::File;
///
/// async fn invoice() -> File {
///     File::new("storage/invoices/1234.pdf")             // shown in the browser
/// }
///
/// async fn report() -> File {
///     File::download("storage/reports/q3.pdf").name("Q3 Report.pdf")
/// }
/// ```
///
/// A file that doesn't exist responds with a `404`. For content that isn't
/// a file on disk, such as a generated CSV, see [`Download`](super::Download).
#[derive(Debug, Clone)]
#[must_use = "a file does nothing unless it is returned"]
pub struct File {
    path: PathBuf,
    /// The file's contents, for a file that isn't on the local filesystem,
    /// such as from a disk elsewhere: `path` only names it.
    contents: Option<Bytes>,
    download: bool,
    name: Option<String>,
    content_type: Option<String>,
    delete_after_send: bool,
    headers: PendingHeaders,
}

impl File {
    super::response_headers::header_methods!();

    /// The headers to send with the file, which win over its own.
    pub(crate) fn headers(&self) -> &HeaderMap {
        self.headers.map()
    }

    /// A file to show in the browser, such as an image or a PDF.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            contents: None,
            download: false,
            name: None,
            content_type: None,
            delete_after_send: false,
            headers: PendingHeaders::default(),
        }
    }

    /// A file to download, named after the file unless given a
    /// [`name`](File::name).
    pub fn download(path: impl Into<PathBuf>) -> Self {
        Self {
            download: true,
            ..Self::new(path)
        }
    }

    /// A file that isn't on the local filesystem, by its contents and the
    /// path that names it, such as one from a disk elsewhere.
    pub(crate) fn contents(path: impl Into<PathBuf>, contents: Bytes) -> Self {
        Self {
            contents: Some(contents),
            ..Self::new(path)
        }
    }

    /// The same file, to download.
    pub(crate) fn into_download(self) -> Self {
        Self { download: true, ..self }
    }

    /// The name the browser gives the file, such as when saving it.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// The file's content type, such as `application/pdf`, rather than the
    /// one its extension suggests: for a file stored without an extension,
    /// or under a random name.
    pub fn content_type(mut self, content_type: impl Into<String>) -> Self {
        self.content_type = Some(content_type.into());
        self
    }

    /// Delete a temporary file after sending it or losing the client.
    /// Header-only, not-modified and error responses keep the file.
    pub fn delete_after_send(mut self) -> Self {
        self.delete_after_send = true;
        self
    }

    /// Serve the file in response to a request.
    pub(crate) async fn serve(&self, mut request: http::Request<Body>) -> Option<Response> {
        let is_head = request.method() == Method::HEAD;
        // The route accepted the request's method already, and a file is its
        // response, as for a `POST` that exports one. Conditional and range
        // requests only mean something for `GET`, so the others get the
        // whole file.
        if request.method() != Method::GET && request.method() != Method::HEAD {
            *request.method_mut() = Method::GET;
            for name in [
                header::RANGE,
                header::IF_RANGE,
                header::IF_MATCH,
                header::IF_NONE_MATCH,
                header::IF_MODIFIED_SINCE,
                header::IF_UNMODIFIED_SINCE,
            ] {
                request.headers_mut().remove(name);
            }
        }

        if let Some(contents) = &self.contents {
            return Some(self.serve_contents(contents.clone(), is_head));
        }

        // Relative paths are in the application's base path; absolute ones replace it.
        let path = config_of(request.extensions()).app.base_path.join(&self.path);

        let is_file = tokio::fs::metadata(&path)
            .await
            .is_ok_and(|metadata| metadata.is_file());
        if !is_file {
            return None;
        }

        let response = ServeFile::new(&path)
            .oneshot(request)
            .await
            .unwrap_or_else(|never| match never {});
        let mut response = response.map(Body::new);

        if let Some(disposition) = self.disposition() {
            response.headers_mut().insert(header::CONTENT_DISPOSITION, disposition);
        }
        if let Some(content_type) = self
            .content_type
            .as_deref()
            .and_then(|value| HeaderValue::try_from(value).ok())
        {
            response.headers_mut().insert(header::CONTENT_TYPE, content_type);
        }
        if self.delete_after_send && !is_head && response.status().is_success() {
            response = response.map(|body| Body::new(DeleteAfterSend { body, path }));
        }

        Some(response)
    }

    /// Serve a file's contents, which have no conditional or range support.
    fn serve_contents(&self, contents: Bytes, is_head: bool) -> Response {
        let content_type = self
            .content_type
            .clone()
            .unwrap_or_else(|| mime_guess::from_path(&self.path).first_or_octet_stream().to_string());
        let length = contents.len();
        let mut response = Response::new(if is_head { Body::empty() } else { Body::from(contents) });

        let headers = response.headers_mut();
        if let Ok(content_type) = HeaderValue::try_from(content_type) {
            headers.insert(header::CONTENT_TYPE, content_type);
        }
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
        if let Some(disposition) = self.disposition() {
            headers.insert(header::CONTENT_DISPOSITION, disposition);
        }
        response
    }

    fn disposition(&self) -> Option<HeaderValue> {
        let kind = if self.download { "attachment" } else { "inline" };
        let name = match &self.name {
            Some(name) => name.clone(),
            None if self.download => self.path.file_name()?.to_string_lossy().into_owned(),
            None => return None,
        };

        HeaderValue::try_from(content_disposition(kind, &name)).ok()
    }
}

/// A file's body, which deletes the file once it's done: sent, or dropped
/// because the client has gone.
struct DeleteAfterSend {
    body: Body,
    path: PathBuf,
}

impl http_body::Body for DeleteAfterSend {
    type Data = bytes::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        std::pin::Pin::new(&mut self.get_mut().body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.body.size_hint()
    }
}

impl Drop for DeleteAfterSend {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(path = %self.path.display(), %error, "a file sent with `delete_after_send` couldn't be deleted");
        }
    }
}

/// A file waiting to be served by the nearest boundary, which has the
/// request it needs for conditional and range requests.
#[derive(Clone)]
pub(crate) struct PendingFile(pub(crate) Arc<File>);

impl IntoResponse for File {
    fn into_response(self) -> Response {
        if let Some(error) = self.headers.failure() {
            return error.into_response();
        }
        let mut response = Response::new(Body::empty());
        response.extensions_mut().insert(PendingFile(Arc::new(self)));
        response
    }
}

/// A `Content-Disposition` value, with an ASCII `filename` for every
/// browser and, for other names, an exact `filename*` (RFC 6266).
///
/// The ASCII name is PHP Laravel's: the name transliterated, as `Str::ascii`
/// does it ("Résumé" is "Resume"), without `%`, which some browsers decode.
/// Characters Symfony refuses in it, such as `/`, are `_`.
pub(crate) fn content_disposition(kind: &str, name: &str) -> String {
    let fallback: String = deunicode::deunicode(name)
        .chars()
        .filter(|&c| c != '%')
        .map(|c| {
            if c.is_ascii_control() || matches!(c, '"' | '\\' | '/') {
                '_'
            } else {
                c
            }
        })
        .collect();

    let mut value = format!("{kind}; filename=\"{fallback}\"");

    if fallback != name {
        value.push_str("; filename*=UTF-8''");
        for byte in name.bytes() {
            if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
                value.push(byte as char);
            } else {
                let _ = write!(value, "%{byte:02X}");
            }
        }
    }

    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_names_are_quoted() {
        assert_eq!(
            content_disposition("attachment", "Q3 Report.pdf"),
            r#"attachment; filename="Q3 Report.pdf""#
        );
    }

    #[test]
    fn other_names_get_an_exact_utf8_name_too() {
        assert_eq!(
            content_disposition("attachment", "Résumé \"final\".pdf"),
            r#"attachment; filename="Resume _final_.pdf"; filename*=UTF-8''R%C3%A9sum%C3%A9%20%22final%22.pdf"#
        );
    }

    #[test]
    fn the_ascii_name_is_php_laravels() {
        assert_eq!(
            content_disposition("attachment", "Größe 100%/2.csv"),
            r#"attachment; filename="Grosse 100_2.csv"; filename*=UTF-8''Gr%C3%B6%C3%9Fe%20100%25%2F2.csv"#
        );
    }

    #[test]
    fn downloads_are_named_after_the_file() {
        let file = File::download("storage/reports/q3.pdf");

        assert_eq!(file.disposition().unwrap(), r#"attachment; filename="q3.pdf""#);
    }

    #[test]
    fn inline_files_without_a_name_have_no_disposition() {
        assert_eq!(File::new("storage/q3.pdf").disposition(), None);
    }
}

crate::http::response_headers::pending_headers!(File);
