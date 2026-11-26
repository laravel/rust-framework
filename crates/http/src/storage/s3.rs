use super::{ByteStream, EntryStream, Metadata, ReadFile, error};
use crate::config::filesystems::S3Disk;
use crate::{Error, Result};
use aws_sdk_s3::{
    Client,
    config::{Credentials, Region},
    primitives::ByteStream as AwsStream,
    types::{CompletedMultipartUpload, CompletedPart},
};
use aws_smithy_http_client::tls::{Provider, rustls_provider::CryptoMode};
use bytes::{Bytes, BytesMut};
use futures_util::StreamExt;
use std::{sync::Arc, time::SystemTime};

#[derive(Clone)]
pub(crate) struct S3 {
    pub config: S3Disk,
    client: Arc<tokio::sync::OnceCell<Client>>,
}

#[track_caller]
fn backend(error: impl std::error::Error + Send + Sync + 'static) -> Error {
    Error::from(error).context("the storage backend failed")
}

impl S3 {
    pub fn new(config: S3Disk) -> Self {
        Self {
            config,
            client: Arc::new(tokio::sync::OnceCell::new()),
        }
    }

    pub fn failed(&self, operation: &str, path: &str, error: Error) -> Error {
        if error.is::<super::NotFound>() {
            return error;
        }

        error.context(format!("can't {operation} `s3://{}/{path}`", self.config.bucket))
    }

    pub fn public_url(&self) -> Result<String> {
        if let Some(url) = &self.config.public_url {
            return Ok(url.clone());
        }
        let Some(endpoint) = &self.config.endpoint else {
            let (bucket, region) = (&self.config.bucket, &self.config.region);
            return Ok(if self.config.path_style {
                format!("https://s3.{region}.amazonaws.com/{bucket}")
            } else {
                format!("https://{bucket}.s3.{region}.amazonaws.com")
            });
        };
        if self.config.path_style {
            return Ok(format!("{}/{}", endpoint.trim_end_matches('/'), self.config.bucket));
        }
        let mut url = url::Url::parse(endpoint).expect("validated S3 endpoint");
        let host = format!("{}.{}", self.config.bucket, url.host_str().expect("validated S3 host"));
        url.set_host(Some(&host)).map_err(|error| {
            error::config(format!(
                "the S3 bucket `{}` can't be a host name: {error}",
                self.config.bucket
            ))
        })?;
        Ok(url.to_string().trim_end_matches('/').to_owned())
    }

    async fn client(&self) -> &Client {
        self.client
            .get_or_init(|| async {
                let mut config = aws_config::defaults(aws_config::BehaviorVersion::latest())
                    .http_client(
                        aws_smithy_http_client::Builder::new()
                            .tls_provider(Provider::Rustls(CryptoMode::Ring))
                            .build_https(),
                    )
                    .region(Region::new(self.config.region.clone()));
                if let Some(credentials) = &self.config.credentials {
                    config = config.credentials_provider(Credentials::new(
                        &credentials.access_key,
                        &credentials.secret_key,
                        credentials.session_token.clone(),
                        None,
                        "storage-config",
                    ));
                }
                let config = config.load().await;
                let mut config = aws_sdk_s3::config::Builder::from(&config).force_path_style(self.config.path_style);
                if let Some(endpoint) = &self.config.endpoint {
                    config = config.endpoint_url(endpoint);
                }
                Client::from_conf(config.build())
            })
            .await
    }

    pub async fn read_range(&self, path: &str, range: Option<&str>) -> Result<ReadFile> {
        let client = self.client().await;
        let mut request = client.get_object().bucket(&self.config.bucket).key(path);
        let mut selected = None;
        if let Some(range) = range {
            let head = client
                .head_object()
                .bucket(&self.config.bucket)
                .key(path)
                .send()
                .await
                .map_err(|e| {
                    if e.as_service_error().is_some_and(|e| e.is_not_found()) {
                        error::not_found(path)
                    } else {
                        backend(e)
                    }
                })?;
            let size = head.content_length().unwrap_or(0).max(0) as u64;
            match super::web::byte_range(range, size) {
                Ok(Some((start, length))) => {
                    let etag = head
                        .e_tag()
                        .ok_or_else(|| backend(std::io::Error::other("S3 HEAD response has no ETag")))?;
                    request = request
                        .range(format!("bytes={start}-{}", start + length - 1))
                        .if_match(etag);
                    selected = Some((start, length, size));
                }
                Err(()) => {
                    return Ok(ReadFile {
                        metadata: Metadata {
                            size,
                            content_type: head.content_type().map(str::to_owned),
                            last_modified: head.last_modified().and_then(|time| SystemTime::try_from(*time).ok()),
                        },
                        stream: Box::pin(futures_util::stream::empty()),
                    });
                }
                Ok(None) => {}
            }
        }
        let output = request.send().await.map_err(|e| {
            if e.as_service_error().is_some_and(|e| e.is_no_such_key()) {
                error::not_found(path)
            } else {
                backend(e)
            }
        })?;
        let size = if let Some((start, length, size)) = selected {
            let expected = format!("bytes {start}-{}/{size}", start + length - 1);
            if output.content_range() != Some(expected.as_str()) || output.content_length() != Some(length as i64) {
                return Err(backend(std::io::Error::other("S3 returned an unexpected byte range")));
            }
            size
        } else {
            output.content_length().unwrap_or(0).max(0) as u64
        };
        let metadata = Metadata {
            size,
            content_type: output.content_type().map(str::to_owned),
            last_modified: output.last_modified().and_then(|time| SystemTime::try_from(*time).ok()),
        };
        let mut body = output.body;
        let stream = Box::pin(async_stream::try_stream! {
            while let Some(chunk) = body.next().await { yield chunk.map_err(backend)?; }
        });
        Ok(ReadFile { metadata, stream })
    }

    pub async fn metadata(&self, path: &str) -> Result<Metadata> {
        let output = self
            .client()
            .await
            .head_object()
            .bucket(&self.config.bucket)
            .key(path)
            .send()
            .await
            .map_err(|e| {
                if e.as_service_error().is_some_and(|e| e.is_not_found()) {
                    error::not_found(path)
                } else {
                    backend(e)
                }
            })?;
        Ok(Metadata {
            size: output.content_length().unwrap_or(0).max(0) as u64,
            content_type: output.content_type().map(str::to_owned),
            last_modified: output.last_modified().and_then(|time| SystemTime::try_from(*time).ok()),
        })
    }

    pub async fn write(&self, path: &str, mut stream: ByteStream) -> Result<()> {
        const PART: usize = 8 * 1024 * 1024;
        let client = self.client().await;
        let mut buffer = BytesMut::with_capacity(PART);
        let mut upload: Option<Upload> = None;
        let mut parts = Vec::new();
        while let Some(chunk) = stream.next().await {
            let mut chunk = chunk?;
            while !chunk.is_empty() {
                let count = (PART - buffer.len()).min(chunk.len());
                buffer.extend_from_slice(&chunk.split_to(count));
                if buffer.len() == PART {
                    if upload.is_none() {
                        let output = client
                            .create_multipart_upload()
                            .bucket(&self.config.bucket)
                            .key(path)
                            .set_content_type(mime_guess::from_path(path).first_raw().map(str::to_owned))
                            .send()
                            .await
                            .map_err(backend)?;
                        let id = output
                            .upload_id()
                            .ok_or_else(|| crate::error::fail("S3 didn't return a multipart upload ID"))?;
                        upload = Some(Upload {
                            client: client.clone(),
                            bucket: self.config.bucket.clone(),
                            key: path.into(),
                            id: Some(id.into()),
                        });
                    }
                    let active = upload.as_ref().expect("upload initialized");
                    parts.push(active.part(buffer.split().freeze(), parts.len() + 1).await?);
                }
            }
        }
        if let Some(mut upload) = upload {
            if !buffer.is_empty() {
                parts.push(upload.part(buffer.freeze(), parts.len() + 1).await?);
            }
            client
                .complete_multipart_upload()
                .bucket(&upload.bucket)
                .key(&upload.key)
                .upload_id(upload.id.as_deref().expect("active upload"))
                .multipart_upload(CompletedMultipartUpload::builder().set_parts(Some(parts)).build())
                .send()
                .await
                .map_err(backend)?;
            upload.id = None;
        } else {
            client
                .put_object()
                .bucket(&self.config.bucket)
                .key(path)
                .set_content_type(mime_guess::from_path(path).first_raw().map(str::to_owned))
                .body(AwsStream::from(buffer.freeze()))
                .send()
                .await
                .map_err(backend)?;
        }
        Ok(())
    }

    pub async fn delete(&self, path: &str) -> Result<()> {
        self.client()
            .await
            .delete_object()
            .bucket(&self.config.bucket)
            .key(path)
            .send()
            .await
            .map_err(backend)?;
        Ok(())
    }

    pub async fn copy_from(&self, source: &Self, path: &str, destination: &str) -> Result<bool> {
        if self.config.endpoint != source.config.endpoint || self.config.region != source.config.region {
            return Ok(false);
        }
        if source.metadata(path).await?.size > 5 * 1024 * 1024 * 1024 {
            return Ok(false);
        }
        let key = path
            .split('/')
            .map(crate::routing::url::encode_segment)
            .collect::<Vec<_>>()
            .join("/");
        let result = self
            .client()
            .await
            .copy_object()
            .bucket(&self.config.bucket)
            .key(destination)
            .copy_source(format!("{}/{key}", source.config.bucket))
            .send()
            .await;
        match result {
            Ok(_) => Ok(true),
            Err(error) => {
                use aws_sdk_s3::error::ProvideErrorMetadata;
                if error
                    .as_service_error()
                    .is_some_and(|error| matches!(error.code(), Some("AccessDenied" | "NotImplemented")))
                {
                    Ok(false)
                } else {
                    Err(backend(error))
                }
            }
        }
    }

    pub async fn directory_exists(&self, path: &str) -> Result<bool> {
        let page = self
            .client()
            .await
            .list_objects_v2()
            .bucket(&self.config.bucket)
            .prefix(format!("{path}/"))
            .max_keys(1)
            .send()
            .await
            .map_err(backend)?;
        Ok(!page.contents().is_empty())
    }

    pub async fn make_directory(&self, path: &str) -> Result<()> {
        self.client()
            .await
            .put_object()
            .bucket(&self.config.bucket)
            .key(format!("{path}/"))
            .body(AwsStream::from(Bytes::new()))
            .send()
            .await
            .map_err(backend)?;
        Ok(())
    }

    pub async fn delete_directory(&self, path: &str) -> Result<()> {
        let client = self.client().await;
        let prefix = format!("{path}/");
        let mut token = None;
        loop {
            let page = client
                .list_objects_v2()
                .bucket(&self.config.bucket)
                .prefix(&prefix)
                .set_continuation_token(token)
                .max_keys(1000)
                .send()
                .await
                .map_err(backend)?;
            for object in page.contents() {
                if let Some(key) = object.key() {
                    self.delete(key).await?;
                }
            }
            token = page.next_continuation_token().map(str::to_owned);
            if token.is_none() {
                break;
            }
        }
        Ok(())
    }

    pub fn list(self, path: String, recursive: bool, directories: bool) -> EntryStream {
        let prefix = if path.is_empty() { path } else { format!("{path}/") };
        self.list_prefix(prefix, recursive, directories)
    }

    fn list_prefix(self, prefix: String, recursive: bool, directories: bool) -> EntryStream {
        Box::pin(async_stream::try_stream! {
            let client = self.client().await;
            let mut token = None;
            loop {
                let mut request = client.list_objects_v2().bucket(&self.config.bucket).prefix(&prefix).set_continuation_token(token).max_keys(1000);
                if !recursive || directories { request = request.delimiter("/"); }
                let page = request.send().await.map_err(backend)?;
                if directories {
                    for directory in page.common_prefixes() {
                        if let Some(prefix) = directory.prefix() {
                            yield prefix.trim_end_matches('/').to_owned();
                            if recursive {
                                let mut entries = self.clone().list_prefix(prefix.into(), true, true);
                                while let Some(entry) = entries.next().await { yield entry?; }
                            }
                        }
                    }
                } else {
                    for object in page.contents() {
                        if let Some(key) = object.key() && !key.ends_with('/') { yield key.into(); }
                    }
                }
                token = page.next_continuation_token().map(str::to_owned);
                if token.is_none() { break; }
            }
        })
    }

    pub async fn presign(&self, path: &str, expires: SystemTime, upload: bool) -> Result<super::web::SignedRequest> {
        let duration = expires
            .duration_since(SystemTime::now())
            .map_err(|_| error::unsupported("S3 can't sign a URL whose expiration has passed"))?;
        let config = aws_sdk_s3::presigning::PresigningConfig::expires_in(duration).map_err(backend)?;
        let client = self.client().await;
        let request = if upload {
            client
                .put_object()
                .bucket(&self.config.bucket)
                .key(path)
                .presigned(config)
                .await
                .map_err(backend)?
        } else {
            client
                .get_object()
                .bucket(&self.config.bucket)
                .key(path)
                .presigned(config)
                .await
                .map_err(backend)?
        };
        let mut headers = http::HeaderMap::new();
        for (name, value) in request.headers() {
            headers.insert(
                http::header::HeaderName::from_bytes(name.as_bytes()).map_err(backend)?,
                http::HeaderValue::from_str(value).map_err(backend)?,
            );
        }
        Ok(super::web::SignedRequest {
            url: request.uri().to_string(),
            method: if upload { http::Method::PUT } else { http::Method::GET },
            headers,
        })
    }
}

struct Upload {
    client: Client,
    bucket: String,
    key: String,
    id: Option<String>,
}
impl Upload {
    async fn part(&self, bytes: Bytes, number: usize) -> Result<CompletedPart> {
        if number > 10_000 {
            return Err(error::unsupported(
                "S3 streaming writes are limited to 10,000 eight-MiB parts",
            ));
        }
        let output = self
            .client
            .upload_part()
            .bucket(&self.bucket)
            .key(&self.key)
            .upload_id(self.id.as_deref().expect("active upload"))
            .part_number(number as i32)
            .body(AwsStream::from(bytes))
            .send()
            .await
            .map_err(backend)?;
        let etag = output
            .e_tag()
            .ok_or_else(|| crate::error::fail("S3 didn't return a part ETag"))?;
        Ok(CompletedPart::builder().part_number(number as i32).e_tag(etag).build())
    }
}
impl Drop for Upload {
    fn drop(&mut self) {
        let Some(id) = self.id.take() else {
            return;
        };
        let (client, bucket, key) = (self.client.clone(), self.bucket.clone(), self.key.clone());
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = client
                    .abort_multipart_upload()
                    .bucket(bucket)
                    .key(key)
                    .upload_id(id)
                    .send()
                    .await;
            });
        }
    }
}
