use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::http::{IntoResponse, Response};
use crate::time::MomentInternals as _;
use axum::body::Body;
use futures_util::{StreamExt, stream};
use http::{HeaderMap, HeaderValue, Method, StatusCode, header};

use super::disk::{Backend, Store, normalize};
use super::{ByteStream, Disk, error};
use crate::config::filesystems::{DiskConfig, Filesystems, LocalDisk};
use crate::context::{Context, Internals};
use crate::http::file::content_disposition;
use crate::routing::{signed, url::encode_segment};
use crate::time::Moment;

/// A temporary upload URL that [`Disk::temporary_upload_url`] or
/// [`Disk::temporary_upload_url_with`] returns, along with the method and headers that the client
/// must send with it unchanged.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SignedRequest {
    /// The signed URL to upload to. For an S3 or Laravel Cloud disk, the URL points at the bucket's
    /// endpoint.
    pub url: String,
    /// The method to send, which is always `PUT`.
    pub method: Method,
    /// The headers to send, which the signature covers.
    pub headers: HeaderMap,
}

/// Response header overrides for a temporary download URL, passed to
/// [`Disk::temporary_url_with`] and [`storage::temporary_url_with`](super::temporary_url_with).
///
/// On S3 and Laravel Cloud disks, each option maps to the matching `response-*` query parameter
/// covered by the AWS Signature Version 4 signature. On a local mounted disk, the options are
/// signed into the query string and applied to the response headers when the file is served.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
#[must_use]
pub struct TemporaryUrlOptions {
    pub(crate) content_type: Option<String>,
    pub(crate) content_disposition: Option<String>,
    pub(crate) cache_control: Option<String>,
    pub(crate) content_encoding: Option<String>,
    pub(crate) content_language: Option<String>,
}

impl TemporaryUrlOptions {
    /// Creates an empty set of download URL options.
    pub fn new() -> Self {
        Self::default()
    }

    /// Overrides the response `Content-Type` header (`response-content-type` on S3).
    pub fn content_type(mut self, value: impl Into<String>) -> Self {
        self.content_type = Some(value.into());
        self
    }

    /// Overrides the response `Content-Disposition` header (`response-content-disposition` on S3).
    pub fn content_disposition(mut self, value: impl Into<String>) -> Self {
        self.content_disposition = Some(value.into());
        self
    }

    /// Overrides the response `Cache-Control` header (`response-cache-control` on S3).
    pub fn cache_control(mut self, value: impl Into<String>) -> Self {
        self.cache_control = Some(value.into());
        self
    }

    /// Overrides the response `Content-Encoding` header (`response-content-encoding` on S3).
    pub fn content_encoding(mut self, value: impl Into<String>) -> Self {
        self.content_encoding = Some(value.into());
        self
    }

    /// Overrides the response `Content-Language` header (`response-content-language` on S3).
    pub fn content_language(mut self, value: impl Into<String>) -> Self {
        self.content_language = Some(value.into());
        self
    }

    pub(crate) fn validate(&self) -> crate::Result<()> {
        for (name, value) in self.response_query_pairs() {
            validate_header_option(name, value)?;
        }
        Ok(())
    }

    /// Returns the S3/local `response-*` query pairs in deterministic lexicographical key order.
    pub(crate) fn response_query_pairs(&self) -> Vec<(&'static str, &str)> {
        let mut pairs = Vec::new();
        if let Some(value) = &self.cache_control {
            pairs.push(("response-cache-control", value.as_str()));
        }
        if let Some(value) = &self.content_disposition {
            pairs.push(("response-content-disposition", value.as_str()));
        }
        if let Some(value) = &self.content_encoding {
            pairs.push(("response-content-encoding", value.as_str()));
        }
        if let Some(value) = &self.content_language {
            pairs.push(("response-content-language", value.as_str()));
        }
        if let Some(value) = &self.content_type {
            pairs.push(("response-content-type", value.as_str()));
        }
        pairs
    }
}

/// Signed request header options for a temporary upload URL, passed to
/// [`Disk::temporary_upload_url_with`] and
/// [`storage::temporary_upload_url_with`](super::temporary_upload_url_with).
///
/// Each configured header is covered by the signature and returned in [`SignedRequest::headers`],
/// so the browser or client must send those headers unchanged with its `PUT` request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
#[must_use]
pub struct TemporaryUploadOptions {
    pub(crate) content_type: Option<String>,
    pub(crate) cache_control: Option<String>,
    pub(crate) content_disposition: Option<String>,
}

impl TemporaryUploadOptions {
    /// Creates an empty set of upload URL options.
    pub fn new() -> Self {
        Self::default()
    }

    /// Signs and requires the upload `Content-Type` header.
    pub fn content_type(mut self, value: impl Into<String>) -> Self {
        self.content_type = Some(value.into());
        self
    }

    /// Signs and requires the upload `Cache-Control` header.
    pub fn cache_control(mut self, value: impl Into<String>) -> Self {
        self.cache_control = Some(value.into());
        self
    }

    /// Signs and requires the upload `Content-Disposition` header.
    pub fn content_disposition(mut self, value: impl Into<String>) -> Self {
        self.content_disposition = Some(value.into());
        self
    }

    pub(crate) fn validate(&self) -> crate::Result<()> {
        for (name, value) in self.signed_header_pairs() {
            validate_header_option(name.as_str(), value)?;
        }
        Ok(())
    }

    /// Returns `(header_name, value)` pairs in deterministic lowercase header name order.
    pub(crate) fn signed_header_pairs(&self) -> Vec<(header::HeaderName, &str)> {
        let mut pairs = Vec::new();
        if let Some(value) = &self.cache_control {
            pairs.push((header::CACHE_CONTROL, value.as_str()));
        }
        if let Some(value) = &self.content_disposition {
            pairs.push((header::CONTENT_DISPOSITION, value.as_str()));
        }
        if let Some(value) = &self.content_type {
            pairs.push((header::CONTENT_TYPE, value.as_str()));
        }
        pairs
    }

    fn local_query_pairs(&self) -> Vec<(&'static str, &str)> {
        let mut pairs = Vec::new();
        if let Some(value) = &self.cache_control {
            pairs.push(("upload-cache-control", value.as_str()));
        }
        if let Some(value) = &self.content_disposition {
            pairs.push(("upload-content-disposition", value.as_str()));
        }
        if let Some(value) = &self.content_type {
            pairs.push(("upload-content-type", value.as_str()));
        }
        pairs
    }
}

fn validate_header_option(name: &str, value: &str) -> crate::Result<()> {
    if value.trim().is_empty() {
        return Err(error::unsupported(format!(
            "temporary URL option `{name}` can't be empty"
        )));
    }
    if value.trim() != value {
        return Err(error::unsupported(format!(
            "temporary URL option `{name}` can't have leading or trailing whitespace"
        )));
    }
    HeaderValue::try_from(value).map_err(|_| {
        error::unsupported(format!(
            "temporary URL option `{name}` must be a valid HTTP header value"
        ))
    })?;
    Ok(())
}

/// A response that sends a file from a disk, which [`Disk::download`] and [`Disk::response`] return.
///
/// Return it from a handler. The response reads the file after the handler returns, and a missing
/// file gets a `404`. The response supports `HEAD` requests and a single byte range, and it
/// streams the file without reading it into memory.
///
/// ```no_run
/// use laravel::storage::{self, FileResponse};
///
/// pub async fn show() -> laravel::Result<FileResponse> {
///     Ok(storage::download("invoices/1042.pdf")?.name("invoice.pdf"))
/// }
/// ```
#[derive(Clone, Debug)]
#[must_use]
pub struct FileResponse {
    disk: Disk,
    path: String,
    name: String,
    attachment: bool,
    content_type: Option<String>,
}

impl FileResponse {
    /// Sets the filename that the browser shows and saves the file as. Defaults to the last
    /// segment of the file's path.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// Sets the `Content-Type` instead of the type that the disk reports. When neither is set, the
    /// response sends `application/octet-stream`.
    pub fn content_type(mut self, content_type: impl Into<String>) -> Self {
        self.content_type = Some(content_type.into());
        self
    }

    pub(crate) async fn serve(&self, method: &Method, headers: &HeaderMap) -> crate::Result<Response> {
        // A file response names what the client asked for, so a missing file is the client's 404...
        let map_not_found = |error: crate::Error| {
            if error.is::<super::NotFound>() {
                crate::abort(404)
            } else {
                error
            }
        };
        // If-Range requests get the complete representation until a strong validator is available...
        let range = if *method == Method::GET && !headers.contains_key(header::IF_RANGE) {
            headers.get(header::RANGE).and_then(|value| value.to_str().ok())
        } else {
            None
        };
        let (metadata, stream, positioned) = if *method == Method::HEAD {
            (
                self.disk.metadata(&self.path).await.map_err(map_not_found)?,
                None,
                false,
            )
        } else {
            let (file, positioned) = match &*self.disk.0 {
                Backend::Store(store) => (store.read_range(&self.path, range).await, true),
                Backend::ReadThrough { .. } => (self.disk.read_stream(&self.path).await, false),
            };
            let file = file.map_err(map_not_found)?;
            (file.metadata, Some(file.stream), positioned)
        };
        let size = metadata.size;
        let mut response = Response::new(Body::empty());
        let content_type = self
            .content_type
            .as_deref()
            .or(metadata.content_type.as_deref())
            .unwrap_or("application/octet-stream");
        let response_headers = response.headers_mut();
        response_headers.insert(header::CONTENT_TYPE, HeaderValue::try_from(content_type)?);
        response_headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        response_headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("sandbox; default-src 'none'"),
        );
        response_headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        let disposition = if self.attachment { "attachment" } else { "inline" };
        response_headers.insert(
            header::CONTENT_DISPOSITION,
            content_disposition(disposition, &self.name),
        );

        let selected = range.map(|value| byte_range(value, size)).transpose();
        let (start, length) = match selected {
            Err(()) => {
                *response.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
                response
                    .headers_mut()
                    .insert(header::CONTENT_RANGE, HeaderValue::try_from(format!("bytes */{size}"))?);
                return Ok(response);
            }
            Ok(Some(Some((start, length)))) => {
                *response.status_mut() = StatusCode::PARTIAL_CONTENT;
                response.headers_mut().insert(
                    header::CONTENT_RANGE,
                    HeaderValue::try_from(format!("bytes {start}-{}/{size}", start + length - 1))?,
                );
                (start, length)
            }
            _ => (0, size),
        };
        response
            .headers_mut()
            .insert(header::CONTENT_LENGTH, HeaderValue::from(length));
        if let Some(stream) = stream {
            *response.body_mut() = Body::from_stream(slice(stream, if positioned { 0 } else { start }, length));
        }
        Ok(response)
    }
}

#[derive(Clone)]
pub(crate) struct PendingStorage(pub Arc<FileResponse>);

impl IntoResponse for FileResponse {
    fn into_response(self) -> Response {
        let mut response = Response::new(Body::empty());
        response.extensions_mut().insert(PendingStorage(Arc::new(self)));
        response
    }
}

impl Disk {
    /// Returns a public URL for a file. A public local disk's URL is under its mount, and an S3
    /// disk's URL is under its public URL or bucket URL. A Laravel Cloud disk's URL is under its
    /// bucket's public URL. A read-through disk uses whichever disk
    /// has the file, without copying it.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let url = laravel::storage::disk("public")?.url("avatars/1.png").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the disk has no public URL, such as a local disk that isn't public, has no
    /// mount, or came from [`storage::build`](super::build). Also fails when the path is invalid,
    /// or when a read-through disk can't check its primary.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn url(&self, path: &str) -> impl Future<Output = crate::Result<String>> + Send {
        crate::error::returned_here(async move {
            let path = normalize(path, false)?;
            let store = self.read_store(&path).await?;
            if let Some(name) = store.fake_without_mount() {
                return Ok(crate::url::to(&format!("{}/{}", encode_segment(name), encode(&path))));
            }
            let base = store
                .public_url()?
                .ok_or_else(|| error::unsupported("this disk has no public URL"))?;
            let base = base.trim_end_matches('/');
            let url = format!("{base}/{}", encode(&path));
            if base.starts_with('/') {
                require_registered_mount(store, &url)?;
                return Ok(format!("{}{url}", Context::expect("storage::Disk::url()").origin()));
            }
            Ok(url)
        })
    }

    /// Returns a URL that downloads a file until `expiration`, which is a time or a span from
    /// now, such as `5.minutes()`. A local disk needs a mount, and the application signs the URL
    /// with its key. An S3 or Laravel Cloud disk returns a presigned URL to its bucket, which lasts
    /// at most seven days on Laravel Cloud.
    ///
    /// # Errors
    ///
    /// Fails when the path is invalid, when a local disk has no mount, or when the URL can't be
    /// signed.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn temporary_url(
        &self,
        path: &str,
        expiration: impl Into<Moment>,
    ) -> impl Future<Output = crate::Result<String>> + Send {
        self.temporary_url_with(path, expiration, TemporaryUrlOptions::new())
    }

    /// Returns a URL that downloads a file until `expiration` with response header overrides in
    /// `options`, such as `Content-Type`, `Content-Disposition`, or `Cache-Control`.
    ///
    /// # Errors
    ///
    /// Fails when the path is invalid, when an option contains an invalid HTTP header value, when
    /// a local disk has no mount, or when the URL can't be signed.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn temporary_url_with(
        &self,
        path: &str,
        expiration: impl Into<Moment>,
        options: TemporaryUrlOptions,
    ) -> impl Future<Output = crate::Result<String>> + Send {
        let expiration = expiration.into().time();

        crate::error::returned_here(async move {
            options.validate()?;
            let path = normalize(path, false)?;
            let store = self.read_store(&path).await?;
            Ok(signed_download_request(store, &path, expiration, &options).await?.url)
        })
    }

    /// Returns a signed request that uploads a file to `path` until `expiration`, which is a time
    /// or a span from now. Send the request's URL, method, and headers from the client unchanged.
    /// A read-through disk uploads to its primary.
    ///
    /// # Errors
    ///
    /// Fails when the path is invalid, when a local disk has no mount, or when the request can't be
    /// signed.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn temporary_upload_url(
        &self,
        path: &str,
        expiration: impl Into<Moment>,
    ) -> impl Future<Output = crate::Result<SignedRequest>> + Send {
        self.temporary_upload_url_with(path, expiration, TemporaryUploadOptions::new())
    }

    /// Returns a signed request that uploads a file to `path` until `expiration` with signed
    /// request headers in `options`, such as `Content-Type` or `Cache-Control`.
    ///
    /// Send the returned [`SignedRequest::headers`] unchanged alongside the `PUT` request.
    ///
    /// # Errors
    ///
    /// Fails when the path is invalid, when an option contains an invalid HTTP header value, when
    /// a local disk has no mount, or when the request can't be signed.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    #[track_caller]
    pub fn temporary_upload_url_with(
        &self,
        path: &str,
        expiration: impl Into<Moment>,
        options: TemporaryUploadOptions,
    ) -> impl Future<Output = crate::Result<SignedRequest>> + Send {
        let expiration = expiration.into().time();

        crate::error::returned_here(async move {
            options.validate()?;
            let path = normalize(path, false)?;
            signed_upload_request(self.write_store(), &path, expiration, &options).await
        })
    }

    /// Returns a response that sends a file as a download, named after the last segment of its
    /// path. The response reads the file after the handler returns, as [`FileResponse`]
    /// describes.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path. A file that can't be
    /// read fails the response instead.
    #[track_caller]
    pub fn download(&self, path: &str) -> crate::Result<FileResponse> {
        let mut response = self.response(path)?;
        response.attachment = true;
        Ok(response)
    }

    /// Returns a response that shows a file in the browser rather than downloading it. Otherwise,
    /// it works like [`download`](Self::download).
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path. A file that can't be
    /// read fails the response instead.
    #[track_caller]
    pub fn response(&self, path: &str) -> crate::Result<FileResponse> {
        let path = normalize(path, false)?;
        Ok(FileResponse {
            disk: self.clone(),
            name: path.rsplit('/').next().unwrap_or(&path).to_owned(),
            path,
            attachment: false,
            content_type: None,
        })
    }
}

async fn signed_download_request(
    store: &Store,
    path: &str,
    expires: SystemTime,
    options: &TemporaryUrlOptions,
) -> crate::Result<SignedRequest> {
    let mut query_pairs = vec![
        ("expires", expires.duration_since(UNIX_EPOCH)?.as_secs().to_string()),
        ("operation", "download".to_owned()),
    ];
    for (key, value) in options.response_query_pairs() {
        query_pairs.push((key, value.to_owned()));
    }
    let query = serde_urlencoded::to_string(&query_pairs)?;
    let url = if let Some(mount) = store.local_mount() {
        let path = format!("{}/{}", mount.trim_end_matches('/'), encode(path));
        require_registered_mount(store, &path)?;
        let context = Context::expect("storage temporary URLs");
        signed::sign_path(&context.config().app, context.origin(), &format!("{path}?{query}"))?
    } else if let Some(name) = store.fake_without_mount() {
        crate::url::to(&format!("{}/{}?{query}", encode_segment(name), encode(path)))
    } else {
        return match store {
            #[cfg(feature = "s3")]
            Store::S3(s3) => s3.presign_download(path, expires, options).await,
            Store::LaravelCloud(cloud) => cloud.presign_download(path, expires, options),
            Store::Local(_) => Err(error::unsupported("local disks use application-signed URLs")),
        };
    };
    Ok(SignedRequest {
        url,
        method: Method::GET,
        headers: HeaderMap::new(),
    })
}

async fn signed_upload_request(
    store: &Store,
    path: &str,
    expires: SystemTime,
    options: &TemporaryUploadOptions,
) -> crate::Result<SignedRequest> {
    let mut query_pairs = vec![
        ("expires", expires.duration_since(UNIX_EPOCH)?.as_secs().to_string()),
        ("operation", "upload".to_owned()),
    ];
    for (key, value) in options.local_query_pairs() {
        query_pairs.push((key, value.to_owned()));
    }
    let query = serde_urlencoded::to_string(&query_pairs)?;
    let url = if let Some(mount) = store.local_mount() {
        let path = format!("{}/{}", mount.trim_end_matches('/'), encode(path));
        require_registered_mount(store, &path)?;
        let context = Context::expect("storage temporary URLs");
        signed::sign_path(&context.config().app, context.origin(), &format!("{path}?{query}"))?
    } else if let Some(name) = store.fake_without_mount() {
        crate::url::to(&format!("{}/{}?{query}", encode_segment(name), encode(path)))
    } else {
        return match store {
            #[cfg(feature = "s3")]
            Store::S3(s3) => s3.presign_upload(path, expires, options).await,
            Store::LaravelCloud(cloud) => cloud.presign_upload(path, expires, options),
            Store::Local(_) => Err(error::unsupported("local disks use application-signed URLs")),
        };
    };
    let mut headers = HeaderMap::new();
    for (name, value) in options.signed_header_pairs() {
        headers.insert(name, HeaderValue::try_from(value)?);
    }
    Ok(SignedRequest {
        url,
        method: Method::PUT,
        headers,
    })
}

fn require_registered_mount(store: &Store, path: &str) -> crate::Result<()> {
    if !super::manager().owns_mount(store, path) {
        return Err(error::unsupported(
            "local URLs require a configured, named disk mount that serves the requested path",
        ));
    }
    Ok(())
}

pub fn validate(config: &Filesystems) -> Result<(), Vec<String>> {
    let mut mounts = std::collections::BTreeSet::new();
    let mut errors = Vec::new();
    for (name, disk) in &config.disks {
        if let DiskConfig::Local(local) = disk
            && let Some(mount) = &local.mount
        {
            if !mount.starts_with('/')
                || mount.ends_with('/')
                || mount.contains(['?', '#', '%', '{', '}', '\\'])
                || mount
                    .split('/')
                    .skip(1)
                    .any(|part| part.is_empty() || part == "." || part == "..")
            {
                errors.push(format!(
                    "storage disk `{name}` needs a non-root URL mount with plain path segments"
                ));
            }
            if !mounts.insert(mount) {
                errors.push(format!("storage URL mount `{mount}` is configured more than once"));
            }
        }
    }
    if errors.is_empty() { Ok(()) } else { Err(errors) }
}

pub(super) fn mounted_disk<'a>(config: &'a Filesystems, path: &str) -> Option<(&'a str, &'a LocalDisk)> {
    config
        .disks
        .iter()
        .filter_map(|(name, disk)| {
            let DiskConfig::Local(local) = disk else { return None };
            let mount = local.mount.as_deref()?;
            path.strip_prefix(mount)?.strip_prefix('/')?;
            Some((name.as_str(), local, mount.len()))
        })
        .max_by_key(|(_, _, length)| *length)
        .map(|(name, local, _)| (name, local))
}

#[expect(
    clippy::result_large_err,
    reason = "Unmatched requests pass intact to the next fallback"
)]
pub async fn serve(request: axum::extract::Request) -> Result<Response, axum::extract::Request> {
    let config = crate::config();
    let Some((name, local)) = mounted_disk(&config.filesystems, request.uri().path()) else {
        return Err(request);
    };
    let mount = local.mount.as_deref().expect("matched local mount");
    let tail = request.uri().path()[mount.len() + 1..].to_owned();
    let response = serve_file(request, name, local.public, &tail).await;
    Ok(response.unwrap_or_else(IntoResponse::into_response))
}

async fn serve_file(request: axum::extract::Request, disk: &str, public: bool, tail: &str) -> crate::Result<Response> {
    let method = request.method().clone();
    if method != Method::GET && method != Method::HEAD && method != Method::PUT {
        return Ok((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET, HEAD, PUT")]).into_response());
    }
    let upload = method == Method::PUT;
    let query: Vec<(String, String)> =
        serde_urlencoded::from_str(request.uri().query().unwrap_or_default()).unwrap_or_default();
    let operations: Vec<_> = query
        .iter()
        .filter(|(key, _)| key == "operation")
        .map(|(_, value)| value.as_str())
        .collect();
    let has_response_override = query.iter().any(|(key, _)| is_response_override_param(key));
    let has_upload_constraint = query.iter().any(|(key, _)| is_upload_constraint_param(key));
    let verified_signed = !public || upload || !operations.is_empty() || has_response_override || has_upload_constraint;
    if verified_signed {
        let expected = if upload { "upload" } else { "download" };
        if operations != [expected] || query.iter().filter(|(key, _)| key == "expires").count() != 1 {
            return Err(crate::abort(404));
        }
        if upload && has_response_override || !upload && has_upload_constraint {
            return Err(crate::abort(404));
        }
        let context = Context::expect("storage serving");
        let mut app = context.config().app.clone();
        // Storage capabilities never permit ignored query parameters to weaken the signed operation...
        app.signed_url_ignore.clear();
        signed::verify(
            &app,
            context.origin(),
            request.uri().path(),
            request.uri().query(),
            &[],
            crate::clock::system_now(),
        )
        .map_err(|_| crate::abort(404))?;
    }
    let key = percent_encoding::percent_decode_str(tail)
        .decode_utf8()
        .map_err(|_| crate::abort(404))?;
    let key = normalize(&key, false).map_err(|_| crate::abort(404))?;
    let disk = super::disk(disk)?;
    if upload {
        verify_signed_upload_headers(request.headers(), &query)?;
        // The body streams to disk, so it is held to the upload limit whatever its content type...
        let limit = crate::http::middleware::limits::max_upload(request.extensions());
        let body = match limit {
            Some(limit) => Body::new(http_body_util::Limited::new(request.into_body(), limit)),
            None => request.into_body(),
        };
        disk.write_stream(&key, body.into_data_stream())
            .await
            .map_err(upload_error)?;
        Ok(StatusCode::NO_CONTENT.into_response())
    } else {
        let mut response = disk.response(&key)?.serve(&method, request.headers()).await?;
        let mut has_cache_override = false;
        if verified_signed && response.status().is_success() {
            has_cache_override = apply_signed_response_overrides(response.headers_mut(), &query)?;
        }
        if !public && !has_cache_override {
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
        }
        Ok(response)
    }
}

fn is_response_override_param(key: &str) -> bool {
    matches!(
        key,
        "response-cache-control"
            | "response-content-disposition"
            | "response-content-encoding"
            | "response-content-language"
            | "response-content-type"
    )
}

fn is_upload_constraint_param(key: &str) -> bool {
    matches!(
        key,
        "upload-cache-control" | "upload-content-disposition" | "upload-content-type"
    )
}

fn apply_signed_response_overrides(headers: &mut HeaderMap, query: &[(String, String)]) -> crate::Result<bool> {
    let mut seen = std::collections::BTreeSet::new();
    let mut has_cache_override = false;
    for (key, value) in query {
        let header_name = match key.as_str() {
            "response-cache-control" => {
                has_cache_override = true;
                header::CACHE_CONTROL
            }
            "response-content-disposition" => header::CONTENT_DISPOSITION,
            "response-content-encoding" => header::CONTENT_ENCODING,
            "response-content-language" => header::CONTENT_LANGUAGE,
            "response-content-type" => header::CONTENT_TYPE,
            _ => continue,
        };
        if !seen.insert(key.as_str()) || value.trim().is_empty() {
            return Err(crate::abort(404));
        }
        let header_value = HeaderValue::try_from(value.as_str()).map_err(|_| crate::abort(404))?;
        headers.insert(header_name, header_value);
    }
    Ok(has_cache_override)
}

fn verify_signed_upload_headers(headers: &HeaderMap, query: &[(String, String)]) -> crate::Result<()> {
    let mut seen = std::collections::BTreeSet::new();
    for (key, expected) in query {
        let header_name = match key.as_str() {
            "upload-cache-control" => header::CACHE_CONTROL,
            "upload-content-disposition" => header::CONTENT_DISPOSITION,
            "upload-content-type" => header::CONTENT_TYPE,
            _ => continue,
        };
        if !seen.insert(key.as_str()) || expected.trim().is_empty() {
            return Err(crate::abort(404));
        }
        let mut values = headers.get_all(&header_name).iter();
        let Some(actual) = values.next() else {
            return Err(crate::abort(403));
        };
        if values.next().is_some() || actual.as_bytes() != expected.as_bytes() {
            return Err(crate::abort(403));
        }
    }
    Ok(())
}

fn encode(path: &str) -> String {
    path.split('/').map(encode_segment).collect::<Vec<_>>().join("/")
}

fn upload_error(error: crate::Error) -> crate::Error {
    if error
        .chain()
        .any(<dyn std::error::Error>::is::<http_body_util::LengthLimitError>)
    {
        return crate::abort(413);
    }
    if error
        .chain()
        .any(<dyn std::error::Error>::is::<crate::http::request::BodyTimedOut>)
    {
        return crate::http::request::body_timed_out();
    }
    error
}

pub(super) fn byte_range(value: &str, size: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(value) = value.strip_prefix("bytes=") else {
        return Ok(None);
    };
    if value.contains(',') {
        return Ok(None);
    }
    let Some((start, end)) = value.split_once('-') else {
        return Ok(None);
    };
    if size == 0 {
        return Err(());
    }
    if start.is_empty() {
        let length: u64 = end.parse().map_err(|_| ())?;
        if length == 0 {
            return Err(());
        }
        let length = length.min(size);
        return Ok(Some((size - length, length)));
    }
    let start: u64 = start.parse().map_err(|_| ())?;
    let end = if end.is_empty() {
        size - 1
    } else {
        end.parse::<u64>().map_err(|_| ())?.min(size - 1)
    };
    if start >= size || start > end {
        return Err(());
    }
    Ok(Some((start, end - start + 1)))
}

fn slice(stream: ByteStream, skip: u64, remaining: u64) -> ByteStream {
    Box::pin(stream::try_unfold(
        (stream, skip, remaining),
        |(mut stream, mut skip, remaining)| async move {
            if remaining == 0 {
                return Ok(None);
            }
            while let Some(bytes) = stream.next().await {
                let bytes = bytes?;
                if skip >= bytes.len() as u64 {
                    skip -= bytes.len() as u64;
                    continue;
                }
                let start = skip as usize;
                let length = remaining.min((bytes.len() - start) as u64) as usize;
                return Ok(Some((
                    bytes.slice(start..start + length),
                    (stream, 0, remaining - length as u64),
                )));
            }
            Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "stored file ended before its declared length",
            )
            .into())
        },
    ))
}
