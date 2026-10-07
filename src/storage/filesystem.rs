//! The driver behind a disk.

use std::future::Future;
use std::path::{Path, PathBuf};

use bytes::Bytes;
use futures_util::future::BoxFuture;
use jiff::Timestamp;

use crate::error::Result;

/// Where a disk keeps its files: PHP Laravel's filesystem drivers.
///
/// Laravel Omega's disks are on the local filesystem, or, with the `s3`
/// feature, in S3-compatible buckets. A package adds another kind by
/// implementing this trait and adding its disks in a provider's
/// [`disks`](crate::foundation::ServiceProvider::disks) hook:
///
/// ```
/// use std::path::Path;
///
/// use laravel::storage::{Entry, Filesystem, Metadata, Visibility};
/// use laravel::axum::body::Bytes;
///
/// struct ObjectStore { /* a client and a bucket */ }
///
/// impl Filesystem for ObjectStore {
///     async fn read(&self, path: &str) -> laravel::Result<Option<Bytes>> {
///         // GetObject, with `None` for `NoSuchKey`
///         # Ok(None)
///     }
///
///     async fn write(&self, path: &str, contents: Bytes) -> laravel::Result<()> {
///         // PutObject
///         # Ok(())
///     }
///
///     async fn metadata(&self, path: &str) -> laravel::Result<Option<Metadata>> {
///         // HeadObject, or ListObjectsV2 with the path as a prefix for a directory
///         # Ok(None)
///     }
///
///     async fn list(&self, directory: &str, recursive: bool) -> laravel::Result<Vec<Entry>> {
///         // ListObjectsV2, with a `/` delimiter unless recursive
///         # Ok(Vec::new())
///     }
///
///     async fn copy(&self, from: &str, to: &str) -> laravel::Result<()> {
///         // CopyObject
///         # Ok(())
///     }
///
///     async fn delete(&self, path: &str) -> laravel::Result<()> {
///         // DeleteObject
///         # Ok(())
///     }
///
///     async fn make_directory(&self, path: &str) -> laravel::Result<()> {
///         // Nothing: an object store's directories are prefixes
///         # Ok(())
///     }
///
///     async fn delete_directory(&self, path: &str) -> laravel::Result<()> {
///         // DeleteObjects, for every key with the prefix
///         # Ok(())
///     }
///
///     async fn visibility(&self, path: &str) -> laravel::Result<Visibility> {
///         // GetObjectAcl
///         # Ok(Visibility::Private)
///     }
///
///     async fn set_visibility(&self, path: &str, visibility: Visibility) -> laravel::Result<()> {
///         // PutObjectAcl
///         # Ok(())
///     }
///
///     fn url(&self, path: &str) -> Option<String> {
///         Some(format!("https://files.example.com/{path}"))
///     }
/// }
/// ```
///
/// Paths are relative to the disk's root, and already
/// [normalized](crate::storage::Disk#paths): `photos/me.jpg`, never
/// `/photos/./me.jpg` or `../me.jpg`, and `""` is the root. A missing
/// file is `None` where a method returns an `Option`, and an
/// [`Error::NotFound`](super::Error::NotFound) elsewhere. Writes create the
/// directories they need.
pub trait Filesystem: Send + Sync + 'static {
    /// A file's contents, or `None` when it doesn't exist.
    ///
    /// # Errors
    ///
    /// Fails when the file can't be read.
    fn read(&self, path: &str) -> impl Future<Output = Result<Option<Bytes>>> + Send;

    /// The start of a file, up to `length` bytes, or `None` when it doesn't
    /// exist, to recognize its format. Reads the whole file by default.
    ///
    /// # Errors
    ///
    /// Fails when the file can't be read.
    fn read_start(&self, path: &str, length: usize) -> impl Future<Output = Result<Option<Bytes>>> + Send {
        async move {
            let contents = self.read(path).await?;
            Ok(contents.map(|contents| contents.slice(..length.min(contents.len()))))
        }
    }

    /// Write a file, replacing it if it exists.
    ///
    /// # Errors
    ///
    /// Fails when the file can't be written.
    fn write(&self, path: &str, contents: Bytes) -> impl Future<Output = Result<()>> + Send;

    /// Write a file with the contents of a local one, such as an upload.
    /// Reads it into memory by default.
    ///
    /// # Errors
    ///
    /// Fails when the local file can't be read, or the file can't be written.
    fn write_file(&self, path: &str, source: &Path) -> impl Future<Output = Result<()>> + Send {
        async move {
            let contents = tokio::fs::read(source).await?;
            self.write(path, Bytes::from(contents)).await
        }
    }

    /// Whether there's a file or a directory at the path, with its size
    /// and when it was last modified.
    ///
    /// # Errors
    ///
    /// Fails when the path can't be checked.
    fn metadata(&self, path: &str) -> impl Future<Output = Result<Option<Metadata>>> + Send;

    /// The files and directories in a directory, and in its directories
    /// too when `recursive`. A missing directory has none.
    ///
    /// # Errors
    ///
    /// Fails when the directory can't be read.
    fn list(&self, directory: &str, recursive: bool) -> impl Future<Output = Result<Vec<Entry>>> + Send;

    /// Copy a file, replacing the destination if it exists.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::NotFound`](super::Error::NotFound) when there's
    /// no file to copy, or when it can't be copied.
    fn copy(&self, from: &str, to: &str) -> impl Future<Output = Result<()>> + Send;

    /// Move a file, replacing the destination if it exists. Copies, then
    /// deletes, by default.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::NotFound`](super::Error::NotFound) when there's
    /// no file to move, or when it can't be moved.
    fn rename(&self, from: &str, to: &str) -> impl Future<Output = Result<()>> + Send {
        async move {
            self.copy(from, to).await?;
            self.delete(from).await
        }
    }

    /// Delete a file. A missing file isn't an error.
    ///
    /// # Errors
    ///
    /// Fails when the file can't be deleted.
    fn delete(&self, path: &str) -> impl Future<Output = Result<()>> + Send;

    /// Make a directory, and the directories it's in. An existing
    /// directory isn't an error.
    ///
    /// # Errors
    ///
    /// Fails when the directory can't be made.
    fn make_directory(&self, path: &str) -> impl Future<Output = Result<()>> + Send;

    /// Delete a directory and everything in it. A missing directory isn't
    /// an error.
    ///
    /// # Errors
    ///
    /// Fails when the directory can't be deleted.
    fn delete_directory(&self, path: &str) -> impl Future<Output = Result<()>> + Send;

    /// Whether a file or directory is public or private.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::NotFound`](super::Error::NotFound) when there's
    /// nothing at the path, or when it can't be checked.
    fn visibility(&self, path: &str) -> impl Future<Output = Result<Visibility>> + Send;

    /// Make a file or directory public or private.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::NotFound`](super::Error::NotFound) when there's
    /// nothing at the path, or when it can't be changed.
    fn set_visibility(&self, path: &str, visibility: Visibility) -> impl Future<Output = Result<()>> + Send;

    /// The public URL of a file, for disks that have one.
    fn url(&self, path: &str) -> Option<String> {
        let _ = path;
        None
    }

    /// A URL that gives anyone who has it a file until it expires, for disks
    /// that can make one, such as S3's presigned URLs: `None` for others.
    ///
    /// # Errors
    ///
    /// Fails when the URL can't be made, such as for an expiration that has
    /// passed.
    fn temporary_url(&self, path: &str, expires_at: Timestamp) -> impl Future<Output = Result<Option<String>>> + Send {
        let _ = (path, expires_at);
        async { Ok(None) }
    }

    /// Where a file is on the local filesystem, for disks that keep files
    /// there, so they're served from disk rather than read into memory.
    fn local_path(&self, path: &str) -> Option<PathBuf> {
        let _ = path;
        None
    }
}

/// Whether anyone may see a file: PHP Laravel's `public` and `private`.
///
/// On the local filesystem, public files can be read by every user on the
/// server (`0644`, and `0755` for directories), and private ones only by
/// the application's (`0600` and `0700`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Visibility {
    /// Anyone may see it.
    Public,
    /// Only the application may.
    #[default]
    Private,
}

/// Whether something on a disk is a file or a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// A file.
    File,
    /// A directory.
    Directory,
}

/// What a disk knows about a file or a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Metadata {
    kind: Kind,
    size: u64,
    last_modified: Option<Timestamp>,
}

impl Metadata {
    /// A file, with its size in bytes and when it was last modified.
    pub fn file(size: u64, last_modified: Option<Timestamp>) -> Self {
        Self {
            kind: Kind::File,
            size,
            last_modified,
        }
    }

    /// A directory.
    pub fn directory(last_modified: Option<Timestamp>) -> Self {
        Self {
            kind: Kind::Directory,
            size: 0,
            last_modified,
        }
    }

    /// Whether it's a file or a directory.
    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// Whether it's a file.
    pub fn is_file(&self) -> bool {
        self.kind == Kind::File
    }

    /// Whether it's a directory.
    pub fn is_directory(&self) -> bool {
        self.kind == Kind::Directory
    }

    /// Its size in bytes: 0 for a directory.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// When it was last modified, if the disk knows.
    pub fn last_modified(&self) -> Option<Timestamp> {
        self.last_modified
    }
}

/// A file or directory in a [listing](Filesystem::list).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    path: String,
    kind: Kind,
}

impl Entry {
    /// A file, by its path from the disk's root.
    pub fn file(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            kind: Kind::File,
        }
    }

    /// A directory, by its path from the disk's root.
    pub fn directory(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            kind: Kind::Directory,
        }
    }

    /// Its path from the disk's root, such as `photos/me.jpg`.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Whether it's a file or a directory.
    pub fn kind(&self) -> Kind {
        self.kind
    }
}

/// A [`Filesystem`] whose futures are boxed, so disks with different
/// drivers can be kept together.
pub(crate) trait DynFilesystem: Send + Sync {
    fn read<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Option<Bytes>>>;
    fn read_start<'a>(&'a self, path: &'a str, length: usize) -> BoxFuture<'a, Result<Option<Bytes>>>;
    fn write<'a>(&'a self, path: &'a str, contents: Bytes) -> BoxFuture<'a, Result<()>>;
    fn write_file<'a>(&'a self, path: &'a str, source: &'a Path) -> BoxFuture<'a, Result<()>>;
    fn metadata<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Option<Metadata>>>;
    fn list<'a>(&'a self, directory: &'a str, recursive: bool) -> BoxFuture<'a, Result<Vec<Entry>>>;
    fn copy<'a>(&'a self, from: &'a str, to: &'a str) -> BoxFuture<'a, Result<()>>;
    fn rename<'a>(&'a self, from: &'a str, to: &'a str) -> BoxFuture<'a, Result<()>>;
    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<()>>;
    fn make_directory<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<()>>;
    fn delete_directory<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<()>>;
    fn visibility<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Visibility>>;
    fn set_visibility<'a>(&'a self, path: &'a str, visibility: Visibility) -> BoxFuture<'a, Result<()>>;
    fn url(&self, path: &str) -> Option<String>;
    fn temporary_url<'a>(&'a self, path: &'a str, expires_at: Timestamp) -> BoxFuture<'a, Result<Option<String>>>;
    fn local_path(&self, path: &str) -> Option<PathBuf>;
}

impl<F: Filesystem> DynFilesystem for F {
    fn read<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Option<Bytes>>> {
        Box::pin(Filesystem::read(self, path))
    }

    fn read_start<'a>(&'a self, path: &'a str, length: usize) -> BoxFuture<'a, Result<Option<Bytes>>> {
        Box::pin(Filesystem::read_start(self, path, length))
    }

    fn write<'a>(&'a self, path: &'a str, contents: Bytes) -> BoxFuture<'a, Result<()>> {
        Box::pin(Filesystem::write(self, path, contents))
    }

    fn write_file<'a>(&'a self, path: &'a str, source: &'a Path) -> BoxFuture<'a, Result<()>> {
        Box::pin(Filesystem::write_file(self, path, source))
    }

    fn metadata<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Option<Metadata>>> {
        Box::pin(Filesystem::metadata(self, path))
    }

    fn list<'a>(&'a self, directory: &'a str, recursive: bool) -> BoxFuture<'a, Result<Vec<Entry>>> {
        Box::pin(Filesystem::list(self, directory, recursive))
    }

    fn copy<'a>(&'a self, from: &'a str, to: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(Filesystem::copy(self, from, to))
    }

    fn rename<'a>(&'a self, from: &'a str, to: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(Filesystem::rename(self, from, to))
    }

    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(Filesystem::delete(self, path))
    }

    fn make_directory<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(Filesystem::make_directory(self, path))
    }

    fn delete_directory<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(Filesystem::delete_directory(self, path))
    }

    fn visibility<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Visibility>> {
        Box::pin(Filesystem::visibility(self, path))
    }

    fn set_visibility<'a>(&'a self, path: &'a str, visibility: Visibility) -> BoxFuture<'a, Result<()>> {
        Box::pin(Filesystem::set_visibility(self, path, visibility))
    }

    fn url(&self, path: &str) -> Option<String> {
        Filesystem::url(self, path)
    }

    fn temporary_url<'a>(&'a self, path: &'a str, expires_at: Timestamp) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(Filesystem::temporary_url(self, path, expires_at))
    }

    fn local_path(&self, path: &str) -> Option<PathBuf> {
        Filesystem::local_path(self, path)
    }
}
