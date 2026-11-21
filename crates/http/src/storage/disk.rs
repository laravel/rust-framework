use super::{error, local::Local};
use crate::Result;
use crate::config::filesystems::Promotion;
use bytes::{Bytes, BytesMut};
use futures_util::{Stream, StreamExt};
use std::{fmt, pin::Pin, sync::Arc, time::SystemTime};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

/// A stream of a file's contents, in chunks. A chunk is an error when the read fails partway.
pub type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes>> + Send + 'static>>;
/// A stream of file or directory paths, relative to the disk's root, read as the stream is polled.
pub type EntryStream = Pin<Box<dyn Stream<Item = Result<String>> + Send + 'static>>;

/// A file's size, MIME type, and modification time.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Metadata {
    /// The file's size in bytes.
    pub size: u64,
    /// The file's MIME type, or `None` when the disk doesn't know it.
    pub content_type: Option<String>,
    /// When the file was last modified, or `None` when the disk doesn't report it.
    pub last_modified: Option<SystemTime>,
}

/// An open file, which [`Disk::read_stream`] returns. Its metadata describes the same file the
/// stream reads, even when another writer replaces the file meanwhile.
#[non_exhaustive]
pub struct ReadFile {
    /// The file's size, MIME type, and modification time.
    pub metadata: Metadata,
    /// The file's contents. A read that fails partway yields an error.
    pub stream: ByteStream,
}

impl fmt::Debug for ReadFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadFile")
            .field("metadata", &self.metadata)
            .finish_non_exhaustive()
    }
}

/// A named place to keep files: a local directory, an S3 bucket, or a read-through pair of disks.
///
/// Get one with [`storage::disk`](super::disk) or [`storage::default_disk`](super::default_disk).
/// Clones are cheap and share the disk. A clone of a [fake](super::fake) disk keeps its temporary
/// directory alive.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// use laravel::storage;
///
/// let reports = storage::disk("s3")?;
/// reports.put("reports/monthly.csv", "name,total\nTaylor,42\n").await?;
///
/// let contents = reports.get("reports/monthly.csv").await?;
/// # Ok(()) }
/// ```
///
/// Operations on a local disk panic outside an application context. To use a disk in a task,
/// spawn the task with [`laravel::task::spawn`](crate::task::spawn), not `tokio::spawn`.
#[derive(Clone, Debug)]
pub struct Disk(pub(crate) Arc<Backend>);

pub(crate) enum Backend {
    Store(Store),
    ReadThrough {
        primary: Disk,
        fallback: Disk,
        promotion: Promotion,
    },
}

/// Where files are actually kept. Writes and promotions always land in one.
pub(crate) enum Store {
    Local(Arc<Local>),
    #[cfg(feature = "s3")]
    S3(super::s3::S3),
}

impl fmt::Debug for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(store) => store.fmt(f),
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

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local(local) => f
                .debug_struct("Local")
                .field("root", &local.root)
                .field("fake", &local.fake.as_ref().map(|fake| &fake.name))
                .finish_non_exhaustive(),
            #[cfg(feature = "s3")]
            Self::S3(s3) => f.debug_struct("S3").field("config", &s3.config).finish_non_exhaustive(),
        }
    }
}

impl Disk {
    /// Open a file for streaming, with no limit on its size. On a read-through disk, a file read
    /// from the fallback is copied to the primary before this returns, as the disk's promotion
    /// setting says.
    ///
    /// # Errors
    ///
    /// Fails with [`NotFound`](super::NotFound) when the file doesn't exist, with
    /// [`InvalidPath`](super::InvalidPath) for an invalid path, or when the disk can't be read. With
    /// [`Promotion::Required`](crate::config::filesystems::Promotion::Required), also fails when
    /// the copy to the primary fails.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    pub async fn read_stream(&self, path: &str) -> Result<ReadFile> {
        let path = normalize(path, false)?;
        self.read(&path).await
    }

    fn read<'a>(&'a self, path: &'a str) -> futures_util::future::BoxFuture<'a, Result<ReadFile>> {
        Box::pin(async move {
            match &*self.0 {
                Backend::Store(store) => store.read_range(path, None).await,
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
                    let file = crate::task::spawn_blocking(tempfile::tempfile).await??;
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
                    .await??;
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

    /// Write a stream to `path`, replacing any file there. A local disk replaces the file only after
    /// the whole stream is written. A read-through disk writes to its primary.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, with the stream's
    /// error, or when the disk can't be written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    pub async fn write_stream(&self, path: &str, stream: ByteStream) -> Result<()> {
        let path = normalize(path, false)?;
        self.write_store().write(&path, stream).await
    }

    /// Write `contents` to `path`, replacing any file there.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, or when the disk can't
    /// be written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    pub async fn put(&self, path: &str, contents: impl Contents) -> Result<()> {
        let contents = contents.into_bytes();
        self.write_stream(path, Box::pin(futures_util::stream::once(async { Ok(contents) })))
            .await
    }

    /// Store an upload in `directory` under a random 40-character name, and return its path. The
    /// name ends with the [extension](crate::http::UploadedFile::extension) of the upload's
    /// content, when it has one. An empty `directory` stores the file at the disk's root.
    ///
    /// ```no_run
    /// # async fn example(avatar: laravel::http::UploadedFile) -> laravel::Result<()> {
    /// let path = laravel::storage::disk("public")?.put_file("avatars", &avatar).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid directory, when the upload
    /// can't be read, or when the disk can't be written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    pub async fn put_file(&self, directory: &str, file: &crate::http::UploadedFile) -> Result<String> {
        let mut name = crate::str::random(40);
        if let Some(extension) = file.extension() {
            name.push('.');
            name.push_str(extension);
        }
        self.put_file_as(directory, file, &name).await
    }

    /// Store an upload as `directory/name`, and return its path.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid directory or name, when the
    /// upload can't be read, or when the disk can't be written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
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

    /// Read a file of up to 8 MiB into memory. For larger files, use
    /// [`get_with_limit`](Self::get_with_limit) or [`read_stream`](Self::read_stream).
    ///
    /// # Errors
    ///
    /// Fails with [`NotFound`](super::NotFound) when the file doesn't exist,
    /// [`TooLarge`](super::TooLarge) when it's over 8 MiB, or as [`read_stream`](Self::read_stream)
    /// does.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    pub async fn get(&self, path: &str) -> Result<Bytes> {
        self.get_with_limit(path, 8 * 1024 * 1024).await
    }

    /// Read a file of up to `limit` bytes into memory. The limit applies to the bytes read too, so
    /// a file that grows during the read can't exceed it.
    ///
    /// # Errors
    ///
    /// Fails with [`NotFound`](super::NotFound) when the file doesn't exist,
    /// [`TooLarge`](super::TooLarge) when it's over `limit`, or as [`read_stream`](Self::read_stream)
    /// does.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    pub async fn get_with_limit(&self, path: &str, limit: u64) -> Result<Bytes> {
        let mut read = self.read_stream(path).await?;
        if read.metadata.size > limit {
            return Err(error::too_large(limit));
        }
        let mut bytes = BytesMut::new();
        while let Some(chunk) = read.stream.next().await {
            let chunk = chunk?;
            if (bytes.len() as u64).saturating_add(chunk.len() as u64) > limit {
                return Err(error::too_large(limit));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes.freeze())
    }

    /// Read a JSON file of up to 8 MiB as a `T`.
    ///
    /// # Errors
    ///
    /// Fails as [`get`](Self::get) does, or when the file isn't JSON that matches `T`.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    pub async fn json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        Ok(serde_json::from_slice(&self.get(path).await?)?)
    }

    /// A file's size, MIME type, and modification time. A read-through disk reads them from the
    /// primary when it has the file, and otherwise from the fallback, without copying the file.
    ///
    /// # Errors
    ///
    /// Fails with [`NotFound`](super::NotFound) when the file doesn't exist, with
    /// [`InvalidPath`](super::InvalidPath) for an invalid path, or when the disk can't be read.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    pub async fn metadata(&self, path: &str) -> Result<Metadata> {
        let path = normalize(path, false)?;
        self.read_store(&path).await?.metadata(&path).await
    }

    /// Whether a file exists. A read-through disk checks its primary, then its fallback.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, or when the disk can't
    /// be read. A disk that can't be read is an error, not a missing file.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    pub async fn exists(&self, path: &str) -> Result<bool> {
        match self.metadata(path).await {
            Ok(_) => Ok(true),
            Err(e) if e.is::<super::NotFound>() => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Whether a file is missing. See [`exists`](Self::exists).
    ///
    /// # Errors
    ///
    /// Fails as [`exists`](Self::exists) does.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    pub async fn missing(&self, path: &str) -> Result<bool> {
        Ok(!self.exists(path).await?)
    }
    /// A file's size in bytes. See [`metadata`](Self::metadata).
    ///
    /// # Errors
    ///
    /// Fails as [`metadata`](Self::metadata) does.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    pub async fn size(&self, path: &str) -> Result<u64> {
        Ok(self.metadata(path).await?.size)
    }
    /// A file's modification time, or `None` when the disk doesn't report it. See [`metadata`](Self::metadata).
    ///
    /// # Errors
    ///
    /// Fails as [`metadata`](Self::metadata) does.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    pub async fn last_modified(&self, path: &str) -> Result<Option<SystemTime>> {
        Ok(self.metadata(path).await?.last_modified)
    }
    /// A file's MIME type, or `None` when the disk doesn't know it. See [`metadata`](Self::metadata).
    ///
    /// # Errors
    ///
    /// Fails as [`metadata`](Self::metadata) does.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    pub async fn mime_type(&self, path: &str) -> Result<Option<String>> {
        Ok(self.metadata(path).await?.content_type)
    }

    /// Delete a file. Deleting a missing file succeeds. A read-through disk deletes the file from
    /// its fallback, then from its primary.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, or when the disk can't
    /// be written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    pub async fn delete(&self, path: &str) -> Result<()> {
        let path = normalize(path, false)?;
        self.delete_inner(&path).await
    }
    fn delete_inner<'a>(&'a self, path: &'a str) -> futures_util::future::BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            match &*self.0 {
                Backend::Store(store) => store.delete(path).await,
                Backend::ReadThrough { primary, fallback, .. } => {
                    if fallback.exists(path).await? {
                        fallback.delete_inner(path).await?;
                    }
                    primary.delete_inner(path).await
                }
            }
        })
    }

    /// Copy a file to `destination` on this disk, replacing any file there.
    ///
    /// # Errors
    ///
    /// Fails with [`NotFound`](super::NotFound) when the file doesn't exist, with
    /// [`InvalidPath`](super::InvalidPath) for an invalid path or a copy onto itself, or when the
    /// disk can't be read or written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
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
    /// Move a file to `destination` on this disk, replacing any file there. A local disk renames
    /// the file. Other disks copy it, then delete the original.
    ///
    /// # Errors
    ///
    /// Fails as [`copy`](Self::copy) does, or when the original can't be deleted. A failed deletion
    /// leaves both files.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    pub async fn move_to(&self, path: &str, destination: &str) -> Result<()> {
        if let Backend::ReadThrough { primary, fallback, .. } = &*self.0 {
            let path = normalize(path, false)?;
            let destination = normalize(destination, false)?;
            if self
                .deletes_destination(&path, primary.write_store(), &destination)
                .await?
            {
                return Err(error::invalid_path(&destination, "can't move a file onto itself"));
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
    /// Copy a file to another disk, such as another S3 bucket. Await the returned [`Transfer`] to
    /// copy the file to the same path, or call [`to`](Transfer::to) to choose the destination path.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// use laravel::storage;
    ///
    /// let local = storage::disk("local")?;
    /// local.copy_to_disk(&storage::disk("s3")?, "reports/monthly.csv").await?;
    /// # Ok(()) }
    /// ```
    pub fn copy_to_disk(&self, destination: &Disk, path: &str) -> Transfer {
        Transfer {
            source: self.clone(),
            destination: destination.clone(),
            path: path.into(),
            delete: false,
        }
    }
    /// Move a file to another disk, as [`copy_to_disk`](Self::copy_to_disk) does, then delete the
    /// original. Another process may see the file on both disks before the original is deleted.
    pub fn move_to_disk(&self, destination: &Disk, path: &str) -> Transfer {
        Transfer {
            source: self.clone(),
            destination: destination.clone(),
            path: path.into(),
            delete: true,
        }
    }

    /// The files directly in the directory at `path`, relative to the disk's root. An empty `path` lists the root.
    /// A read-through disk lists its primary. The stream yields an error for an invalid path.
    pub fn files(&self, path: &str) -> EntryStream {
        self.list(path, false, false)
    }
    /// The files in the directory at `path` and its subdirectories, relative to the disk's root. An empty `path` lists the root.
    /// A read-through disk lists its primary. The stream yields an error for an invalid path.
    pub fn all_files(&self, path: &str) -> EntryStream {
        self.list(path, true, false)
    }
    /// The directories directly in the directory at `path`, relative to the disk's root. An empty `path` lists the root.
    /// A read-through disk lists its primary. The stream yields an error for an invalid path.
    pub fn directories(&self, path: &str) -> EntryStream {
        self.list(path, false, true)
    }
    /// The directories in the directory at `path` and its subdirectories, relative to the disk's root. An empty `path` lists the root.
    /// A read-through disk lists its primary. The stream yields an error for an invalid path.
    pub fn all_directories(&self, path: &str) -> EntryStream {
        self.list(path, true, true)
    }
    fn list(&self, path: &str, recursive: bool, directories: bool) -> EntryStream {
        let path = match normalize(path, true) {
            Ok(path) => path,
            Err(e) => return Box::pin(futures_util::stream::once(async { Err(e) })),
        };
        match self.write_store() {
            Store::Local(local) => local.clone().list(path, recursive, directories),
            #[cfg(feature = "s3")]
            Store::S3(s3) => s3.clone().list(path, recursive, directories),
        }
    }
    /// Create a directory and any missing parents. A read-through disk creates it on its primary.
    /// S3 has no directories, only shared path prefixes, so an S3 disk writes an empty object
    /// named after the directory with a trailing `/`.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, or when the disk can't
    /// be written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    pub async fn make_directory(&self, path: &str) -> Result<()> {
        let path = normalize(path, false)?;
        match self.write_store() {
            Store::Local(local) => local
                .make_directory(&path)
                .await
                .map_err(|error| local.failed("create", &path, error)),
            #[cfg(feature = "s3")]
            Store::S3(s3) => s3
                .make_directory(&path)
                .await
                .map_err(|error| s3.failed("create", &path, error)),
        }
    }
    /// Whether a directory exists. A read-through disk checks its primary, then its fallback.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, or when the disk can't
    /// be read.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    pub async fn directory_exists(&self, path: &str) -> Result<bool> {
        let path = normalize(path, false)?;
        match &*self.0 {
            Backend::Store(Store::Local(local)) => local.directory_exists(&path).await,
            #[cfg(feature = "s3")]
            Backend::Store(Store::S3(s3)) => s3.directory_exists(&path).await,
            Backend::ReadThrough { primary, fallback, .. } => {
                Ok(Box::pin(primary.directory_exists(&path)).await?
                    || Box::pin(fallback.directory_exists(&path)).await?)
            }
        }
    }

    /// Delete a directory and everything in it. A read-through disk deletes it from its fallback,
    /// then from its primary.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, including the disk's
    /// root, or when the disk can't be written.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    pub async fn delete_directory(&self, path: &str) -> Result<()> {
        let path = normalize(path, false)?;
        match &*self.0 {
            Backend::Store(Store::Local(local)) => local
                .delete_directory(&path)
                .await
                .map_err(|error| local.failed("delete", &path, error)),
            #[cfg(feature = "s3")]
            Backend::Store(Store::S3(s3)) => s3
                .delete_directory(&path)
                .await
                .map_err(|error| s3.failed("delete", &path, error)),
            Backend::ReadThrough { primary, fallback, .. } => {
                if fallback.directory_exists(&path).await? {
                    Box::pin(fallback.delete_directory(&path)).await?;
                }
                Box::pin(primary.delete_directory(&path)).await
            }
        }
    }

    pub(crate) fn write_store(&self) -> &Store {
        match &*self.0 {
            Backend::Store(store) => store,
            Backend::ReadThrough { primary, .. } => primary.write_store(),
        }
    }

    /// The store holding a file now: a read-through disk's primary when it has it, else its fallback.
    pub(crate) fn read_store<'a>(&'a self, path: &'a str) -> futures_util::future::BoxFuture<'a, Result<&'a Store>> {
        Box::pin(async move {
            match &*self.0 {
                Backend::Store(store) => Ok(store),
                Backend::ReadThrough { primary, fallback, .. } => {
                    if primary.exists(path).await? {
                        primary.read_store(path).await
                    } else {
                        fallback.read_store(path).await
                    }
                }
            }
        })
    }

    fn deletes_destination<'a>(
        &'a self,
        path: &'a str,
        other: &'a Store,
        destination: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            match &*self.0 {
                Backend::ReadThrough { primary, fallback, .. } => {
                    Ok(primary.deletes_destination(path, other, destination).await?
                        || fallback.deletes_destination(path, other, destination).await?)
                }
                Backend::Store(store) => {
                    if path == destination && store.same_backend(other).await? {
                        return Ok(true);
                    }
                    if !self.exists(path).await? {
                        return Ok(false);
                    }
                    store.same_object(path, other, destination).await
                }
            }
        })
    }
}

impl Store {
    pub(crate) async fn read_range(&self, path: &str, range: Option<&str>) -> Result<ReadFile> {
        match self {
            Self::Local(local) => local
                .read_range(path, range)
                .await
                .map_err(|error| local.failed("read", path, error)),
            #[cfg(feature = "s3")]
            Self::S3(s3) => s3
                .read_range(path, range)
                .await
                .map_err(|error| s3.failed("read", path, error)),
        }
    }

    async fn write(&self, path: &str, stream: ByteStream) -> Result<()> {
        match self {
            Self::Local(local) => local
                .write(path, stream)
                .await
                .map_err(|error| local.failed("write", path, error)),
            #[cfg(feature = "s3")]
            Self::S3(s3) => s3
                .write(path, stream)
                .await
                .map_err(|error| s3.failed("write", path, error)),
        }
    }

    async fn metadata(&self, path: &str) -> Result<Metadata> {
        match self {
            Self::Local(local) => local
                .metadata(path)
                .await
                .map_err(|error| local.failed("read", path, error)),
            #[cfg(feature = "s3")]
            Self::S3(s3) => s3.metadata(path).await.map_err(|error| s3.failed("read", path, error)),
        }
    }

    async fn delete(&self, path: &str) -> Result<()> {
        match self {
            Self::Local(local) => local
                .delete(path)
                .await
                .map_err(|error| local.failed("delete", path, error)),
            #[cfg(feature = "s3")]
            Self::S3(s3) => s3.delete(path).await.map_err(|error| s3.failed("delete", path, error)),
        }
    }

    pub(crate) fn local_mount(&self) -> Option<&str> {
        match self {
            Self::Local(local) => local.mount.as_deref(),
            #[cfg(feature = "s3")]
            Self::S3(_) => None,
        }
    }

    pub(crate) fn fake_without_mount(&self) -> Option<&str> {
        match self {
            Self::Local(local) if local.mount.is_none() => local.fake.as_ref().map(|fake| fake.name.as_str()),
            _ => None,
        }
    }

    pub(crate) fn public_url(&self) -> Result<Option<String>> {
        match self {
            Self::Local(local) => Ok(if local.public { local.mount.clone() } else { None }),
            #[cfg(feature = "s3")]
            Self::S3(s3) => s3.public_url().map(Some),
        }
    }

    async fn same_backend(&self, other: &Store) -> Result<bool> {
        match (self, other) {
            (Self::Local(a), Self::Local(b)) => a.same_root(b).await,
            #[cfg(feature = "s3")]
            // Different endpoints and signing regions may still address the same bucket...
            (Self::S3(a), Self::S3(b)) => Ok(a.config.bucket == b.config.bucket),
            #[cfg(feature = "s3")]
            _ => Ok(false),
        }
    }

    async fn same_object(&self, path: &str, other: &Store, destination: &str) -> Result<bool> {
        if path == destination && self.same_backend(other).await? {
            return Ok(true);
        }
        match (self, other) {
            (Self::Local(a), Self::Local(b)) => a.same_file(path, b, destination).await,
            #[cfg(feature = "s3")]
            _ => Ok(false),
        }
    }
}

/// A copy or move to another disk, which [`Disk::copy_to_disk`] and [`Disk::move_to_disk`] return.
/// Await it to keep the file's path, or call [`to`](Self::to) to choose another.
///
/// Awaiting it fails as [`to`](Self::to) does.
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
    /// Copy or move the file to `destination` on the other disk. Between S3 disks, S3 copies the
    /// object itself when it can, and a move within one local root renames the file. Other
    /// transfers stream the bytes.
    ///
    /// # Errors
    ///
    /// Fails with [`InvalidPath`](super::InvalidPath) for an invalid path, or for a transfer onto
    /// the file itself, which includes S3 disks with the same bucket name and key, even on other
    /// endpoints. Also fails when the file can't be read or written, or a moved original can't be
    /// deleted.
    ///
    /// # Panics
    ///
    /// On a local disk, panics outside an application context.
    pub async fn to(self, destination: &str) -> Result<()> {
        let path = normalize(&self.path, false)?;
        let destination = normalize(destination, false)?;
        let source_store = self.source.read_store(&path).await?;
        let destination_store = self.destination.write_store();
        if source_store.same_object(&path, destination_store, &destination).await?
            || (self.delete
                && self
                    .source
                    .deletes_destination(&path, destination_store, &destination)
                    .await?)
        {
            return Err(error::invalid_path(&destination, "can't transfer a file onto itself"));
        }
        #[cfg(feature = "s3")]
        if let (Backend::Store(Store::S3(source)), Store::S3(target)) = (&*self.source.0, destination_store)
            && target.copy_from(source, &path, &destination).await?
        {
            if self.delete {
                self.source.delete(&path).await?;
            }
            return Ok(());
        }
        if self.delete
            && let (Backend::Store(Store::Local(source)), Store::Local(target)) = (&*self.source.0, destination_store)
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

/// The name prefix of a local write's temporary file, which paths can't use.
pub(super) const TEMPORARY_PREFIX: &str = ".laravel-storage-";

pub(crate) fn normalize(path: &str, allow_empty: bool) -> Result<String> {
    if path.starts_with('/') || path.contains('\\') || path.chars().any(char::is_control) {
        return Err(error::invalid_path(
            path,
            "storage paths must be relative and contain no control characters or backslashes",
        ));
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        if part.starts_with(TEMPORARY_PREFIX) {
            return Err(error::invalid_path(
                path,
                format!("the `{TEMPORARY_PREFIX}` prefix is reserved for unpublished writes"),
            ));
        }
        match part {
            "" | "." => {}
            ".." => return Err(error::invalid_path(path, "parent traversal is forbidden")),
            _ => parts.push(part),
        }
    }
    if parts.is_empty() && !allow_empty {
        return Err(error::invalid_path(path, "an object path is required"));
    }
    Ok(parts.join("/"))
}

/// What [`Disk::put`] writes: owned bytes or text, which it takes without copying, or a borrowed
/// `&str`, `&String`, `&[u8]`, or `&Vec<u8>`, which it copies.
pub trait Contents {
    /// The bytes to write.
    fn into_bytes(self) -> Bytes;
}

macro_rules! owned_contents {
    ($($type:ty),*) => {$(
        impl Contents for $type {
            fn into_bytes(self) -> Bytes {
                Bytes::from(self)
            }
        }
    )*};
}

owned_contents!(Bytes, Vec<u8>, String, Box<[u8]>);

macro_rules! borrowed_contents {
    ($($type:ty),*) => {$(
        impl Contents for &$type {
            fn into_bytes(self) -> Bytes {
                Bytes::copy_from_slice(AsRef::<[u8]>::as_ref(self))
            }
        }
    )*};
}

borrowed_contents!(str, String, [u8], Vec<u8>, Bytes);

impl<const N: usize> Contents for &[u8; N] {
    fn into_bytes(self) -> Bytes {
        Bytes::copy_from_slice(self)
    }
}
