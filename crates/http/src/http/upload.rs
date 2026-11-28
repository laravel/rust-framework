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
use super::middleware::limits;
use super::request::{BodyKind, is_over_limit};
use crate::error::{Error, Result};
use crate::http::client::Attachment;

/// A file uploaded with a `multipart/form-data` form. You get one as a field of a
/// [validated struct](crate::validation), with the file's validation rules on that field.
///
/// ```no_run
/// use laravel::http::UploadedFile;
/// use laravel::validation::{Valid, Validate};
///
/// #[derive(serde::Deserialize, Validate)]
/// #[validate(anyone)]
/// struct UpdateAvatar {
///     #[validate(required, max_kilobytes = 2048)]
///     avatar: UploadedFile,
/// }
///
/// async fn update_avatar(Valid(form): Valid<UpdateAvatar>) -> String {
///     let avatar = form.avatar;
///     let image = avatar.content_type().is_some_and(|kind| kind.starts_with("image/"));
///     let name = avatar.client_name();
///
///     format!("{name} ({} bytes, an image: {image})", avatar.size())
/// }
/// ```
///
/// Laravel writes the upload to a temporary file as it arrives, rather than keeping it in memory.
/// Clones share that file, and Laravel deletes it once the request and every clone are done with
/// it. To keep the upload, copy it to a storage disk with [`store`](UploadedFile::store).
///
/// Temporary files go in the system's temporary directory, which you may change with the `TMPDIR`
/// environment variable. Some containers keep that directory in memory, so make sure it has room
/// for the largest uploads.
#[derive(Clone)]
pub struct UploadedFile(Arc<Stored>);

struct Stored {
    path: TempPath,
    client_name: String,
    client_content_type: Option<String>,
    size: u64,
    detected: Option<infer::Type>,
}

impl UploadedFile {
    /// Copy this upload into a directory of the default disk, under a random name. The name gets
    /// an [`extension`](Self::extension) when the file's contents are a recognized format.
    ///
    /// To use another disk, call `.disk("s3")` before awaiting. Awaiting returns the file's path
    /// relative to the disk's root, such as `avatars/7kQ2...x9.png`.
    ///
    /// ```no_run
    /// use laravel::http::UploadedFile;
    ///
    /// async fn store_avatar(avatar: &UploadedFile) -> laravel::Result<String> {
    ///     avatar.store("avatars").disk("public").await
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Awaiting fails when the disk isn't configured, the path is invalid, the upload can't be
    /// read, or the disk can't be written.
    ///
    /// # Panics
    ///
    /// Awaiting panics outside an application context.
    #[track_caller]
    pub fn store(&self, directory: impl Into<String>) -> PendingStore<'_> {
        PendingStore {
            file: self,
            directory: directory.into(),
            name: None,
            disk: None,
            caller: std::panic::Location::caller(),
        }
    }

    /// Copy this upload into a directory of the default disk, under the name you give. To use
    /// another disk, call `.disk("s3")` before awaiting.
    ///
    /// # Errors
    ///
    /// Fails as [`store`](Self::store) does.
    ///
    /// # Panics
    ///
    /// Panics as [`store`](Self::store) does.
    #[track_caller]
    pub fn store_as(&self, directory: impl Into<String>, name: impl Into<String>) -> PendingStore<'_> {
        PendingStore {
            name: Some(name.into()),
            ..self.store(directory)
        }
    }

    /// The file's name on the user's computer. It's the part of the name the browser sent after
    /// the last `/` or `\`, so it's never a path into another directory. The user still chooses the
    /// name, and it may be `..`, so never use it as a file name without changing it.
    #[must_use]
    pub fn client_name(&self) -> &str {
        &self.0.client_name
    }

    /// The extension of the file's name on the user's computer, if it has one.
    #[must_use]
    pub fn client_extension(&self) -> Option<&str> {
        Path::new(&self.0.client_name)
            .extension()
            .and_then(|extension| extension.to_str())
    }

    /// The content type the browser sent, which the user controls. For the type detected from the
    /// file's bytes, use [`content_type`](Self::content_type).
    #[must_use]
    pub fn client_content_type(&self) -> Option<&str> {
        self.0.client_content_type.as_deref()
    }

    /// The file's content type, detected from its bytes, such as `image/png`. Returns `None`
    /// unless the bytes are in a recognized format, such as an image, audio, video, archive, or
    /// document. Plain text isn't a recognized format.
    #[must_use]
    pub fn content_type(&self) -> Option<&str> {
        self.0.detected.map(|detected| detected.mime_type())
    }

    /// The extension for the file's content, detected from its bytes, such as `png`, whatever name
    /// the user gave the file. Returns `None` when [`content_type`](Self::content_type) does.
    #[must_use]
    pub fn extension(&self) -> Option<&str> {
        self.0.detected.map(|detected| detected.extension())
    }

    /// The file's size, in bytes.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.0.size
    }

    /// The temporary file's path. Laravel deletes the file once the request and every clone are
    /// done with it.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0.path
    }

    /// The file's contents.
    ///
    /// # Errors
    ///
    /// Fails when the file can't be read.
    pub async fn bytes(&self) -> std::io::Result<Vec<u8>> {
        tokio::fs::read(&self.0.path).await
    }
}

/// An upload waiting to be copied to a storage disk, from [`UploadedFile::store`] or
/// [`UploadedFile::store_as`]. Awaiting it copies the file and returns its path on the disk.
#[derive(Debug)]
#[must_use = "an upload is not persisted until awaited"]
pub struct PendingStore<'a> {
    pub(crate) file: &'a UploadedFile,
    pub(crate) directory: String,
    pub(crate) name: Option<String>,
    pub(crate) disk: Option<String>,
    pub(crate) caller: &'static std::panic::Location<'static>,
}

impl PendingStore<'_> {
    /// Copy to this configured disk, such as `"s3"`, instead of the default.
    pub fn disk(mut self, name: impl Into<String>) -> Self {
        self.disk = Some(name.into());
        self
    }
}

/// Only [`Request::validate`](crate::http::Request::validate) and the extractors that call it can
/// decode a file, because files aren't part of the input.
impl<'de> serde::Deserialize<'de> for UploadedFile {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct FileVisitor;

        impl serde::de::Visitor<'_> for FileVisitor {
            type Value = UploadedFile;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an uploaded file")
            }

            fn visit_str<E: serde::de::Error>(self, token: &str) -> std::result::Result<UploadedFile, E> {
                decoded(token).ok_or_else(|| E::custom("expected an uploaded file"))
            }
        }

        deserializer.deserialize_str(FileVisitor)
    }
}

impl fmt::Debug for UploadedFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UploadedFile")
            .field("client_name", &self.0.client_name)
            .field("size", &self.0.size)
            .field("content_type", &self.content_type())
            .finish_non_exhaustive()
    }
}

fn base_name(name: &str) -> String {
    name.rsplit(['/', '\\']).next().unwrap_or_default().to_owned()
}

/// A request's uploaded files, by their input path, such as `avatar`, or `photos.0` for the first
/// file of `photos[]`.
#[derive(Debug, Clone, Default)]
pub struct Files(Arc<Vec<(String, UploadedFile)>>);

impl Files {
    pub(crate) fn get(&self, path: &str) -> Option<&UploadedFile> {
        self.0.iter().find(|(name, _)| name == path).map(|(_, file)| file)
    }

    pub(crate) fn list(&self, path: &str) -> Vec<&UploadedFile> {
        self.0
            .iter()
            .filter(|(name, _)| {
                name == path
                    || name
                        .strip_prefix(path)
                        .and_then(|rest| rest.strip_prefix('.'))
                        // The same entries a list decodes from, which include `+1`...
                        .is_some_and(|index| index.parse::<usize>().is_ok())
            })
            .map(|(_, file)| file)
            .collect()
    }

    /// `input` with an entry at each step of every file's path that the text input leaves out,
    /// such as `photos.0`, `cover.photo`, or a field's alias, so validation reaches the rules of
    /// the field, list item, or nested field that holds the file. A step where the text input
    /// has text stays as it is, so the text fails the field's shape instead of hiding the files.
    pub(crate) fn shape<'a>(&self, input: &'a Map<String, Value>) -> std::borrow::Cow<'a, Map<String, Value>> {
        if self.0.is_empty() {
            return std::borrow::Cow::Borrowed(input);
        }

        let mut input = input.clone();
        for (path, _) in self.0.iter() {
            slot(&mut input, path);
        }
        std::borrow::Cow::Owned(input)
    }

    /// The paths where a file meets other input, in upload order: a value at the file's path, text
    /// at a step before it, or another file under it. Decoding can hold only one of them there, so
    /// validation rejects each path instead of checking one and handing the handler the other.
    pub(crate) fn overlaps(&self, input: &Map<String, Value>) -> Vec<String> {
        let mut overlaps: Vec<String> = Vec::new();
        for (path, _) in self.0.iter() {
            let mut steps = path.match_indices('.').map(|(end, _)| &path[..end]);
            let text = steps
                .find(|step| input::get(input, step).is_some_and(|value| !value.is_object() && !value.is_array()))
                .or_else(|| input::get(input, path).map(|_| path.as_str()));
            let file_under = || {
                self.0.iter().any(|(other, _)| {
                    other
                        .strip_prefix(path.as_str())
                        .is_some_and(|rest| rest.starts_with('.'))
                })
            };
            if let Some(overlap) = text.or_else(|| file_under().then_some(path.as_str()))
                && !overlaps.iter().any(|known| known == overlap)
            {
                overlaps.push(overlap.to_owned());
            }
        }
        overlaps
    }

    /// Decode `input` with each file in it, for `UploadedFile` fields of validated structs.
    /// Each file's path holds a token naming it, which `UploadedFile` exchanges for the file while
    /// `decode` runs. Tokens start with a random key chosen for this decode, so text that a client
    /// submits can't name a file, not even one of this request's files under another field.
    ///
    /// The steps to each file take the shape [`shape`](Self::shape) gave validation, and a token
    /// goes only where the text input has no value, so the decoded value is the one validation
    /// checked: text under a file's name stays text.
    pub(crate) fn decode<T>(&self, input: &Map<String, Value>, decode: impl FnOnce(&Map<String, Value>) -> T) -> T {
        if self.0.is_empty() {
            return decode(input);
        }

        let mut key = [0; 16];
        getrandom::fill(&mut key).expect("the operating system couldn't provide random bytes");
        let prefix = format!("{UPLOAD_TOKEN}{}:", hex::encode(key));

        let mut input = input.clone();
        for (path, _) in self.0.iter() {
            if let Some((target, true)) = slot(&mut input, path) {
                *target = Value::String(format!("{prefix}{path}"));
            }
        }

        let _decoding = Decoding(DECODING.replace(Some((prefix, self.clone()))));
        decode(&input)
    }
}

/// The value at a file's dotted `path` in `input`, and whether the text input left it out. A step
/// that the text input leaves out or holds null at becomes an object, and a list that the path
/// indexes past its end becomes an object keyed by index that keeps the list's entries. Returns
/// `None` when a step before the file holds text.
fn slot<'a>(input: &'a mut Map<String, Value>, path: &str) -> Option<(&'a mut Value, bool)> {
    let mut segments = path.split('.');
    let first = segments.next().unwrap_or_default();
    let mut left_out = !input.contains_key(first);
    let mut target = input.entry(first).or_insert(Value::Null);
    for segment in segments {
        if target.is_null() {
            *target = Value::Object(Map::new());
        }
        if let Value::Array(items) = target
            && segment.parse::<usize>().map_or(true, |index| index >= items.len())
        {
            let items = std::mem::take(items).into_iter().enumerate();
            *target = Value::Object(items.map(|(index, item)| (index.to_string(), item)).collect());
        }
        (target, left_out) = match target {
            Value::Array(items) => (&mut items[segment.parse::<usize>().unwrap_or_default()], false),
            Value::Object(object) => {
                let left_out = !object.contains_key(segment);
                (object.entry(segment).or_insert(Value::Null), left_out)
            }
            _ => return None,
        };
    }
    Some((target, left_out))
}

/// Restores the files that were decoding, even when decoding panics, so a later decode on this
/// thread can't see this request's files.
struct Decoding(Option<(String, Files)>);

impl Drop for Decoding {
    fn drop(&mut self) {
        DECODING.set(self.0.take());
    }
}

pub(crate) const UPLOAD_TOKEN: &str = "\0laravel-upload:";

std::thread_local! {
    static DECODING: std::cell::RefCell<Option<(String, Files)>> = const { std::cell::RefCell::new(None) };
}

/// The file a token from [`Files::decode`] names, while it decodes.
fn decoded(token: &str) -> Option<UploadedFile> {
    DECODING.with_borrow(|decoding| {
        let (prefix, files) = decoding.as_ref()?;
        files.get(token.strip_prefix(prefix.as_str())?).cloned()
    })
}

const SNIFFED: usize = 8192;

/// Read a `multipart/form-data` body. Its text fields become input, as a form's fields do, up to
/// `text_limit` bytes together, and its files are written to temporary files.
pub async fn read(
    body: Body,
    content_type: &str,
    limit: usize,
    text_limit: usize,
    server: &crate::config::server::Server,
) -> Result<(Map<String, Value>, Files, usize)> {
    let boundary = multer::parse_boundary(content_type)
        .map_err(|error| crate::abort_with(StatusCode::BAD_REQUEST, format!("Invalid multipart body: {error}")))?;
    let stream = http_body_util::BodyExt::into_data_stream(http_body_util::Limited::new(body, limit));
    let mut multipart = multer::Multipart::new(stream, boundary);

    let mut fields = Vec::new();
    let mut files: Vec<(String, UploadedFile)> = Vec::new();
    let mut read = 0;
    let mut text_read = 0;

    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|error| multipart_error(&error, limit))?
    {
        let Some(name) = field.name().map(str::to_owned) else {
            continue;
        };

        let Some(client_name) = field.file_name().map(base_name) else {
            if fields.len() >= server.max_input_vars {
                return Err(input::too_many_fields(server.max_input_vars));
            }
            let mut text = Vec::new();
            while let Some(chunk) = next_chunk(&mut field, limit).await? {
                text_read += chunk.len();
                if text_read > text_limit {
                    return Err(limits::text_fields_too_large(text_limit));
                }
                text.extend_from_slice(&chunk);
            }
            read += text.len();
            fields.push((name, String::from_utf8_lossy(&text).into_owned()));
            continue;
        };
        // As with a text field, a file without a name, such as `[x]`, or nested too deeply is dropped...
        if input::key_segments(&name).is_none_or(|segments| segments[0].is_empty()) {
            continue;
        }
        let first_chunk = next_chunk(&mut field, limit).await?;

        // A file input left empty still sends a part, without a name or content...
        if client_name.is_empty() && first_chunk.is_none() {
            continue;
        }

        // Check the file count before writing so many tiny files can't fill the temporary directory first...
        if files.len() >= server.max_file_uploads {
            return Err(crate::http::middleware::limits::post_too_large(format!(
                "the form uploads more than {} files (`SERVER_MAX_FILE_UPLOADS`)",
                server.max_file_uploads
            )));
        }

        let file = store(field, first_chunk, client_name, limit).await?;
        read += file.0.size as usize;
        files.push((file_path(&name, &files), file));
    }

    Ok((input::parse_pairs(fields), Files(Arc::new(files)), read))
}

async fn store(
    mut field: multer::Field<'_>,
    first_chunk: Option<Bytes>,
    client_name: String,
    limit: usize,
) -> Result<UploadedFile> {
    let client_content_type = field.content_type().map(ToString::to_string);
    let temporary = tempfile::Builder::new()
        .prefix("laravel-upload-")
        .tempfile()
        .map_err(|error| crate::error::fail(format!("can't store the upload: {error}")))?;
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
        chunk = next_chunk(&mut field, limit).await?;
    }
    file.flush().await?;

    Ok(UploadedFile(Arc::new(Stored {
        path,
        client_name,
        client_content_type,
        size: size as u64,
        detected: infer::get(&sniffed),
    })))
}

async fn next_chunk(field: &mut multer::Field<'_>, limit: usize) -> Result<Option<Bytes>> {
    loop {
        match field.chunk().await.map_err(|error| multipart_error(&error, limit))? {
            Some(chunk) if chunk.is_empty() => {}
            chunk => return Ok(chunk),
        }
    }
}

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

fn multipart_error(error: &multer::Error, limit: usize) -> Error {
    let too_large = matches!(error, multer::Error::StreamReadFailed(source) if is_over_limit(&**source));

    if too_large {
        limits::too_large(BodyKind::Multipart, limit)
    } else {
        crate::abort_with(StatusCode::BAD_REQUEST, format!("Invalid multipart body: {error}"))
    }
}

const PEEKED: usize = 64 * 1024;

/// A text field of a multipart body, such as `_method` or `_token`, when the field comes before
/// any file. Reading the field doesn't consume the body. The returned body replays the bytes
/// already read, followed by the rest. That way, middleware writes no files, and the route reads
/// the upload once, under its own limit, even through an extractor that streams it.
///
/// One parser reads the body as it arrives, so each byte is parsed once, however the client
/// splits the body into chunks.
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

struct Peeking {
    body: Body,
    read: Vec<Bytes>,
    length: usize,
    failed: Option<axum::Error>,
}

impl Peeking {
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

/// Attach an uploaded file to an outgoing request. The client streams the file from its temporary
/// path and sends it with its original name. When the file's bytes are in a recognized format, the
/// client also sends the content type detected from them.
///
/// ```no_run
/// use laravel::http::{UploadedFile, client};
///
/// async fn forward(photo: &UploadedFile) -> laravel::Result<&'static str> {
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
        let attachment = Self::from_path(file.path()).named(file.client_name());

        match file.content_type() {
            Some(mime) => attachment.mime(mime),
            None => attachment,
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
