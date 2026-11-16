use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};

use crate::http::UploadedFile;
use crate::{Error, Result};

/// The most file content one email's attachments may hold together: 25 MiB.
pub(super) const LIMIT: u64 = 25 * 1024 * 1024;

/// A file attached to an email: bytes you already have, an upload, a file on a storage disk, a
/// file that ships with the application, or a URL.
///
/// ```no_run
/// use laravel::mail::{Attachment, Message};
///
/// # fn render_pdf() -> Vec<u8> { Vec::new() }
/// let message = Message::new()
///     .attach(Attachment::from_bytes(render_pdf(), "Invoice.pdf"))
///     .attach(Attachment::from_storage_disk("s3", "exports/orders.csv"))
///     .attach(Attachment::from_path("resources/terms.pdf"))
///     .attach(Attachment::from_url("https://cdn.example.com/brochure.pdf"));
/// ```
///
/// Bytes and uploads are read when you create the attachment. Storage files, local paths, and
/// URLs are read when the email is sent, so a queued email carries only their location. One
/// email's attachments may hold 25 MiB together, and a send that passes the limit fails. A queued
/// email's job holds bytes and uploads encrypted and Base64-encoded, at about 2.4 times their size,
/// which can pass a queue's message limit, such as SQS's 1 MiB. The queue encrypts the job, not a
/// stored file, so a storage attachment is as private as its disk.
#[derive(Clone)]
pub struct Attachment {
    source: Source,
    name: Option<String>,
    content_type: Option<String>,
    content_id: Option<String>,
}

/// How a queued email stores an attachment. See [`list`].
#[derive(Serialize, Deserialize)]
#[serde(remote = "Attachment")]
struct Wire {
    source: Source,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_id: Option<String>,
}

/// Serializes an email's attachments for its queued delivery job, without making `Attachment`
/// itself serializable.
pub(super) mod list {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::{Attachment, Wire};

    pub(in super::super) fn serialize<S: Serializer>(
        attachments: &[Attachment],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Item<'a>(#[serde(serialize_with = "Wire::serialize")] &'a Attachment);

        serializer.collect_seq(attachments.iter().map(Item))
    }

    pub(in super::super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<Attachment>, D::Error> {
        #[derive(Deserialize)]
        struct Item(#[serde(with = "Wire")] Attachment);

        let items = Vec::<Item>::deserialize(deserializer)?;
        Ok(items.into_iter().map(|item| item.0).collect())
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case")]
enum Source {
    Bytes {
        #[serde(with = "base64_bytes")]
        data: Bytes,
    },
    Path {
        path: PathBuf,
    },
    Storage {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        disk: Option<String>,
        path: String,
    },
    Url {
        url: String,
    },
}

impl Attachment {
    /// Attach bytes you already have, such as a PDF the application just rendered, under a file name.
    pub fn from_bytes(contents: impl Into<Bytes>, name: impl Into<String>) -> Self {
        Self::new(Source::Bytes { data: contents.into() }).name(name)
    }

    /// Attach a file on the default storage disk, by its path on the disk. The file is read when
    /// the email is sent, so it must still exist then, and a queue worker must be able to reach the
    /// disk.
    pub fn from_storage(path: impl Into<String>) -> Self {
        Self::new(Source::Storage {
            disk: None,
            path: path.into(),
        })
    }

    /// Attach a file on the named storage disk, by its path on the disk, as
    /// [`from_storage`](Self::from_storage) does for the default disk.
    pub fn from_storage_disk(disk: impl Into<String>, path: impl Into<String>) -> Self {
        Self::new(Source::Storage {
            disk: Some(disk.into()),
            path: path.into(),
        })
    }

    /// Attach a file that ships with the application, such as `resources/terms.pdf`. A relative path
    /// resolves against the application's base path when the email is sent, including on a queue
    /// worker.
    pub fn from_path(path: impl Into<PathBuf>) -> Self {
        Self::new(Source::Path { path: path.into() })
    }

    /// Attach a file that's downloaded when the email is sent: by Resend itself, or by the
    /// transport otherwise. The URL must use HTTPS and can't include credentials, or the send
    /// fails.
    pub fn from_url(url: impl Into<String>) -> Self {
        Self::new(Source::Url { url: url.into() })
    }

    /// Attach an uploaded file. Reads it now, since the upload's temporary file is deleted when
    /// the request finishes. The name is the upload's client name, and the content type is the
    /// one its bytes show, not the one the browser claimed.
    ///
    /// ```no_run
    /// use laravel::OrAbort;
    /// use laravel::http::Request;
    /// use laravel::mail::Attachment;
    ///
    /// # async fn example(request: Request) -> laravel::Result<()> {
    /// let screenshot = Attachment::from_upload(request.file("screenshot").or_abort(422)?).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the upload is larger than 25 MiB, or can't be read.
    pub async fn from_upload(file: &UploadedFile) -> Result<Self> {
        if file.size() > LIMIT {
            return Err(too_large(file.client_name()));
        }
        let contents = file.bytes().await?;
        let name = match file.client_name() {
            "" => "attachment",
            name => name,
        };

        let attachment = Self::from_bytes(contents, name);
        Ok(match file.content_type() {
            Some(content_type) => attachment.content_type(content_type),
            None => attachment,
        })
    }

    fn new(source: Source) -> Self {
        Self {
            source,
            name: None,
            content_type: None,
            content_id: None,
        }
    }

    /// The file name the recipient sees. Defaults to the last segment of the attachment's path or URL.
    #[must_use]
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// The content type, such as `application/pdf`. Defaults to a guess from the file name.
    #[must_use]
    pub fn content_type(mut self, content_type: impl Into<String>) -> Self {
        self.content_type = Some(content_type.into());
        self
    }

    pub(super) fn inline(mut self, content_id: String) -> Self {
        self.content_id = Some(content_id);
        self
    }

    /// The file name the recipient sees: the one you gave, or the last segment of the path or URL,
    /// or `attachment` when that's empty.
    #[must_use]
    pub fn file_name(&self) -> &str {
        if let Some(name) = &self.name {
            return name;
        }

        let path = match &self.source {
            Source::Bytes { .. } => "",
            Source::Path { path } => path.file_name().and_then(|name| name.to_str()).unwrap_or_default(),
            Source::Storage { path, .. } => path,
            Source::Url { url } => url.split(['?', '#']).next().unwrap_or_default(),
        };
        match path.rsplit('/').next() {
            Some(name) if !name.is_empty() => name,
            _ => "attachment",
        }
    }

    /// The content type: the one you gave, or a guess from the file name, or
    /// `application/octet-stream` when the name doesn't suggest one.
    #[must_use]
    pub fn mime_type(&self) -> &str {
        self.content_type.as_deref().unwrap_or_else(|| {
            mime_guess::from_path(self.file_name())
                .first_raw()
                .unwrap_or("application/octet-stream")
        })
    }

    /// The content ID an inline image is shown by, as `<img src="cid:logo">`, or `None` for an
    /// ordinary attachment.
    #[must_use]
    pub fn content_id(&self) -> Option<&str> {
        self.content_id.as_deref()
    }

    /// The URL of an attachment made with [`from_url`](Self::from_url), for transports whose
    /// provider downloads files itself.
    #[must_use]
    pub fn url(&self) -> Option<&str> {
        match &self.source {
            Source::Url { url } => Some(url),
            Source::Bytes { .. } | Source::Path { .. } | Source::Storage { .. } => None,
        }
    }

    /// The attachment's contents. Downloads a URL attachment with the HTTP client. Attachments of
    /// an email that a transport receives are already read, except URLs.
    ///
    /// The 25 MiB limit applies to this attachment alone. A transport that downloads several URL
    /// attachments counts them against the email's total with [`Email::to_mime`](super::Email::to_mime).
    ///
    /// # Errors
    ///
    /// Fails when the file can't be read or downloaded, or is larger than 25 MiB.
    pub async fn bytes(&self) -> Result<Bytes> {
        let mut limit = LIMIT;
        self.read_within(&mut limit).await
    }

    /// Read the contents within what's left of the email's limit, and count them against it.
    pub(super) async fn read_within(&self, remaining: &mut u64) -> Result<Bytes> {
        let data = match &self.source {
            Source::Bytes { data } => data.clone(),
            Source::Path { path } => read_path(path, *remaining).await?,
            Source::Storage { disk, path } => read_storage(disk.as_deref(), path, *remaining).await?,
            Source::Url { url } => download(url, self.file_name(), *remaining).await?,
        };
        let size = data.len() as u64;
        if size > *remaining {
            return Err(too_large(self.file_name()));
        }

        *remaining -= size;
        Ok(data)
    }

    /// How many bytes the attachment holds in memory, before any file is read.
    pub(super) fn held_size(&self) -> u64 {
        match &self.source {
            Source::Bytes { data } => data.len() as u64,
            Source::Path { .. } | Source::Storage { .. } | Source::Url { .. } => 0,
        }
    }

    /// Read a storage or local file into memory, within what's left of the email's limit.
    pub(super) async fn load(&mut self, remaining: &mut u64) -> Result<()> {
        if self.url().is_some() {
            return Ok(());
        }
        let data = self.read_within(remaining).await?;

        if self.name.is_none() {
            self.name = Some(self.file_name().to_owned());
        }
        self.source = Source::Bytes { data };

        Ok(())
    }

    pub(super) fn check(&self) -> Result<()> {
        super::check_line(self.file_name(), "an attachment's file name")?;
        super::check_line(self.mime_type(), "an attachment's content type")?;
        if let Some(content_id) = &self.content_id {
            super::check_token(content_id, "an inline image's content ID")?;
        }
        if let Source::Url { url } = &self.source {
            let parsed = url::Url::parse(url).ok();
            let secure = parsed.is_some_and(|url| {
                url.scheme() == "https" && url.has_host() && url.username().is_empty() && url.password().is_none()
            });
            if !secure {
                return Err(crate::error::fail(format!(
                    "the attachment `{}` must use HTTPS and can't include credentials in its URL",
                    self.file_name().escape_debug()
                )));
            }
        }

        Ok(())
    }
}

impl fmt::Debug for Attachment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("Attachment");
        debug
            .field("name", &self.file_name())
            .field("content_type", &self.mime_type());
        match &self.source {
            Source::Bytes { data } => debug.field("size", &data.len()),
            Source::Path { path } => debug.field("path", path),
            Source::Storage { disk, path } => debug.field("disk", disk).field("path", path),
            Source::Url { url } => debug.field("url", url),
        };
        if let Some(content_id) = &self.content_id {
            debug.field("content_id", content_id);
        }

        debug.finish()
    }
}

async fn read_path(path: &std::path::Path, limit: u64) -> Result<Bytes> {
    let path = crate::config().app.base_path.join(path);
    let size = tokio::fs::metadata(&path)
        .await
        .map_err(|error| unreadable(&path, error))?
        .len();
    if size > limit {
        return Err(too_large(&path.display().to_string()));
    }

    let contents = tokio::fs::read(&path).await.map_err(|error| unreadable(&path, error))?;
    Ok(Bytes::from(contents))
}

async fn read_storage(disk: Option<&str>, path: &str, limit: u64) -> Result<Bytes> {
    let disk = match disk {
        Some(name) => crate::storage::disk(name)?,
        None => crate::storage::default_disk()?,
    };

    match disk.get_with_limit(path, limit).await {
        Err(error) if error.is::<crate::storage::TooLarge>() => Err(too_large(path)),
        read => read,
    }
}

/// Download a URL attachment, stopping as soon as it passes the limit. Errors name the file, not
/// the URL, whose query can hold a signature.
async fn download(url: &str, name: &str, limit: u64) -> Result<Bytes> {
    let response = crate::http::client::get(url)
        .timeout(Duration::from_secs(30))
        .ensure_successful()
        .stream()
        .await?;
    let declared = response
        .header("content-length")
        .and_then(|length| length.parse::<u64>().ok());
    if declared.is_some_and(|length| length > limit) {
        return Err(too_large(name));
    }

    let mut contents = BytesMut::new();
    let mut chunks = response.chunks();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk?;
        if (contents.len() + chunk.len()) as u64 > limit {
            return Err(too_large(name));
        }
        contents.extend_from_slice(&chunk);
    }

    Ok(contents.freeze())
}

fn unreadable(path: &std::path::Path, error: std::io::Error) -> Error {
    Error::new(
        500,
        anyhow::Error::new(error).context(format!("couldn't read the attachment `{}`", path.display())),
    )
}

pub(super) fn too_large(name: &str) -> Error {
    Error::new(
        413,
        crate::queue::delivery::Refused(format!(
            "the attachment `{name}` would take the email's attachments over 25 MiB"
        )),
    )
}

mod base64_bytes {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use bytes::Bytes;
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(data: &Bytes, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(data))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Bytes, D::Error> {
        let encoded = String::deserialize(deserializer)?;

        STANDARD
            .decode(encoded)
            .map(Bytes::from)
            .map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_content_types_default_from_the_path_or_url() {
        assert_eq!(Attachment::from_storage("invoices/2026/42.pdf").file_name(), "42.pdf");
        assert_eq!(
            Attachment::from_storage("invoices/2026/42.pdf").mime_type(),
            "application/pdf"
        );
        assert_eq!(
            Attachment::from_url("https://cdn.example.com/a/brochure.pdf?v=2#page=1").file_name(),
            "brochure.pdf"
        );
        assert_eq!(
            Attachment::from_url("https://cdn.example.com/").file_name(),
            "attachment"
        );
        assert_eq!(Attachment::from_path("resources/terms.pdf").file_name(), "terms.pdf");
        let renamed = Attachment::from_bytes("a,b", "data").name("report.csv");
        assert_eq!((renamed.file_name(), renamed.mime_type()), ("report.csv", "text/csv"));
        assert_eq!(
            Attachment::from_bytes("", "blob").mime_type(),
            "application/octet-stream"
        );
    }

    #[test]
    fn urls_must_be_https_without_credentials() {
        assert!(Attachment::from_url("https://cdn.example.com/a.pdf").check().is_ok());
        assert!(Attachment::from_url("http://cdn.example.com/a.pdf").check().is_err());
        assert!(
            Attachment::from_url("https://user:pass@cdn.example.com/a.pdf")
                .check()
                .is_err()
        );
        assert!(Attachment::from_url("not a url").check().is_err());
    }

    #[test]
    fn names_and_content_types_reject_line_breaks() {
        assert!(Attachment::from_bytes("", "a\r\nb.pdf").check().is_err());
        assert!(
            Attachment::from_bytes("", "a.pdf")
                .content_type("text/plain\r\nX: y")
                .check()
                .is_err()
        );
    }

    #[test]
    fn bytes_survive_serialization() {
        let attachment = Attachment::from_bytes(vec![0, 159, 146, 150], "data.bin");
        let encoded = list::serialize(&[attachment], serde_json::value::Serializer).unwrap();
        let decoded = list::deserialize(encoded).unwrap().remove(0);

        let Source::Bytes { data } = decoded.source else {
            panic!("bytes stay bytes");
        };
        assert_eq!(&data[..], [0, 159, 146, 150]);
        assert_eq!(decoded.name.as_deref(), Some("data.bin"));
    }

    #[tokio::test]
    async fn downloads_stop_once_the_body_passes_the_limit() {
        let chunks = futures_util::stream::repeat_with(|| Ok::<_, std::io::Error>(Bytes::from(vec![0_u8; 64 * 1024])));
        let server = axum::Router::new().fallback(move || async move { axum::body::Body::from_stream(chunks) });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/endless.bin", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
        let app = crate::Application::configure()
            .replace_env(crate::config::Env::default())
            .create();

        let download = app.scope(async || Attachment::from_url(url).bytes().await);
        let error = tokio::time::timeout(Duration::from_secs(5), download)
            .await
            .expect("the download stops at the limit")
            .unwrap_err();

        assert_eq!(error.status(), 413, "{error}");
    }
}
