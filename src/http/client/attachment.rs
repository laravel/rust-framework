use std::fmt;
use std::path::{Path, PathBuf};

use bytes::Bytes;

use crate::http::UploadedFile;

/// A file to [attach](super::PendingRequest::attach) to a request, sent in a multipart form.
/// The test client's [`attach`](crate::testing::TestRequest::attach) takes one too.
///
/// Its content type is guessed from its file name unless set with
/// [`mime`](Self::mime). A file the application received converts into one, so it
/// can be forwarded as it is.
///
/// ```
/// use laravel::http::client::Attachment;
///
/// let report = Attachment::from_path("storage/app/reports/q3.pdf");
/// let photo = Attachment::from_data(vec![0x89, 0x50, 0x4e, 0x47], "taylor.png");
/// let blob = Attachment::from_data("...", "blob").mime("image/webp");
/// ```
#[derive(Clone)]
#[must_use = "an attachment does nothing unless it's attached to a request"]
pub struct Attachment {
    pub(crate) file_name: String,
    mime: Option<String>,
    pub(crate) source: Source,
}

/// Where an attachment's contents come from.
#[derive(Clone)]
pub(crate) enum Source {
    Data(Bytes),
    /// A file read as the request is sent. A relative path resolves against the base path.
    Path(PathBuf),
}

impl Attachment {
    /// A file on disk, streamed as the request is sent rather than read into memory first, and
    /// read again for each retry. A relative path resolves against the application's base path.
    /// The request sends it with the path's file name.
    pub fn from_path(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref();
        let file_name = path
            .file_name()
            .map_or_else(|| "file".to_owned(), |name| name.to_string_lossy().into_owned());

        Self {
            file_name,
            mime: None,
            source: Source::Path(path.to_owned()),
        }
    }

    /// Contents in memory, sent with this file name.
    pub fn from_data(contents: impl Into<Bytes>, file_name: impl Into<String>) -> Self {
        Self {
            file_name: file_name.into(),
            mime: None,
            source: Source::Data(contents.into()),
        }
    }

    /// Send the file with this name instead.
    pub fn named(mut self, file_name: impl Into<String>) -> Self {
        self.file_name = file_name.into();
        self
    }

    /// Send the file with this content type, rather than one guessed from its name.
    pub fn mime(mut self, mime: impl Into<String>) -> Self {
        self.mime = Some(mime.into());
        self
    }

    /// The content type to send: the one given, or one guessed from the file name.
    pub(crate) fn content_type(&self) -> String {
        self.mime.clone().unwrap_or_else(|| {
            mime_guess::from_path(&self.file_name)
                .first_or_octet_stream()
                .essence_str()
                .to_owned()
        })
    }
}

/// A file the application received, streamed from where it was uploaded to. It's sent with its
/// original name, and with the content type its bytes show, when they're recognized.
///
/// ```no_run
/// use laravel::OrAbort;
/// use laravel::http::{Request, client};
///
/// async fn store(request: Request) -> laravel::Result<&'static str> {
///     let photo = request.file("photo").or_abort(422)?;
///
///     client::post("https://example.com/photos")
///         .attach("photo", photo)
///         .ensure_successful()
///         .await?;
///
///     Ok("stored")
/// }
/// ```
impl From<&UploadedFile> for Attachment {
    fn from(file: &UploadedFile) -> Self {
        Self {
            file_name: file.client_name().to_owned(),
            mime: file.content_type().map(str::to_owned),
            source: Source::Path(file.path().to_owned()),
        }
    }
}

impl fmt::Debug for Attachment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let source = match &self.source {
            Source::Data(contents) => format!("{} bytes", contents.len()),
            Source::Path(path) => path.display().to_string(),
        };

        f.debug_struct("Attachment")
            .field("file_name", &self.file_name)
            .field("content_type", &self.content_type())
            .field("source", &source)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_come_from_paths_and_types_from_names_unless_given() {
        let report = Attachment::from_path("storage/app/reports/q3.pdf");
        assert_eq!(report.file_name, "q3.pdf");
        assert_eq!(report.content_type(), "application/pdf");

        let renamed = report.named("report.csv");
        assert_eq!(renamed.content_type(), "text/csv");

        let blob = Attachment::from_data("...", "blob");
        assert_eq!(blob.content_type(), "application/octet-stream");
        assert_eq!(blob.mime("image/webp").content_type(), "image/webp");
    }
}
