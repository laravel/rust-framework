//! Uploaded files: `multipart/form-data` bodies, read into input and files.

use std::convert::Infallible;
use std::fmt;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use futures_util::StreamExt;
use http::StatusCode;
use http_body::Body as _;
use serde_json::{Map, Value};
use tempfile::TempPath;
use tokio::io::AsyncWriteExt;

use super::input;
use super::request::is_over_limit;
use crate::error::{Error, Result};

/// A file uploaded with a request, from a `multipart/form-data` form.
/// Get one with [`Request::file`](crate::http::Request::file).
///
/// ```no_run
/// use laravel::http::Request;
///
/// async fn update_avatar(request: Request) -> laravel::Result<String> {
///     let Some(avatar) = request.file("avatar") else {
///         return Err(laravel::abort_with(422, "Choose an avatar."));
///     };
///
///     let image = avatar.content_type().is_some_and(|kind| kind.starts_with("image/"));
///     Ok(format!("{} ({} bytes, an image: {image})", avatar.client_name(), avatar.size()))
/// }
/// ```
///
/// The upload is written to a temporary file as it arrives, rather than
/// kept in memory, and the file is deleted when the request is done with
/// it. To keep it, use [`store`](UploadedFile::store) to copy it to a storage disk.
pub struct UploadedFile {
    path: TempPath,
    client_name: String,
    client_content_type: Option<String>,
    size: u64,
    detected: Option<infer::Type>,
}

impl UploadedFile {
    /// Persist this upload under a generated filename on the default disk.
    /// Use `.disk("s3")` before awaiting to select another disk.
    pub fn store(&self, directory: impl Into<String>) -> PendingStore<'_> {
        PendingStore {
            file: self,
            directory: directory.into(),
            name: None,
            disk: None,
        }
    }

    /// Persist this upload under an explicit filename on the default disk.
    /// Use `.disk("s3")` before awaiting to select another disk.
    pub fn store_as(&self, directory: impl Into<String>, name: impl Into<String>) -> PendingStore<'_> {
        PendingStore {
            name: Some(name.into()),
            ..self.store(directory)
        }
    }

    /// The file's name on the user's computer: the part of what the browser
    /// sent after its last `/` or `\`, so it's never a path to somewhere
    /// else. It's still the user's choice, such as `..`, so never use it as
    /// a file name as it is.
    #[must_use]
    pub fn client_name(&self) -> &str {
        &self.client_name
    }

    /// The extension of the file's name on the user's computer, if it has one.
    #[must_use]
    pub fn client_extension(&self) -> Option<&str> {
        Path::new(&self.client_name)
            .extension()
            .and_then(|extension| extension.to_str())
    }

    /// The content type the browser sent, which is the user's claim, not
    /// a fact about the file.
    #[must_use]
    pub fn client_content_type(&self) -> Option<&str> {
        self.client_content_type.as_deref()
    }

    /// The file's content type, as its bytes show it, such as `image/png`,
    /// when they're a recognized format, such as an image, audio, video,
    /// archive or document. Plain text isn't recognized.
    #[must_use]
    pub fn content_type(&self) -> Option<&str> {
        self.detected.map(|detected| detected.mime_type())
    }

    /// The extension for the file's content, as its bytes show it, such as
    /// `png`, whatever the user named it.
    #[must_use]
    pub fn extension(&self) -> Option<&str> {
        self.detected.map(|detected| detected.extension())
    }

    /// The file's size, in bytes.
    #[must_use]
    pub const fn size(&self) -> u64 {
        self.size
    }

    /// Where the uploaded file is, until the request is done with it.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The file's contents.
    ///
    /// # Errors
    ///
    /// Fails when the file can't be read.
    pub async fn bytes(&self) -> std::io::Result<Vec<u8>> {
        tokio::fs::read(&self.path).await
    }
}

/// A borrowed upload waiting to be copied into durable storage. Awaiting returns its disk-relative key.
#[must_use = "an upload is not persisted until awaited"]
pub struct PendingStore<'a> {
    file: &'a UploadedFile,
    directory: String,
    name: Option<String>,
    disk: Option<String>,
}

impl PendingStore<'_> {
    /// Select a configured disk instead of the default.
    pub fn disk(mut self, name: impl Into<String>) -> Self {
        self.disk = Some(name.into());
        self
    }
}

impl<'a> std::future::IntoFuture for PendingStore<'a> {
    type Output = crate::storage::Result<String>;
    type IntoFuture = Pin<Box<dyn std::future::Future<Output = Self::Output> + Send + 'a>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let manager = crate::storage::manager();
            let disk = match self.disk {
                Some(name) => manager.disk(&name)?,
                None => manager.default_disk()?,
            };
            match self.name {
                Some(name) => disk.put_file_as(&self.directory, self.file, &name).await,
                None => disk.put_file(&self.directory, self.file).await,
            }
        })
    }
}

impl fmt::Debug for UploadedFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UploadedFile")
            .field("client_name", &self.client_name)
            .field("size", &self.size)
            .field("content_type", &self.content_type())
            .finish_non_exhaustive()
    }
}

/// A file name sent by a client, without the directories it may have sent
/// with it: `C:\Users\taylor\photo.jpg` is `photo.jpg`, and `../../.env`
/// is `.env`.
fn base_name(name: &str) -> String {
    name.rsplit(['/', '\\']).next().unwrap_or_default().to_owned()
}

/// A request's uploaded files, by their input path: `avatar`, or
/// `photos.0` for the first of `photos[]`.
#[derive(Debug, Clone, Default)]
pub struct Files(Arc<Vec<(String, UploadedFile)>>);

impl Files {
    /// The file at a path.
    pub(crate) fn get(&self, path: &str) -> Option<&UploadedFile> {
        self.0.iter().find(|(name, _)| name == path).map(|(_, file)| file)
    }

    /// The file at a path, or the files of the list at it, in order.
    pub(crate) fn list(&self, path: &str) -> Vec<&UploadedFile> {
        self.0
            .iter()
            .filter(|(name, _)| {
                name == path
                    || name
                        .strip_prefix(path)
                        .and_then(|rest| rest.strip_prefix('.'))
                        .is_some_and(|index| !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit()))
            })
            .map(|(_, file)| file)
            .collect()
    }

    /// Every file, with its path.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &UploadedFile)> {
        self.0.iter().map(|(name, file)| (name.as_str(), file))
    }
}

/// How many of a file's first bytes are kept to recognize its format.
const SNIFFED: usize = 8192;

/// Read a `multipart/form-data` body: its text fields as input, as a form's
/// would be, up to `text_limit` bytes together, and its files into temporary files.
pub async fn read(
    body: Body,
    content_type: &str,
    limit: usize,
    text_limit: usize,
    server: &crate::config::Server,
) -> Result<(Map<String, Value>, Files, usize)> {
    let boundary = multer::parse_boundary(content_type)
        .map_err(|error| Error::msg(StatusCode::BAD_REQUEST, format!("Invalid multipart body: {error}")))?;
    let stream = http_body_util::BodyExt::into_data_stream(http_body_util::Limited::new(body, limit));
    let mut multipart = multer::Multipart::new(stream, boundary);

    let mut fields = Vec::new();
    let mut files: Vec<(String, UploadedFile)> = Vec::new();
    let mut read = 0;
    let mut text_read = 0;

    while let Some(mut field) = multipart.next_field().await.map_err(|error| multipart_error(&error))? {
        let Some(name) = field.name().map(str::to_owned) else {
            continue;
        };

        let Some(client_name) = field.file_name().map(base_name) else {
            if fields.len() >= server.max_input_vars {
                return Err(input::too_many_fields(server.max_input_vars));
            }
            // Text is kept in memory, so it's held to the in-memory limit rather than the upload limit...
            let mut text = Vec::new();
            while let Some(chunk) = next_chunk(&mut field).await? {
                text_read += chunk.len();
                if text_read > text_limit {
                    return Err(Error::msg(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "The form's text fields are over the body limit",
                    ));
                }
                text.extend_from_slice(&chunk);
            }
            read += text.len();
            fields.push((name, String::from_utf8_lossy(&text).into_owned()));
            continue;
        };
        let first_chunk = next_chunk(&mut field).await?;

        // A file input left empty still sends a part, without a name or content...
        if client_name.is_empty() && first_chunk.is_none() {
            continue;
        }

        // Check the file count before writing so many tiny files can't fill the temporary directory first...
        if files.len() >= server.max_file_uploads {
            return Err(Error::msg(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!(
                    "The form uploads more than {} files (`SERVER_MAX_FILE_UPLOADS`)",
                    server.max_file_uploads
                ),
            ));
        }

        let file = store(field, first_chunk, client_name).await?;
        read += file.size as usize;
        files.push((file_path(&name, &files), file));
    }

    Ok((input::parse_pairs(fields), Files(Arc::new(files)), read))
}

/// Write a file part to a temporary file as it arrives, keeping its first
/// bytes to recognize its format.
async fn store(mut field: multer::Field<'_>, first_chunk: Option<Bytes>, client_name: String) -> Result<UploadedFile> {
    let client_content_type = field.content_type().map(ToString::to_string);
    let temporary = tempfile::Builder::new()
        .prefix("laravel-upload-")
        .tempfile()
        .map_err(|error| {
            Error::msg(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Can't store the upload: {error}"),
            )
        })?;
    let (file, path) = temporary.into_parts();
    let mut file = tokio::fs::File::from_std(file);

    let mut size = 0;
    let mut sniffed = Vec::new();
    let mut chunk = first_chunk;
    while let Some(data) = chunk {
        if sniffed.len() < SNIFFED {
            let wanted = (SNIFFED - sniffed.len()).min(data.len());
            sniffed.extend_from_slice(&data[..wanted]);
        }
        size += data.len();
        file.write_all(&data).await?;
        chunk = next_chunk(&mut field).await?;
    }
    file.flush().await?;

    Ok(UploadedFile {
        path,
        client_name,
        client_content_type,
        size: size as u64,
        detected: infer::get(&sniffed),
    })
}

/// A file's next chunk of content, skipping empty ones, so a part without
/// content has none.
async fn next_chunk(field: &mut multer::Field<'_>) -> Result<Option<Bytes>> {
    loop {
        match field.chunk().await.map_err(|error| multipart_error(&error))? {
            Some(chunk) if chunk.is_empty() => {}
            chunk => return Ok(chunk),
        }
    }
}

/// A file's input path: `photos[]` is `photos.0`, then `photos.1`, as its
/// place in the list.
fn file_path(name: &str, files: &[(String, UploadedFile)]) -> String {
    let mut path = String::new();

    for segment in input::key_segments(name).unwrap_or_else(|| vec![name.to_owned()]) {
        let segment = if segment.is_empty() {
            let prefix = format!("{path}.");
            let count = files
                .iter()
                .filter_map(|(existing, _)| existing.strip_prefix(&prefix))
                .filter_map(|rest| rest.split('.').next())
                .collect::<std::collections::HashSet<_>>()
                .len();
            count.to_string()
        } else {
            segment
        };

        if !path.is_empty() {
            path.push('.');
        }
        path.push_str(&segment);
    }

    path
}

fn multipart_error(error: &multer::Error) -> Error {
    let too_large = matches!(error, multer::Error::StreamReadFailed(source) if is_over_limit(&**source));

    if too_large {
        Error::msg(StatusCode::PAYLOAD_TOO_LARGE, "length limit exceeded")
    } else {
        Error::msg(StatusCode::BAD_REQUEST, format!("Invalid multipart body: {error}"))
    }
}

/// How much of a multipart body is read, at most, looking for a field.
const PEEKED: usize = 64 * 1024;

/// A text field of a multipart body, such as `_method` or `_token`, if it
/// comes before any file. It doesn't consume the body. The body returned
/// replays what was read, followed by the rest. So middleware writes no files,
/// and the route reads the upload once, under its own limit, even through an
/// extractor that streams it.
///
/// One parser reads the body as it arrives, so each byte is parsed once,
/// however the client splits it up.
pub async fn peek_field(body: Body, content_type: &str, name: &str) -> (Option<String>, Body) {
    let Ok(boundary) = multer::parse_boundary(content_type) else {
        return (None, body);
    };

    let peeking = Arc::new(Mutex::new(Peeking {
        body,
        read: Vec::new(),
        length: 0,
        failed: None,
    }));

    let value = {
        let source = Arc::clone(&peeking);
        let stream = futures_util::stream::poll_fn(move |cx| {
            source.lock().unwrap_or_else(PoisonError::into_inner).poll_next(cx)
        });
        let mut multipart = multer::Multipart::new(stream, boundary);

        // Stop at the first file, the peek limit or invalid multipart data without consuming the remaining body...
        loop {
            match multipart.next_field().await {
                Ok(Some(field)) if field.file_name().is_none() => {
                    let is_wanted = field.name() == Some(name);
                    match field.text().await {
                        Ok(value) if is_wanted => break Some(value),
                        Ok(_) => {}
                        Err(_) => break None,
                    }
                }
                _ => break None,
            }
        }
    };

    let mut peeking = peeking.lock().unwrap_or_else(PoisonError::into_inner);
    let read = std::mem::take(&mut peeking.read);
    let failed = peeking.failed.take();
    let rest = std::mem::take(&mut peeking.body);

    let replayed = futures_util::stream::iter(read.into_iter().map(Ok))
        .chain(futures_util::stream::iter(failed.map(Err)))
        .chain(rest.into_data_stream());

    (value, Body::from_stream(replayed))
}

/// A body being peeked at: what's left of it, and what's been read.
struct Peeking {
    body: Body,
    read: Vec<Bytes>,
    length: usize,
    /// An error reading the body, kept to replay in its place.
    failed: Option<axum::Error>,
}

impl Peeking {
    /// The next chunk for the parser, recorded to replay. The parser sees
    /// the end once enough has been read, or when reading fails, and the
    /// failure is replayed for the route.
    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Bytes, Infallible>>> {
        loop {
            if self.length >= PEEKED || self.failed.is_some() {
                return Poll::Ready(None);
            }

            match Pin::new(&mut self.body).poll_frame(cx) {
                Poll::Ready(Some(Ok(frame))) => {
                    if let Ok(data) = frame.into_data() {
                        self.length += data.len();
                        self.read.push(data.clone());
                        return Poll::Ready(Some(Ok(data)));
                    }
                }
                Poll::Ready(Some(Err(error))) => self.failed = Some(error),
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use http_body_util::BodyExt;

    use super::*;

    const CONTENT_TYPE: &str = "multipart/form-data; boundary=b";

    fn form(filler: usize) -> String {
        format!(
            concat!(
                "--b\r\nContent-Disposition: form-data; name=\"bio\"\r\n\r\n{}\r\n",
                "--b\r\nContent-Disposition: form-data; name=\"_method\"\r\n\r\nPUT\r\n",
                "--b\r\nContent-Disposition: form-data; name=\"avatar\"; filename=\"a.png\"\r\n\r\npng\r\n",
                "--b--\r\n",
            ),
            "x".repeat(filler)
        )
    }

    /// A body that arrives in pieces of a given size: a byte at a time, as
    /// a slow or hostile client can send one.
    fn in_pieces(body: &str, size: usize) -> Body {
        let pieces: Vec<Result<Bytes, Infallible>> = body
            .as_bytes()
            .chunks(size)
            .map(|piece| Ok(Bytes::copy_from_slice(piece)))
            .collect();
        Body::from_stream(futures_util::stream::iter(pieces))
    }

    async fn replayed(body: Body) -> String {
        String::from_utf8(body.collect().await.unwrap().to_bytes().to_vec()).unwrap()
    }

    #[tokio::test]
    async fn a_trickled_body_is_parsed_once_and_replayed_whole() {
        let form = form(60_000);

        let (method, body) = tokio::time::timeout(
            Duration::from_secs(5),
            peek_field(in_pieces(&form, 1), CONTENT_TYPE, "_method"),
        )
        .await
        .expect("each byte is parsed once, not once for every byte after it");

        assert_eq!(method.as_deref(), Some("PUT"));
        assert_eq!(replayed(body).await, form);
    }

    #[tokio::test]
    async fn only_so_much_is_read_looking_for_the_method() {
        let form = form(PEEKED + 1);

        let (method, body) = peek_field(in_pieces(&form, 1024), CONTENT_TYPE, "_method").await;

        assert_eq!(method, None);
        assert_eq!(replayed(body).await, form);
    }
}
