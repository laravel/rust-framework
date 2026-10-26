use super::{Error, Result, local::Local};
use crate::config::filesystems::Promotion;
use bytes::{Bytes, BytesMut};
use futures_util::{Stream, StreamExt};
use std::{fmt, pin::Pin, sync::Arc, time::SystemTime};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

/// An owned, fallible stream of file contents.
pub type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes>> + Send + 'static>>;
/// A lazy stream of disk-relative file or directory names.
pub type EntryStream = Pin<Box<dyn Stream<Item = Result<String>> + Send + 'static>>;

/// File attributes.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Metadata {
    /// Length in bytes.
    pub size: u64,
    /// MIME type, if known.
    pub content_type: Option<String>,
    /// Modification time, if supported by the backend.
    pub last_modified: Option<SystemTime>,
}

/// An opened file with attributes from the same file as the returned stream.
#[non_exhaustive]
pub struct ReadFile {
    /// File attributes.
    pub metadata: Metadata,
    /// File contents. Errors can also occur while polling this stream.
    pub stream: ByteStream,
}

impl fmt::Debug for ReadFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadFile")
            .field("metadata", &self.metadata)
            .finish_non_exhaustive()
    }
}

/// A cheaply cloned disk handle. Clones retain fake disk directories and backend resources.
/// Run disk operations within an application context, including when using a retained handle.
#[derive(Clone, Debug)]
pub struct Disk(pub(crate) Arc<Backend>);

pub(crate) enum Backend {
    Local(Arc<Local>),
    #[cfg(feature = "s3")]
    S3(super::s3::S3),
    ReadThrough {
        primary: Disk,
        fallback: Disk,
        promotion: Promotion,
    },
}

impl fmt::Debug for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local(local) => f
                .debug_struct("Local")
                .field("root", &local.config.root)
                .field("fake", &local.fake)
                .finish_non_exhaustive(),
            #[cfg(feature = "s3")]
            Self::S3(s3) => f.debug_struct("S3").field("config", &s3.config).finish_non_exhaustive(),
            Self::ReadThrough {
                primary,
                fallback,
                promotion,
            } => f
                .debug_struct("ReadThrough")
                .field("primary", primary)
                .field("fallback", fallback)
                .field("promotion", promotion)
                .finish(),
        }
    }
}

impl Disk {
    /// Open a file for streaming. Read-through promotion finishes before returning.
    ///
    /// # Errors
    /// Returns path, backend, read, or strict promotion failures.
    pub async fn read_stream(&self, path: &str) -> Result<ReadFile> {
        let path = normalize(path, false)?;
        self.read(&path).await
    }

    fn read<'a>(&'a self, path: &'a str) -> futures_util::future::BoxFuture<'a, Result<ReadFile>> {
        Box::pin(async move {
            match &*self.0 {
                Backend::Local(local) => local.read(path).await,
                #[cfg(feature = "s3")]
                Backend::S3(s3) => s3.read(path).await,
                Backend::ReadThrough {
                    primary,
                    fallback,
                    promotion,
                } => {
                    if primary.exists(path).await? {
                        return primary.read(path).await;
                    }
                    let mut read = fallback.read(path).await?;
                    if *promotion == Promotion::Disabled {
                        return Ok(read);
                    }
                    let file = crate::task::spawn_blocking(tempfile::tempfile)
                        .await
                        .map_err(|e| Error::Backend(Box::new(e)))??;
                    let mut spool = tokio::fs::File::from_std(file);
                    while let Some(chunk) = read.stream.next().await {
                        spool.write_all(&chunk?).await?;
                    }
                    spool.flush().await?;
                    spool.rewind().await?;
                    if primary.exists(path).await? {
                        return primary.read(path).await;
                    }
                    let file = spool.into_std().await;
                    let (file, upload) = crate::task::spawn_blocking(move || -> std::io::Result<_> {
                        let upload = file.try_clone()?;
                        Ok((file, upload))
                    })
                    .await
                    .map_err(|e| Error::Backend(Box::new(e)))??;
                    if let Err(error) = primary.write_stream(path, super::local::stream_file(upload)).await {
                        if *promotion == Promotion::Required {
                            return Err(error);
                        }
                        crate::report(error);
                    }
                    let mut spool = tokio::fs::File::from_std(file);
                    spool.rewind().await?;
                    Ok(ReadFile {
                        metadata: read.metadata,
                        stream: super::local::stream_file(spool.into_std().await),
                    })
                }
            }
        })
    }

    /// Write a stream, atomically replacing local files after the complete stream succeeds.
    ///
    /// # Errors
    /// Returns path, source stream, or backend failures.
    pub async fn write_stream(&self, path: &str, stream: ByteStream) -> Result<()> {
        let path = normalize(path, false)?;
        match &*self.write_disk().0 {
            Backend::Local(local) => local.write(&path, stream).await,
            #[cfg(feature = "s3")]
            Backend::S3(s3) => s3.write(&path, stream).await,
            Backend::ReadThrough { .. } => unreachable!(),
        }
    }

    /// Write bytes to a file.
    ///
    /// # Errors
    /// Returns path or backend failures.
    pub async fn put(&self, path: &str, contents: impl Into<Bytes>) -> Result<()> {
        let contents = contents.into();
        self.write_stream(path, Box::pin(futures_util::stream::once(async { Ok(contents) })))
            .await
    }

    /// Stream an upload under a random filename with its content-detected extension.
    ///
    /// # Errors
    /// Returns invalid paths, upload read errors, or storage failures.
    pub async fn put_file(&self, directory: &str, file: &crate::http::UploadedFile) -> Result<String> {
        let mut name = crate::str::random(40);
        if let Some(extension) = file.extension() {
            name.push('.');
            name.push_str(extension);
        }
        self.put_file_as(directory, file, &name).await
    }

    /// Stream an upload under an explicit filename, returning its disk-relative key.
    ///
    /// # Errors
    /// Returns invalid paths, upload read errors, or storage failures.
    pub async fn put_file_as(&self, directory: &str, file: &crate::http::UploadedFile, name: &str) -> Result<String> {
        let directory = normalize(directory, true)?;
        let name = normalize(name, false)?;
        let path = if directory.is_empty() {
            name
        } else {
            format!("{directory}/{name}")
        };
        let source = tokio::fs::File::open(file.path()).await?;
        self.write_stream(&path, super::local::stream_file(source.into_std().await))
            .await?;
        Ok(path)
    }

    /// Read up to 8 MiB into memory. Use `get_with_limit` or `read_stream` for larger files.
    ///
    /// # Errors
    /// Returns read errors or `Error::ReadLimit`.
    pub async fn get(&self, path: &str) -> Result<Bytes> {
        self.get_with_limit(path, 8 * 1024 * 1024).await
    }

    /// Read a file into memory with an explicit byte limit, checked during streaming too.
    ///
    /// # Errors
    /// Returns read errors or `Error::ReadLimit`.
    pub async fn get_with_limit(&self, path: &str, limit: u64) -> Result<Bytes> {
        let mut read = self.read_stream(path).await?;
        if read.metadata.size > limit {
            return Err(Error::ReadLimit(limit));
        }
        let mut bytes = BytesMut::new();
        while let Some(chunk) = read.stream.next().await {
            let chunk = chunk?;
            if (bytes.len() as u64).saturating_add(chunk.len() as u64) > limit {
                return Err(Error::ReadLimit(limit));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes.freeze())
    }

    /// Decode a JSON file, subject to the default in-memory read limit.
    ///
    /// # Errors
    /// Returns read or JSON decoding errors.
    pub async fn json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        Ok(serde_json::from_slice(&self.get(path).await?)?)
    }

    /// Get attributes without read-through promotion.
    ///
    /// # Errors
    /// Returns path or backend failures.
    pub async fn metadata(&self, path: &str) -> Result<Metadata> {
        let path = normalize(path, false)?;
        let disk = self.read_disk(&path).await?;
        match &*disk.0 {
            Backend::Local(local) => local.metadata(&path).await,
            #[cfg(feature = "s3")]
            Backend::S3(s3) => s3.metadata(&path).await,
            Backend::ReadThrough { .. } => unreachable!(),
        }
    }

    /// Check existence without promotion. Backend errors are not treated as missing files.
    ///
    /// # Errors
    /// Returns invalid paths and backend errors other than not found.
    pub async fn exists(&self, path: &str) -> Result<bool> {
        match self.metadata(path).await {
            Ok(_) => Ok(true),
            Err(e) if e.is_not_found() => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Check whether a file is absent, without promotion.
    ///
    /// # Errors
    /// Returns path or backend failures.
    pub async fn missing(&self, path: &str) -> Result<bool> {
        Ok(!self.exists(path).await?)
    }
    /// Get a file's length without promotion.
    ///
    /// # Errors
    /// Returns path or backend failures.
    pub async fn size(&self, path: &str) -> Result<u64> {
        Ok(self.metadata(path).await?.size)
    }
    /// Get a file's modification time without promotion.
    ///
    /// # Errors
    /// Returns path or backend failures.
    pub async fn last_modified(&self, path: &str) -> Result<Option<SystemTime>> {
        Ok(self.metadata(path).await?.last_modified)
    }
    /// Get a file's MIME type without promotion.
    ///
    /// # Errors
    /// Returns path or backend failures.
    pub async fn mime_type(&self, path: &str) -> Result<Option<String>> {
        Ok(self.metadata(path).await?.content_type)
    }

    /// Delete a file; a missing file is already deleted. Read-through deletes fallback first.
    ///
    /// # Errors
    /// Returns path or backend failures.
    pub async fn delete(&self, path: &str) -> Result<()> {
        let path = normalize(path, false)?;
        self.delete_inner(&path).await
    }
    fn delete_inner<'a>(&'a self, path: &'a str) -> futures_util::future::BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            match &*self.0 {
                Backend::Local(local) => local.delete(path).await,
                #[cfg(feature = "s3")]
                Backend::S3(s3) => s3.delete(path).await,
                Backend::ReadThrough { primary, fallback, .. } => {
                    if fallback.exists(path).await? {
                        fallback.delete_inner(path).await?;
                    }
                    primary.delete_inner(path).await
                }
            }
        })
    }

    /// Copy to another path on this disk.
    ///
    /// # Errors
    /// Returns source, destination, or self-copy errors.
    pub async fn copy(&self, path: &str, destination: &str) -> Result<()> {
        if let Backend::ReadThrough { primary, fallback, .. } = &*self.0 {
            if primary.exists(path).await? {
                Box::pin(primary.copy(path, destination)).await
            } else {
                fallback.copy_to_disk(primary, path).to(destination).await
            }
        } else {
            self.copy_to_disk(self, path).to(destination).await
        }
    }
    /// Move to another path on this disk. Local disks rename the file. Other disks delete the source after a
    /// successful copy.
    ///
    /// # Errors
    /// Returns copy or source deletion errors; a failed deletion may leave both files.
    pub async fn move_to(&self, path: &str, destination: &str) -> Result<()> {
        if let Backend::ReadThrough { primary, fallback, .. } = &*self.0 {
            let path = normalize(path, false)?;
            let destination = normalize(destination, false)?;
            if self
                .deletes_destination(&path, &primary.write_disk(), &destination)
                .await?
            {
                return Err(Error::invalid_path(&destination, "can't move a file onto itself"));
            }
            if primary.exists(&path).await? {
                Box::pin(primary.move_to(&path, &destination)).await?;
            } else {
                fallback.copy_to_disk(primary, &path).to(&destination).await?;
            }
            if fallback.exists(&path).await? {
                fallback.delete(&path).await?;
            }
            Ok(())
        } else {
            self.move_to_disk(self, path).to(destination).await
        }
    }
    /// Begin a streaming copy to another disk, including across buckets.
    pub fn copy_to_disk(&self, destination: &Disk, path: &str) -> Transfer {
        Transfer {
            source: self.clone(),
            destination: destination.clone(),
            path: path.into(),
            delete: false,
        }
    }
    /// Begin a streaming move to another disk. This is not an atomic operation.
    pub fn move_to_disk(&self, destination: &Disk, path: &str) -> Transfer {
        Transfer {
            source: self.clone(),
            destination: destination.clone(),
            path: path.into(),
            delete: true,
        }
    }

    /// List immediate files on the primary disk.
    pub fn files(&self, path: &str) -> EntryStream {
        self.list(path, false, false)
    }
    /// List files recursively on the primary disk.
    pub fn all_files(&self, path: &str) -> EntryStream {
        self.list(path, true, false)
    }
    /// List immediate directories on the primary disk.
    pub fn directories(&self, path: &str) -> EntryStream {
        self.list(path, false, true)
    }
    /// List directories recursively on the primary disk.
    pub fn all_directories(&self, path: &str) -> EntryStream {
        self.list(path, true, true)
    }
    fn list(&self, path: &str, recursive: bool, directories: bool) -> EntryStream {
        let path = match normalize(path, true) {
            Ok(path) => path,
            Err(e) => return Box::pin(futures_util::stream::once(async { Err(e) })),
        };
        match &*self.write_disk().0 {
            Backend::Local(local) => local.clone().list(path, recursive, directories),
            #[cfg(feature = "s3")]
            Backend::S3(s3) => s3.clone().list(path, recursive, directories),
            Backend::ReadThrough { .. } => unreachable!(),
        }
    }
    /// Create a directory on the primary disk.
    ///
    /// # Errors
    /// Returns path or backend failures.
    pub async fn make_directory(&self, path: &str) -> Result<()> {
        let path = normalize(path, false)?;
        match &*self.write_disk().0 {
            Backend::Local(local) => local.make_directory(&path).await,
            #[cfg(feature = "s3")]
            Backend::S3(s3) => s3.make_directory(&path).await,
            Backend::ReadThrough { .. } => unreachable!(),
        }
    }
    /// Check for a directory on either side of a read-through disk, without promotion.
    ///
    /// # Errors
    /// Returns invalid paths or backend failures.
    pub async fn directory_exists(&self, path: &str) -> Result<bool> {
        let path = normalize(path, false)?;
        match &*self.0 {
            Backend::Local(local) => local.directory_exists(&path).await,
            #[cfg(feature = "s3")]
            Backend::S3(s3) => s3.directory_exists(&path).await,
            Backend::ReadThrough { primary, fallback, .. } => {
                Ok(Box::pin(primary.directory_exists(&path)).await?
                    || Box::pin(fallback.directory_exists(&path)).await?)
            }
        }
    }

    /// Recursively delete a directory, fallback first on read-through disks. The root cannot be removed.
    ///
    /// # Errors
    /// Returns path or backend failures.
    pub async fn delete_directory(&self, path: &str) -> Result<()> {
        let path = normalize(path, false)?;
        match &*self.0 {
            Backend::Local(local) => local.delete_directory(&path).await,
            #[cfg(feature = "s3")]
            Backend::S3(s3) => s3.delete_directory(&path).await,
            Backend::ReadThrough { primary, fallback, .. } => {
                if fallback.directory_exists(&path).await? {
                    Box::pin(fallback.delete_directory(&path)).await?;
                }
                Box::pin(primary.delete_directory(&path)).await
            }
        }
    }

    pub(crate) fn write_disk(&self) -> Disk {
        match &*self.0 {
            Backend::ReadThrough { primary, .. } => primary.write_disk(),
            _ => self.clone(),
        }
    }
    pub(crate) fn read_disk<'a>(&'a self, path: &'a str) -> futures_util::future::BoxFuture<'a, Result<Disk>> {
        Box::pin(async move {
            match &*self.0 {
                Backend::ReadThrough { primary, fallback, .. } => {
                    if primary.exists(path).await? {
                        primary.read_disk(path).await
                    } else {
                        fallback.read_disk(path).await
                    }
                }
                _ => Ok(self.clone()),
            }
        })
    }
    pub(crate) fn local_mount(&self) -> Option<&str> {
        match &*self.0 {
            Backend::Local(local) => local.config.mount.as_deref(),
            Backend::ReadThrough { primary, .. } => primary.local_mount(),
            #[cfg(feature = "s3")]
            Backend::S3(_) => None,
        }
    }
    pub(crate) fn fake_without_mount(&self) -> Option<&str> {
        match &*self.0 {
            Backend::Local(local) if local.config.mount.is_none() => local.fake.as_deref(),
            _ => None,
        }
    }
    pub(crate) fn public_url(&self) -> Result<Option<String>> {
        match &*self.0 {
            Backend::Local(local) if local.config.public => Ok(local.config.mount.clone()),
            #[cfg(feature = "s3")]
            Backend::S3(s3) => s3.public_url().map(Some),
            Backend::ReadThrough { primary, .. } => primary.public_url(),
            _ => Ok(None),
        }
    }
    pub(crate) async fn presign(
        &self,
        path: &str,
        expires: SystemTime,
        upload: bool,
    ) -> Result<super::web::SignedRequest> {
        let path = normalize(path, false)?;
        let disk = if upload {
            self.write_disk()
        } else {
            self.read_disk(&path).await?
        };
        match &*disk.0 {
            #[cfg(feature = "s3")]
            Backend::S3(s3) => s3.presign(&path, expires, upload).await,
            _ => {
                let _ = (expires, path);
                Err(Error::Unsupported("local disks use application-signed URLs".into()))
            }
        }
    }

    async fn same_backend(&self, other: &Disk) -> Result<bool> {
        if Arc::ptr_eq(&self.0, &other.0) {
            return Ok(true);
        }
        match (&*self.0, &*other.0) {
            (Backend::Local(a), Backend::Local(b)) => a.same_root(b).await,
            #[cfg(feature = "s3")]
            // Different endpoints and signing regions may still address the same bucket...
            (Backend::S3(a), Backend::S3(b)) => Ok(a.config.bucket == b.config.bucket),
            _ => Ok(false),
        }
    }

    async fn same_object(&self, path: &str, other: &Disk, destination: &str) -> Result<bool> {
        if path == destination && self.same_backend(other).await? {
            return Ok(true);
        }
        match (&*self.0, &*other.0) {
            (Backend::Local(a), Backend::Local(b)) => a.same_file(path, b, destination).await,
            _ => Ok(false),
        }
    }

    fn deletes_destination<'a>(
        &'a self,
        path: &'a str,
        other: &'a Disk,
        destination: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            match &*self.0 {
                Backend::ReadThrough { primary, fallback, .. } => {
                    Ok(primary.deletes_destination(path, other, destination).await?
                        || fallback.deletes_destination(path, other, destination).await?)
                }
                _ => {
                    if path == destination && self.same_backend(other).await? {
                        return Ok(true);
                    }
                    if !self.exists(path).await? {
                        return Ok(false);
                    }
                    self.same_object(path, other, destination).await
                }
            }
        })
    }
}

/// A pending cross-disk copy or move.
#[derive(Debug)]
#[must_use = "a transfer does nothing until it's awaited"]
pub struct Transfer {
    source: Disk,
    destination: Disk,
    path: String,
    delete: bool,
}

impl std::future::IntoFuture for Transfer {
    type Output = Result<()>;
    type IntoFuture = futures_util::future::BoxFuture<'static, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        let path = self.path.clone();
        Box::pin(async move { self.to(&path).await })
    }
}

impl Transfer {
    /// Complete the transfer at a disk-relative destination path.
    /// Identical bucket names and object keys are rejected even across different S3 endpoints,
    /// because endpoint aliases may refer to the same bucket.
    ///
    /// # Errors
    /// Rejects self-copies, and returns read, write, or subsequent deletion errors.
    pub async fn to(self, destination: &str) -> Result<()> {
        let path = normalize(&self.path, false)?;
        let destination = normalize(destination, false)?;
        let source_disk = self.source.read_disk(&path).await?;
        let destination_disk = self.destination.write_disk();
        if source_disk.same_object(&path, &destination_disk, &destination).await?
            || (self.delete
                && self
                    .source
                    .deletes_destination(&path, &destination_disk, &destination)
                    .await?)
        {
            return Err(Error::invalid_path(&destination, "can't transfer a file onto itself"));
        }
        #[cfg(feature = "s3")]
        if let (Backend::S3(source), Backend::S3(target)) = (&*self.source.0, &*destination_disk.0)
            && target.copy_from(source, &path, &destination).await?
        {
            if self.delete {
                self.source.delete(&path).await?;
            }
            return Ok(());
        }
        if self.delete
            && let (Backend::Local(source), Backend::Local(target)) = (&*self.source.0, &*destination_disk.0)
            && source.same_root(target).await?
            && source.rename(&path, &destination).await?
        {
            return Ok(());
        }
        let read = self.source.read_stream(&path).await?;
        self.destination.write_stream(&destination, read.stream).await?;
        if self.delete {
            self.source.delete(&path).await?;
        }
        Ok(())
    }
}

pub(crate) fn normalize(path: &str, allow_empty: bool) -> Result<String> {
    if path.starts_with('/') || path.contains('\\') || path.chars().any(char::is_control) {
        return Err(Error::invalid_path(
            path,
            "storage paths must be relative and contain no control characters or backslashes",
        ));
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        if part.starts_with(".omega-storage-") {
            return Err(Error::invalid_path(
                path,
                "the `.omega-storage-` prefix is reserved for unpublished writes",
            ));
        }
        match part {
            "" | "." => {}
            ".." => return Err(Error::invalid_path(path, "parent traversal is forbidden")),
            _ => parts.push(part),
        }
    }
    if parts.is_empty() && !allow_empty {
        return Err(Error::invalid_path(path, "an object path is required"));
    }
    Ok(parts.join("/"))
}
