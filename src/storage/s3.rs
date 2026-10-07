//! Disks in S3-compatible buckets: the `s3` driver.

use std::collections::BTreeSet;
use std::future::Future;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::{
    BehaviorVersion, Credentials, ProvideCredentials, Region, RequestChecksumCalculation, ResponseChecksumValidation,
    SharedCredentialsProvider,
};
use aws_sdk_s3::error::ProvideErrorMetadata;
use aws_sdk_s3::presigning::PresigningConfig;
use aws_sdk_s3::primitives::{ByteStream, DateTime, Length};
use aws_sdk_s3::types::{
    CompletedMultipartUpload, CompletedPart, Delete, ObjectCannedAcl, ObjectIdentifier, Permission, Type,
};
use bytes::Bytes;
use futures_util::{StreamExt, TryStreamExt};
use jiff::Timestamp;

use super::filesystem::{Entry, Filesystem, Metadata, Visibility};
use super::{Error, content_type, path};
use crate::config::filesystems::S3Disk;
use crate::error::Result;

/// Files larger than this are uploaded in parts.
const MULTIPART_THRESHOLD: u64 = 16 * 1024 * 1024;
/// The size of each part, unless a file needs bigger ones to fit S3's
/// limit of 10,000.
const PART_SIZE: u64 = 16 * 1024 * 1024;
/// How many parts of a file are uploaded at once.
const CONCURRENT_PARTS: usize = 4;
/// Files larger than this, S3's limit for one copy, are copied in parts.
const COPY_THRESHOLD: u64 = 5 * 1024 * 1024 * 1024;
/// The size of each part of a copy, unless a file needs bigger ones.
const COPY_PART_SIZE: u64 = 512 * 1024 * 1024;
/// What S3 calls everyone, in an ACL.
const ALL_USERS: &str = "http://acs.amazonaws.com/groups/global/AllUsers";
/// What a key's segments can't hold as they are in a URL: all but letters,
/// digits and `-._~`, as the AWS SDKs encode them, since S3 reads `+` as a
/// space.
const KEY_SEGMENT: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Keeps a disk's files in a bucket, under its root, if it has one.
pub(crate) struct S3Filesystem {
    /// Made when it's first used, since it takes a few milliseconds and
    /// most applications have an `s3` disk they never use.
    client: OnceLock<Client>,
    config: S3Disk,
    /// The disk's name, for errors.
    disk: String,
    bucket: String,
    /// The directory in the bucket the disk's files are in, normalized:
    /// `""` for the whole bucket.
    root: std::result::Result<String, Error>,
    /// Where files are served, without a trailing `/`.
    url: Option<String>,
    endpoint: Option<String>,
    region: String,
    path_style: bool,
    visibility: Visibility,
    acl: bool,
    /// The sizes above which files are copied in parts, and of the parts,
    /// which tests make smaller.
    copy_threshold: u64,
    copy_part_size: u64,
}

impl S3Filesystem {
    pub(crate) fn new(name: &str, disk: &S3Disk) -> Self {
        Self {
            client: OnceLock::new(),
            config: disk.clone(),
            disk: name.to_owned(),
            bucket: disk.bucket.clone(),
            root: path::normalize(&disk.root),
            url: disk.url.as_ref().map(|url| url.trim_end_matches('/').to_owned()),
            endpoint: disk.endpoint.as_ref().map(|url| url.trim_end_matches('/').to_owned()),
            region: disk.region.clone(),
            path_style: disk.use_path_style_endpoint,
            visibility: disk.visibility,
            acl: disk.acl,
            copy_threshold: COPY_THRESHOLD,
            copy_part_size: COPY_PART_SIZE,
        }
    }

    fn client(&self) -> &Client {
        self.client.get_or_init(|| {
            let disk = &self.config;
            let mut config = aws_sdk_s3::Config::builder()
                .behavior_version(BehaviorVersion::v2026_01_12())
                .region(Region::new(disk.region.clone()))
                .force_path_style(disk.use_path_style_endpoint)
                // Services other than S3 checksum fewer requests, so only
                // those that need one are.
                .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
                .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
                .credentials_provider(credentials(disk));
            if let Some(endpoint) = &disk.endpoint {
                config = config.endpoint_url(endpoint);
            }
            Client::from_conf(config.build())
        })
    }

    /// The bucket, which the disk must have.
    fn bucket(&self) -> Result<&str> {
        if self.bucket.is_empty() {
            return Err(anyhow::anyhow!(
                "The `{}` disk has no bucket: set its `bucket` in `config.filesystems.disks`, or `AWS_BUCKET`",
                self.disk
            )
            .into());
        }
        Ok(&self.bucket)
    }

    /// The key of a path: the path, in the disk's root.
    fn key(&self, path: &str) -> Result<String> {
        let root = self.root.as_ref().map_err(Clone::clone)?;
        Ok(path::join(root, path))
    }

    /// The key of a file, which can't be the disk's root.
    fn file_key(&self, path: &str, action: &str) -> Result<String> {
        if path.is_empty() {
            return Err(anyhow::anyhow!(
                "Unable to {action} [] on the `{}` disk: it's the disk's root",
                self.disk
            )
            .into());
        }
        self.key(path)
    }

    /// The prefix of every key in a directory: `""` for the whole bucket.
    fn prefix(&self, directory: &str) -> Result<String> {
        let key = self.key(directory)?;
        Ok(if key.is_empty() { key } else { format!("{key}/") })
    }

    /// The path of a key, from the disk's root, or `None` for a key no
    /// path leads to, such as `a//b`.
    fn path_of<'a>(&self, key: &'a str) -> Option<&'a str> {
        let root = self.root.as_deref().ok()?;
        let path = if root.is_empty() {
            key
        } else {
            key.strip_prefix(root)?.strip_prefix('/')?
        };
        (!path.is_empty() && path::normalize(path).is_ok_and(|normalized| normalized == path)).then_some(path)
    }

    /// The ACL files are written with, if the disk gives files theirs.
    fn canned_acl(&self, visibility: Visibility) -> Option<ObjectCannedAcl> {
        self.acl.then_some(match visibility {
            Visibility::Public => ObjectCannedAcl::PublicRead,
            Visibility::Private => ObjectCannedAcl::Private,
        })
    }

    /// Whether there's a directory at the key: any key beneath it.
    async fn is_directory(&self, bucket: &str, key: &str, path: &str) -> Result<bool> {
        let listing = self
            .client()
            .list_objects_v2()
            .bucket(bucket)
            .prefix(format!("{key}/"))
            .max_keys(1)
            .send()
            .await
            .map_err(|error| self.failed(error, "check", path))?;
        Ok(!listing.contents().is_empty() || !listing.common_prefixes().is_empty())
    }

    /// Upload a file in parts, each of whose contents `part` gives, by its
    /// offset and length.
    async fn upload_parts<F, Fut>(&self, path: &str, size: u64, content_type: String, part: F) -> Result<()>
    where
        F: Fn(u64, u64) -> Fut,
        Fut: Future<Output = Result<ByteStream>>,
    {
        let key = self.file_key(path, "write")?;
        let part_size = PART_SIZE.max(size.div_ceil(10_000));
        let acl = self.canned_acl(self.visibility);
        let (part, key_ref) = (&part, &key);
        self.multipart(
            "write",
            path,
            &key,
            size,
            part_size,
            Some(content_type),
            acl,
            |upload_id, number, offset, length| async move {
                let uploaded = self
                    .client()
                    .upload_part()
                    .bucket(self.bucket()?)
                    .key(key_ref)
                    .upload_id(upload_id)
                    .part_number(number)
                    .content_length(i64::try_from(length).map_err(anyhow::Error::from)?)
                    .body(part(offset, length).await?)
                    .send()
                    .await
                    .map_err(|error| self.failed(error, "write", path))?;
                Ok(uploaded.e_tag().map(str::to_owned))
            },
        )
        .await
    }

    /// Copy a file too large for one request in parts.
    async fn copy_parts(
        &self,
        from: &str,
        source: &str,
        destination: &str,
        size: u64,
        content_type: Option<String>,
        acl: Option<ObjectCannedAcl>,
    ) -> Result<()> {
        let part_size = self.copy_part_size.max(size.div_ceil(10_000));
        let copy_source = self.copy_source(source);
        let copy_source = &copy_source;
        self.multipart(
            "copy",
            from,
            destination,
            size,
            part_size,
            content_type,
            acl,
            |upload_id, number, offset, length| async move {
                let copied = self
                    .client()
                    .upload_part_copy()
                    .bucket(self.bucket()?)
                    .key(destination)
                    .upload_id(upload_id)
                    .part_number(number)
                    .copy_source(copy_source)
                    .copy_source_range(format!("bytes={offset}-{}", offset + length - 1))
                    .send()
                    .await
                    .map_err(|error| self.failed(error, "copy", from))?;
                Ok(copied
                    .copy_part_result()
                    .and_then(|result| result.e_tag())
                    .map(str::to_owned))
            },
        )
        .await
    }

    /// Write a file in parts, each of which `part` sends to the upload, by
    /// its number, offset and length, returning its ETag. An upload that's
    /// given up on, even when its request is cancelled, is aborted, so its
    /// parts don't keep costing.
    #[allow(clippy::too_many_arguments, reason = "a private helper for the two kinds of parts")]
    async fn multipart<F, Fut>(
        &self,
        action: &str,
        path: &str,
        key: &str,
        size: u64,
        part_size: u64,
        content_type: Option<String>,
        acl: Option<ObjectCannedAcl>,
        part: F,
    ) -> Result<()>
    where
        F: Fn(String, i32, u64, u64) -> Fut,
        Fut: Future<Output = Result<Option<String>>>,
    {
        let bucket = self.bucket()?;
        let upload = self
            .client()
            .create_multipart_upload()
            .bucket(bucket)
            .key(key)
            .set_content_type(content_type)
            .set_acl(acl)
            .send()
            .await
            .map_err(|error| self.failed(error, action, path))?;
        let upload_id = upload.upload_id().ok_or_else(|| {
            anyhow::anyhow!(
                "Unable to {action} [{path}] on the `{}` disk: the bucket started no upload",
                self.disk
            )
        })?;
        let mut abort = AbortUpload {
            client: Some(self.client().clone()),
            bucket: bucket.to_owned(),
            key: key.to_owned(),
            upload_id: upload_id.to_owned(),
        };

        let parts = (0..size.div_ceil(part_size).max(1)).map(|index| {
            let offset = index * part_size;
            (index, offset, part_size.min(size - offset))
        });
        let parts: Vec<CompletedPart> = futures_util::stream::iter(parts)
            .map(|(index, offset, length)| {
                let part = &part;
                async move {
                    let number = i32::try_from(index + 1).map_err(anyhow::Error::from)?;
                    let e_tag = part(upload_id.to_owned(), number, offset, length).await?;
                    Ok::<_, crate::Error>(CompletedPart::builder().part_number(number).set_e_tag(e_tag).build())
                }
            })
            .buffered(CONCURRENT_PARTS)
            .try_collect()
            .await?;

        self.client()
            .complete_multipart_upload()
            .bucket(bucket)
            .key(key)
            .upload_id(upload_id)
            .multipart_upload(CompletedMultipartUpload::builder().set_parts(Some(parts)).build())
            .send()
            .await
            .map_err(|error| self.failed(error, action, path))?;
        abort.client = None;
        Ok(())
    }

    /// Where a copy's source is: the bucket and key, or an access point's
    /// ARN, `/object/` and the key.
    fn copy_source(&self, key: &str) -> String {
        let key = encode_key(key);
        if is_access_point(&self.bucket) {
            format!("{}/object/{key}", self.bucket)
        } else {
            format!("{}/{key}", self.bucket)
        }
    }

    /// A file's visibility, from its ACL.
    async fn file_visibility(&self, key: &str, path: &str) -> Result<Visibility> {
        let acl = match self
            .client()
            .get_object_acl()
            .bucket(self.bucket()?)
            .key(key)
            .send()
            .await
        {
            Ok(acl) => acl,
            Err(error) if is_missing(&error) => return Err(Error::NotFound(path.to_owned()).into()),
            Err(error) => return Err(self.failed(error, "check", path)),
        };
        let public = acl.grants().iter().any(|grant| {
            let everyone = grant
                .grantee()
                .is_some_and(|grantee| *grantee.r#type() == Type::Group && grantee.uri() == Some(ALL_USERS));
            let readable = matches!(grant.permission(), Some(Permission::Read | Permission::FullControl));
            everyone && readable
        });
        Ok(if public {
            Visibility::Public
        } else {
            Visibility::Private
        })
    }

    /// The URL of a key at the bucket's endpoint, as the AWS SDKs give it.
    fn endpoint_url(&self, bucket: &str, key: &str) -> String {
        // A bucket that isn't a valid host name, such as one with dots, is
        // in the path even when the endpoint would put it in the host.
        let in_path = self.path_style || !is_host_label(bucket);
        let key = encode_key(key);

        match (&self.endpoint, in_path) {
            (Some(endpoint), true) => format!("{endpoint}/{bucket}/{key}"),
            (Some(endpoint), false) => match endpoint.split_once("://") {
                Some((scheme, host)) => format!("{scheme}://{bucket}.{host}/{key}"),
                None => format!("{bucket}.{endpoint}/{key}"),
            },
            (None, true) => format!("https://s3.{}.amazonaws.com/{bucket}/{key}", self.region),
            (None, false) => format!("https://{bucket}.s3.{}.amazonaws.com/{key}", self.region),
        }
    }

    /// A failed request, saying what couldn't be done to which path, and
    /// why, as the bucket's error code and message when it gave them.
    fn failed<E>(&self, error: E, action: &str, path: &str) -> crate::Error
    where
        E: ProvideErrorMetadata + std::error::Error,
    {
        let reason = match (error.code(), error.message()) {
            (Some(code), Some(message)) => format!("{code}: {message}"),
            (Some(code), None) => code.to_owned(),
            _ => return self.broken(error, action, path),
        };
        anyhow::Error::msg(reason)
            .context(format!("Unable to {action} [{path}] on the `{}` disk", self.disk))
            .into()
    }

    /// A failure without an error from the bucket, such as a lost
    /// connection, with each of its causes.
    fn broken(&self, error: impl std::error::Error, action: &str, path: &str) -> crate::Error {
        let mut reason = error.to_string();
        let mut source = error.source();
        while let Some(cause) = source {
            reason.push_str(": ");
            reason.push_str(&cause.to_string());
            source = cause.source();
        }
        anyhow::Error::msg(reason)
            .context(format!("Unable to {action} [{path}] on the `{}` disk", self.disk))
            .into()
    }
}

impl Filesystem for S3Filesystem {
    async fn read(&self, path: &str) -> Result<Option<Bytes>> {
        if path.is_empty() {
            return Ok(None);
        }
        let response = self
            .client()
            .get_object()
            .bucket(self.bucket()?)
            .key(self.key(path)?)
            .send()
            .await;
        match response {
            Ok(object) => {
                let contents = object
                    .body
                    .collect()
                    .await
                    .map_err(|error| self.broken(error, "read", path))?;
                Ok(Some(contents.into_bytes()))
            }
            Err(error) if is_missing(&error) => Ok(None),
            Err(error) => Err(self.failed(error, "read", path)),
        }
    }

    async fn read_start(&self, path: &str, length: usize) -> Result<Option<Bytes>> {
        if path.is_empty() || length == 0 {
            return Ok(None);
        }
        let response = self
            .client()
            .get_object()
            .bucket(self.bucket()?)
            .key(self.key(path)?)
            .range(format!("bytes=0-{}", length - 1))
            .send()
            .await;
        match response {
            Ok(object) => {
                let contents = object
                    .body
                    .collect()
                    .await
                    .map_err(|error| self.broken(error, "read", path))?;
                Ok(Some(contents.into_bytes()))
            }
            Err(error) if is_missing(&error) => Ok(None),
            // An empty file has no range to read.
            Err(error) if error.code() == Some("InvalidRange") => Ok(Some(Bytes::new())),
            Err(error) => Err(self.failed(error, "read", path)),
        }
    }

    async fn write(&self, path: &str, contents: Bytes) -> Result<()> {
        let content_type = content_type(path, &contents);
        let size = contents.len() as u64;
        if size > MULTIPART_THRESHOLD {
            return self
                .upload_parts(path, size, content_type, |offset, length| {
                    let part = contents.slice(offset as usize..(offset + length) as usize);
                    async move { Ok(ByteStream::from(part)) }
                })
                .await;
        }

        self.client()
            .put_object()
            .bucket(self.bucket()?)
            .key(self.file_key(path, "write")?)
            .content_type(content_type)
            .set_acl(self.canned_acl(self.visibility))
            .body(ByteStream::from(contents))
            .send()
            .await
            .map_err(|error| self.failed(error, "write", path))?;
        Ok(())
    }

    async fn write_file(&self, path: &str, source: &Path) -> Result<()> {
        let size = tokio::fs::metadata(source).await?.len();
        let start = super::read_start(source).await?.unwrap_or_default();
        let content_type = content_type(path, &start);
        if size > MULTIPART_THRESHOLD {
            return self
                .upload_parts(path, size, content_type, |offset, length| async move {
                    ByteStream::read_from()
                        .path(source)
                        .offset(offset)
                        .length(Length::Exact(length))
                        .build()
                        .await
                        .map_err(|error| anyhow::Error::new(error).into())
                })
                .await;
        }

        let body = ByteStream::read_from()
            .path(source)
            .build()
            .await
            .map_err(|error| self.broken(error, "write", path))?;
        self.client()
            .put_object()
            .bucket(self.bucket()?)
            .key(self.file_key(path, "write")?)
            .content_type(content_type)
            .set_acl(self.canned_acl(self.visibility))
            .body(body)
            .send()
            .await
            .map_err(|error| self.failed(error, "write", path))?;
        Ok(())
    }

    async fn metadata(&self, path: &str) -> Result<Option<Metadata>> {
        let bucket = self.bucket()?;
        let key = self.key(path)?;
        if key.is_empty() {
            return Ok(Some(Metadata::directory(None)));
        }
        if !path.is_empty() {
            match self.client().head_object().bucket(bucket).key(&key).send().await {
                Ok(object) => {
                    let size = object.content_length().and_then(|size| u64::try_from(size).ok());
                    let modified = object.last_modified().and_then(timestamp);
                    return Ok(Some(Metadata::file(size.unwrap_or_default(), modified)));
                }
                Err(error) if is_missing(&error) => {}
                Err(error) => return Err(self.failed(error, "check", path)),
            }
        }
        Ok(self
            .is_directory(bucket, &key, path)
            .await?
            .then(|| Metadata::directory(None)))
    }

    async fn list(&self, directory: &str, recursive: bool) -> Result<Vec<Entry>> {
        let bucket = self.bucket()?;
        let prefix = self.prefix(directory)?;
        let mut files = Vec::new();
        let mut directories = BTreeSet::new();
        let mut token = None;

        loop {
            let page = self
                .client()
                .list_objects_v2()
                .bucket(bucket)
                .set_prefix((!prefix.is_empty()).then(|| prefix.clone()))
                .set_delimiter((!recursive).then(|| "/".to_owned()))
                .set_continuation_token(token.take())
                .send()
                .await
                .map_err(|error| self.failed(error, "list", directory))?;

            let prefixes = page.common_prefixes().iter().filter_map(|prefix| prefix.prefix());
            for key in prefixes {
                if let Some(path) = self.path_of(key.trim_end_matches('/')) {
                    directories.insert(path.to_owned());
                }
            }
            for key in page.contents().iter().filter_map(|object| object.key()) {
                // The directory's own marker, which `make_directory` writes.
                if key == prefix {
                    continue;
                }
                let (key, is_directory) = match key.strip_suffix('/') {
                    Some(directory) => (directory, true),
                    None => (key, false),
                };
                let Some(path) = self.path_of(key) else { continue };
                if recursive {
                    // The directories a file is in may have no markers.
                    let mut parent = path;
                    while let Some((ancestor, _)) = parent.rsplit_once('/') {
                        if ancestor.len() <= directory.len() {
                            break;
                        }
                        directories.insert(ancestor.to_owned());
                        parent = ancestor;
                    }
                }
                if is_directory {
                    directories.insert(path.to_owned());
                } else {
                    files.push(Entry::file(path));
                }
            }

            match page.next_continuation_token() {
                Some(next) if page.is_truncated() == Some(true) => token = Some(next.to_owned()),
                _ => break,
            }
        }

        files.extend(directories.into_iter().map(Entry::directory));
        Ok(files)
    }

    async fn copy(&self, from: &str, to: &str) -> Result<()> {
        let bucket = self.bucket()?;
        let source = self.file_key(from, "copy")?;
        let destination = self.file_key(to, "copy")?;
        let head = match self.client().head_object().bucket(bucket).key(&source).send().await {
            Ok(head) => head,
            Err(error) if is_missing(&error) => return Err(Error::NotFound(from.to_owned()).into()),
            Err(error) => return Err(self.failed(error, "copy", from)),
        };
        // S3 refuses to copy a file onto itself.
        if source == destination {
            return Ok(());
        }
        // The copy keeps the file's own visibility, as Flysystem's does.
        let acl = if self.acl {
            self.canned_acl(self.file_visibility(&source, from).await?)
        } else {
            None
        };
        let size = head
            .content_length()
            .and_then(|size| u64::try_from(size).ok())
            .unwrap_or_default();
        if size > self.copy_threshold {
            let content_type = head.content_type().map(str::to_owned);
            return self
                .copy_parts(from, &source, &destination, size, content_type, acl)
                .await;
        }

        self.client()
            .copy_object()
            .bucket(bucket)
            .copy_source(self.copy_source(&source))
            .key(destination)
            .set_acl(acl)
            .send()
            .await
            .map_err(|error| self.failed(error, "copy", from))?;
        Ok(())
    }

    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        self.copy(from, to).await?;
        // A file moved onto itself stays.
        if self.key(from)? != self.key(to)? {
            self.delete(from).await?;
        }
        Ok(())
    }

    async fn delete(&self, path: &str) -> Result<()> {
        self.client()
            .delete_object()
            .bucket(self.bucket()?)
            .key(self.file_key(path, "delete")?)
            .send()
            .await
            .map_err(|error| self.failed(error, "delete", path))?;
        Ok(())
    }

    async fn make_directory(&self, path: &str) -> Result<()> {
        let bucket = self.bucket()?;
        let prefix = self.prefix(path)?;
        if prefix.is_empty() {
            return Ok(());
        }
        // A marker, as Flysystem writes, so an empty directory exists too.
        self.client()
            .put_object()
            .bucket(bucket)
            .key(prefix)
            .body(ByteStream::from_static(b""))
            .send()
            .await
            .map_err(|error| self.failed(error, "make", path))?;
        Ok(())
    }

    async fn delete_directory(&self, path: &str) -> Result<()> {
        let bucket = self.bucket()?;
        let prefix = self.prefix(path)?;
        let mut token = None;

        loop {
            let page = self
                .client()
                .list_objects_v2()
                .bucket(bucket)
                .set_prefix((!prefix.is_empty()).then(|| prefix.clone()))
                .set_continuation_token(token.take())
                .send()
                .await
                .map_err(|error| self.failed(error, "delete", path))?;
            let objects = page
                .contents()
                .iter()
                .filter_map(|object| object.key())
                .map(|key| ObjectIdentifier::builder().key(key).build())
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(anyhow::Error::from)?;

            if !objects.is_empty() {
                let delete = Delete::builder()
                    .set_objects(Some(objects))
                    .quiet(true)
                    .build()
                    .map_err(anyhow::Error::from)?;
                let deleted = self
                    .client()
                    .delete_objects()
                    .bucket(bucket)
                    .delete(delete)
                    .send()
                    .await
                    .map_err(|error| self.failed(error, "delete", path))?;
                if let Some(error) = deleted.errors().first() {
                    return Err(anyhow::anyhow!(
                        "Unable to delete [{}] on the `{}` disk: {}",
                        error.key().unwrap_or_default(),
                        self.disk,
                        error.message().or(error.code()).unwrap_or("the bucket refused")
                    )
                    .into());
                }
            }

            match page.next_continuation_token() {
                Some(next) if page.is_truncated() == Some(true) => token = Some(next.to_owned()),
                _ => break,
            }
        }
        Ok(())
    }

    async fn visibility(&self, path: &str) -> Result<Visibility> {
        let metadata = self
            .metadata(path)
            .await?
            .ok_or_else(|| Error::NotFound(path.to_owned()))?;
        if !self.acl || metadata.is_directory() {
            return Ok(self.visibility);
        }

        self.file_visibility(&self.key(path)?, path).await
    }

    async fn set_visibility(&self, path: &str, visibility: Visibility) -> Result<()> {
        let metadata = self
            .metadata(path)
            .await?
            .ok_or_else(|| Error::NotFound(path.to_owned()))?;
        if !self.acl {
            return if visibility == self.visibility {
                Ok(())
            } else {
                Err(Error::FixedVisibility(self.disk.clone()).into())
            };
        }
        // Directories are only prefixes, without ACLs of their own.
        if metadata.is_directory() {
            return Ok(());
        }

        self.client()
            .put_object_acl()
            .bucket(self.bucket()?)
            .key(self.key(path)?)
            .set_acl(self.canned_acl(visibility))
            .send()
            .await
            .map_err(|error| self.failed(error, "change", path))?;
        Ok(())
    }

    fn url(&self, path: &str) -> Option<String> {
        let key = self.key(path).ok()?;
        match &self.url {
            Some(url) => Some(format!("{url}/{}", encode_key(&key))),
            None if is_access_point(&self.bucket) => None,
            None => Some(self.endpoint_url(self.bucket().ok()?, &key)),
        }
    }

    async fn temporary_url(&self, path: &str, expires_at: Timestamp) -> Result<Option<String>> {
        let bucket = self.bucket()?;
        let key = self.file_key(path, "sign a URL to")?;
        let now = crate::clock::system_now();
        // Whole seconds, rounded up, since the expiration was reckoned from
        // a moment ago.
        let expires_in = Timestamp::try_from(now)
            .ok()
            .and_then(|now| Duration::try_from(expires_at.duration_since(now)).ok())
            .filter(|expires_in| !expires_in.is_zero())
            .map(|expires_in| Duration::from_secs(expires_in.as_secs() + u64::from(expires_in.subsec_nanos() > 0)))
            .ok_or_else(|| anyhow::anyhow!("Unable to sign a URL to [{path}]: its expiration has passed"))?;
        let presigning = PresigningConfig::builder()
            .start_time(now)
            .expires_in(expires_in)
            .build()
            .map_err(|error| self.broken(error, "sign a URL to", path))?;

        let request = self
            .client()
            .get_object()
            .bucket(bucket)
            .key(key)
            .presigned(presigning)
            .await
            .map_err(|error| self.failed(error, "sign a URL to", path))?;
        Ok(Some(request.uri().to_owned()))
    }
}

/// Aborts a multipart upload when dropped, unless it finished.
struct AbortUpload {
    client: Option<Client>,
    bucket: String,
    key: String,
    upload_id: String,
}

impl Drop for AbortUpload {
    fn drop(&mut self) {
        let (Some(client), Ok(runtime)) = (self.client.take(), tokio::runtime::Handle::try_current()) else {
            return;
        };
        let abort = client
            .abort_multipart_upload()
            .bucket(std::mem::take(&mut self.bucket))
            .key(std::mem::take(&mut self.key))
            .upload_id(std::mem::take(&mut self.upload_id));
        runtime.spawn(async move {
            // Parts that are left are the bucket's lifecycle rules' to clean.
            let _ = abort.send().await;
        });
    }
}

/// The credentials in the disk's config, or else the AWS SDK's default chain.
fn credentials(disk: &S3Disk) -> SharedCredentialsProvider {
    if let (Some(key), Some(secret)) = (&disk.key, &disk.secret) {
        return SharedCredentialsProvider::new(Credentials::new(key, secret, None, None, "laravel"));
    }
    SharedCredentialsProvider::new(default_chain(&disk.region))
}

/// The AWS SDK's default credentials chain, built without waiting.
fn default_chain(region: &str) -> impl ProvideCredentials + 'static {
    use aws_config::provider_config::ProviderConfig;
    use aws_config::{ecs, environment, imds, profile, web_identity_token};

    let config = ProviderConfig::without_region().with_region(Some(Region::new(region.to_owned())));

    aws_config::meta::credentials::CredentialsProviderChain::first_try(
        "Environment",
        environment::EnvironmentVariableCredentialsProvider::new(),
    )
    .or_else(
        "Profile",
        profile::ProfileFileCredentialsProvider::builder()
            .configure(&config)
            .build(),
    )
    .or_else(
        "WebIdentityToken",
        web_identity_token::WebIdentityTokenCredentialsProvider::builder()
            .configure(&config)
            .build(),
    )
    .or_else(
        "EcsContainer",
        ecs::EcsCredentialsProvider::builder().configure(&config).build(),
    )
    .or_else(
        "Ec2InstanceMetadata",
        imds::credentials::ImdsCredentialsProvider::builder()
            .configure(&config)
            .build(),
    )
}

/// A key, encoded for a URL's path.
fn encode_key(key: &str) -> String {
    let segments: Vec<String> = key
        .split('/')
        .map(|segment| percent_encoding::utf8_percent_encode(segment, KEY_SEGMENT).to_string())
        .collect();
    segments.join("/")
}

/// Whether a request failed because there's no file at its key.
fn is_missing(error: &impl ProvideErrorMetadata) -> bool {
    matches!(error.code(), Some("NoSuchKey" | "NotFound"))
}

fn timestamp(time: &DateTime) -> Option<Timestamp> {
    Timestamp::new(time.secs(), i32::try_from(time.subsec_nanos()).ok()?).ok()
}

/// Whether a bucket is an access point, by its ARN, which has no URL of
/// its own to give.
fn is_access_point(bucket: &str) -> bool {
    bucket.starts_with("arn:")
}

/// Whether a bucket's name can be a label of a host name.
fn is_host_label(bucket: &str) -> bool {
    !bucket.is_empty()
        && bucket.len() <= 63
        && !bucket.starts_with('-')
        && !bucket.ends_with('-')
        && bucket
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filesystem(disk: S3Disk) -> S3Filesystem {
        S3Filesystem::new("s3", &disk.credentials("key", "secret"))
    }

    #[test]
    fn urls_are_at_the_disks_url() {
        let disk = filesystem(S3Disk::new("acme").url("https://cdn.example.com/").root("/media/"));

        assert_eq!(
            disk.url("avatars/me 1.jpg").as_deref(),
            Some("https://cdn.example.com/media/avatars/me%201.jpg")
        );
    }

    #[test]
    fn urls_are_at_the_buckets_endpoint_without_one() {
        let aws = filesystem(S3Disk::new("acme").region("eu-west-1"));
        assert_eq!(
            aws.url("a b.jpg").as_deref(),
            Some("https://acme.s3.eu-west-1.amazonaws.com/a%20b.jpg")
        );

        let path_style = filesystem(S3Disk::new("acme").region("eu-west-1").use_path_style_endpoint(true));
        assert_eq!(
            path_style.url("a.jpg").as_deref(),
            Some("https://s3.eu-west-1.amazonaws.com/acme/a.jpg")
        );

        let dotted = filesystem(S3Disk::new("media.example.com"));
        assert_eq!(
            dotted.url("a.jpg").as_deref(),
            Some("https://s3.us-east-1.amazonaws.com/media.example.com/a.jpg")
        );

        let r2 = filesystem(S3Disk::new("acme").endpoint("https://account.r2.cloudflarestorage.com/"));
        assert_eq!(
            r2.url("a.jpg").as_deref(),
            Some("https://acme.account.r2.cloudflarestorage.com/a.jpg")
        );

        let minio = filesystem(
            S3Disk::new("acme")
                .endpoint("http://localhost:9000")
                .use_path_style_endpoint(true)
                .root("tenants/1"),
        );
        assert_eq!(
            minio.url("a.jpg").as_deref(),
            Some("http://localhost:9000/acme/tenants/1/a.jpg")
        );
    }

    #[test]
    fn a_disk_without_credentials_uses_the_default_chain_outside_a_runtime() {
        let disk = S3Filesystem::new("s3", &S3Disk::new("acme"));
        let _ = disk.client();

        assert_eq!(
            disk.url("a.jpg").as_deref(),
            Some("https://acme.s3.us-east-1.amazonaws.com/a.jpg")
        );
    }

    #[test]
    fn keys_are_encoded_as_the_aws_sdks_encode_them() {
        let disk = filesystem(S3Disk::new("acme").url("https://cdn.example.com"));

        assert_eq!(
            disk.url("a+b & c (1)/caf\u{e9}.jpg").as_deref(),
            Some("https://cdn.example.com/a%2Bb%20%26%20c%20%281%29/caf%C3%A9.jpg")
        );
    }

    #[test]
    fn access_points_are_copied_from_by_their_arn() {
        let arn = "arn:aws:s3:us-east-2:123456789012:accesspoint/environment-bucket";
        let access_point = filesystem(S3Disk::new(arn).endpoint("https://s3-accesspoint.us-east-2.amazonaws.com"));
        assert_eq!(
            access_point.copy_source("a b/c.jpg"),
            format!("{arn}/object/a%20b/c.jpg")
        );

        let bucket = filesystem(S3Disk::new("acme"));
        assert_eq!(bucket.copy_source("a b/c.jpg"), "acme/a%20b/c.jpg");
    }

    #[test]
    fn access_points_have_urls_only_at_the_disks_url() {
        let arn = "arn:aws:s3:us-east-2:123456789012:accesspoint/environment-bucket";
        let disk = S3Disk::new(arn).endpoint("https://s3-accesspoint.us-east-2.amazonaws.com");
        assert_eq!(filesystem(disk.clone()).url("a.jpg"), None);

        let served = filesystem(disk.url("https://media.example.com"));
        assert_eq!(served.url("a.jpg").as_deref(), Some("https://media.example.com/a.jpg"));
    }

    /// Copies larger than one request may make, against the server the
    /// integration tests use, with small parts.
    #[tokio::test]
    async fn large_files_are_copied_in_parts() {
        let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        let Some(endpoint) = var("OMEGA_TEST_S3_ENDPOINT") else {
            return;
        };
        let root = format!("laravel-tests/copy-parts-{}", std::process::id());
        let disk = S3Disk::new(var("OMEGA_TEST_S3_BUCKET").unwrap_or_else(|| "omega-test".to_owned()))
            .credentials(
                var("OMEGA_TEST_S3_KEY").unwrap_or_else(|| "minioadmin".to_owned()),
                var("OMEGA_TEST_S3_SECRET").unwrap_or_else(|| "minioadmin".to_owned()),
            )
            .endpoint(endpoint)
            .use_path_style_endpoint(true)
            .root(root);
        let mut disk = S3Filesystem::new("s3", &disk);
        disk.copy_threshold = 6 * 1024 * 1024;
        disk.copy_part_size = 5 * 1024 * 1024;

        let contents: Vec<u8> = (0..12 * 1024 * 1024).map(|index| (index % 249) as u8).collect();
        Filesystem::write(&disk, "large.css", Bytes::from(contents.clone()))
            .await
            .unwrap();
        Filesystem::rename(&disk, "large.css", "moved/large.css").await.unwrap();

        let copied = Filesystem::read(&disk, "moved/large.css").await.unwrap().unwrap();
        let head = disk
            .client()
            .head_object()
            .bucket(&disk.bucket)
            .key(disk.key("moved/large.css").unwrap());
        let content_type = head.send().await.unwrap().content_type().map(str::to_owned);
        Filesystem::delete_directory(&disk, "").await.unwrap();

        assert!(copied == contents);
        assert_eq!(content_type.as_deref(), Some("text/css"));
        assert_eq!(Filesystem::read(&disk, "large.css").await.unwrap(), None);
    }

    #[test]
    fn a_disk_without_a_bucket_has_no_urls() {
        assert_eq!(filesystem(S3Disk::default()).url("a.jpg"), None);
        assert!(filesystem(S3Disk::default()).bucket().is_err());
    }

    #[test]
    fn paths_are_keys_in_the_root() {
        let disk = filesystem(S3Disk::new("acme").root("/tenants//1/"));

        assert_eq!(disk.key("a/b.txt").unwrap(), "tenants/1/a/b.txt");
        assert_eq!(disk.key("").unwrap(), "tenants/1");
        assert_eq!(disk.prefix("a").unwrap(), "tenants/1/a/");
        assert_eq!(disk.prefix("").unwrap(), "tenants/1/");
        assert!(disk.file_key("", "write").is_err());

        assert_eq!(disk.path_of("tenants/1/a/b.txt"), Some("a/b.txt"));
        assert_eq!(disk.path_of("tenants/1"), None);
        assert_eq!(disk.path_of("tenants/10/a.txt"), None);
        assert_eq!(disk.path_of("tenants/1/a//b.txt"), None);
        assert_eq!(disk.path_of("tenants/1/../b.txt"), None);

        let whole = filesystem(S3Disk::new("acme"));
        assert_eq!(whole.key("a.txt").unwrap(), "a.txt");
        assert_eq!(whole.prefix("").unwrap(), "");
        assert_eq!(whole.path_of("a.txt"), Some("a.txt"));
    }

    #[test]
    fn a_root_outside_the_bucket_is_an_error() {
        let disk = filesystem(S3Disk::new("acme").root("../other"));

        assert!(disk.key("a.txt").is_err());
        assert_eq!(disk.url("a.txt"), None);
    }

    #[test]
    fn files_are_written_with_acls_only_when_the_disk_has_them() {
        let disk = filesystem(S3Disk::new("acme").visibility(Visibility::Public));
        assert_eq!(disk.canned_acl(Visibility::Public), None);

        let acl = filesystem(S3Disk::new("acme").acl(true));
        assert_eq!(acl.canned_acl(Visibility::Public), Some(ObjectCannedAcl::PublicRead));
        assert_eq!(acl.canned_acl(Visibility::Private), Some(ObjectCannedAcl::Private));
    }
}
