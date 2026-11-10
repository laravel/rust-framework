//! Keep the files your application stores, such as uploads and generated reports, on your server
//! or in S3-compatible storage.
//!
//! Files live on named disks from `config.filesystems`. The functions in this module use the
//! default disk, which `FILESYSTEM_DISK` names, and [`disk`] picks another disk by name. A [`Disk`]
//! reads and writes files, streams them to other disks, and serves them as
//! [downloads](Disk::download) or through [URLs](Disk::url). The
//! [file storage guide](https://github.com/laravel/rust-framework/blob/main/docs/filesystem.md)
//! covers configuration, uploads, and testing.
//!
//! ```no_run
//! # async fn example() -> laravel::Result<()> {
//! use laravel::storage;
//!
//! let invoices = storage::disk("local")?;
//! invoices.put("invoices/paid.txt", "Paid").await?;
//! assert_eq!(invoices.get("invoices/paid.txt").await?, "Paid");
//! # Ok(()) }
//! ```
//!
//! Paths are relative to a disk's root. Absolute paths, `..` segments, and backslashes fail with
//! [`InvalidPath`], and local operations can't follow symbolic links outside the root. The
//! `.laravel-storage-` file name prefix is reserved for the temporary files that writes use.
//!
//! A local write replaces its file only after every byte is written. On Unix, it creates files
//! with mode `0644` on public disks and `0600` on others. Once a local operation starts,
//! cancelling its caller doesn't stop it, so a directory deletion can finish after the caller
//! stops waiting. S3 writes upload large files in 8 MiB parts, at most 10,000 of them, which
//! limits a streamed upload to about 78 GiB. A failed upload is aborted, but a crashed process can
//! leave an unfinished upload in the bucket, which a bucket lifecycle rule can remove.
//!
//! Moving a file within a local disk renames it and keeps its metadata. Other transfers copy the
//! bytes and may not keep all of it. A disk from [`build`] isn't mounted, so it can't generate
//! file URLs, but a handler can return its [download responses](Disk::download).
//!
//! # Read-through disks
//!
//! A [read-through disk](crate::config::filesystems::ReadThroughDisk) reads from its primary disk,
//! then from its fallback when the primary has no file. If the primary has the file but can't
//! read it, the read fails rather than trying the fallback. Other operations go here:
//!
//! | Operation | Disk |
//! | --- | --- |
//! | Write | Primary |
//! | List or create a directory | Primary only |
//! | Existence or metadata | Primary, then fallback, without copying |
//! | Public or temporary download URL | Primary if the file exists there, otherwise fallback, without copying |
//! | Temporary upload URL | Primary |
//! | Delete a file or directory | Fallback first, then primary |
//!
//! If an operation fails after changing one disk, the change stays. `copy` writes to the primary
//! without promoting the original path. `move_to` moves the primary's file if it has one,
//! otherwise copies the fallback's file to the new path on the primary and deletes the original
//! from the fallback. Transfers to another disk read through the source, promotion included. A
//! range request reads and discards the bytes before the range, and with promotion, copies the
//! whole file to the primary.
//!
//! # URLs and responses
//!
//! A temporary download URL can't upload a file, and an upload URL can't download one. Local
//! uploads through a temporary URL stream to disk under the global
//! [`LimitUploads`](crate::http::middleware::LimitUploads) limit, whatever their content type,
//! and replace the destination only after the write succeeds. An S3 temporary URL sends the
//! browser to the S3 endpoint, which the browser must be able to reach. Changing its hostname,
//! such as to a CDN's, breaks its signature.
//!
//! [`download`](Disk::download) and [`response`](Disk::response) support `HEAD` requests and a
//! single byte range. On S3, a request whose object changes between the size check and the read
//! fails rather than sending bytes with wrong range headers.
//!
//! A [fake](fake()) disk without a mount, such as a faked S3 disk, still generates URLs: `url`
//! returns an application URL under the disk's name, such as `https://example.com/s3/avatar.png`,
//! and temporary URLs add `expires` and `operation` parameters without a signature. The
//! application doesn't serve them.

mod disk;
mod error;
mod local;
#[cfg(feature = "s3")]
mod s3;
mod testing;
pub(crate) mod web;

use self::disk::{Backend, Store};
pub use self::disk::{ByteStream, Contents, Disk, EntryStream, Metadata, ReadFile, Transfer};
pub use self::error::{InvalidPath, NotFound, TooLarge};
use self::local::{Fake, Local};
pub use self::testing::{FakeDisk, fake};
pub use self::web::{FileResponse, SignedRequest};
use crate::{
    Result,
    config::filesystems::{DiskConfig, Filesystems},
    container::Inject,
};
/// The contents of a file, as [`get`] and [`Disk::get`] return them: a cheaply cloned,
/// reference-counted byte buffer that derefs to `[u8]`.
pub use bytes::Bytes;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

/// The application's disks, by name. Looking a disk up checks its configuration but opens no
/// connection.
///
/// Resolve it with [`manager`] or inject it with `Inject<StorageManager>`.
#[derive(Debug)]
pub struct StorageManager {
    config: Filesystems,
    base_path: PathBuf,
    registry: Mutex<Registry>,
}

#[derive(Debug, Default)]
struct Registry {
    disks: BTreeMap<String, Disk>,
    resolved: bool,
}

impl StorageManager {
    /// Creates a manager for the disks in `config`. A local disk's relative root resolves against
    /// `base_path`.
    pub fn new(config: &Filesystems, base_path: &Path) -> Self {
        Self {
            config: config.clone(),
            base_path: base_path.into(),
            registry: Mutex::new(Registry::default()),
        }
    }

    /// A disk by name. The first lookup creates the disk, and later lookups share it. Neither
    /// connects to S3 nor touches the disk's root directory.
    ///
    /// # Errors
    ///
    /// Fails when no disk has the name, when its configuration is invalid, such as an S3 disk
    /// without a bucket or without the `s3` feature, or when a read-through disk reads through
    /// itself.
    pub fn disk(&self, name: &str) -> Result<Disk> {
        let mut registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
        registry.resolved = true;
        self.resolve(name, &mut registry.disks, &mut Vec::new())
    }

    fn resolve(&self, name: &str, disks: &mut BTreeMap<String, Disk>, visiting: &mut Vec<String>) -> Result<Disk> {
        if let Some(disk) = disks.get(name) {
            return Ok(disk.clone());
        }
        if visiting.iter().any(|n| n == name) {
            return Err(error::config(format!(
                "read-through disk `{name}` reads through itself"
            )));
        }
        let config = self.config.disks.get(name).ok_or_else(|| error::unknown_disk(name))?;

        visiting.push(name.into());
        let disk = self.open(config, |name| self.resolve(name, disks, visiting))?;
        visiting.pop();

        disks.insert(name.into(), disk.clone());
        Ok(disk)
    }

    /// The default disk, named by `config.filesystems.default`.
    ///
    /// # Errors
    ///
    /// Fails as [`disk`](Self::disk) does.
    pub fn default_disk(&self) -> Result<Disk> {
        self.disk(&self.config.default)
    }

    pub(crate) fn owns_mount(&self, store: &Store, path: &str) -> bool {
        let Some((name, _)) = web::mounted_disk(&self.config, path) else {
            return false;
        };
        let registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
        registry
            .disks
            .get(name)
            .is_some_and(|registered| {
                matches!((&*registered.0, store), (Backend::Store(Store::Local(a)), Store::Local(b)) if Arc::ptr_eq(a, b))
            })
    }

    /// Creates a disk from `config` without naming it. A read-through configuration's primary and
    /// fallback name defined disks. The new disk has no mount, so a local one can't generate URLs.
    ///
    /// # Errors
    ///
    /// Fails when the configuration is invalid, or names a disk that isn't defined.
    pub fn build(&self, config: impl Into<DiskConfig>) -> Result<Disk> {
        self.open(&config.into(), |name| self.disk(name))
    }

    fn open(&self, config: &DiskConfig, mut named: impl FnMut(&str) -> Result<Disk>) -> Result<Disk> {
        let backend = match config {
            DiskConfig::Local(config) => {
                if config.root.as_os_str().is_empty() {
                    return Err(error::config("the local disk's root is empty"));
                }
                Backend::Store(Store::Local(Arc::new(Local::new(
                    self.base_path.join(&config.root),
                    config,
                ))))
            }
            DiskConfig::S3(config) => {
                if config.bucket.is_empty() || config.region.is_empty() {
                    return Err(error::config("S3 disks need a bucket and a region"));
                }
                for url in [&config.endpoint, &config.public_url].into_iter().flatten() {
                    let parsed = url::Url::parse(url)
                        .map_err(|parse| error::config(format!("the S3 URL `{url}` isn't valid: {parse}")))?;
                    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
                        return Err(error::config(format!("the S3 URL `{url}` isn't an HTTP or HTTPS URL")));
                    }
                }
                #[cfg(feature = "s3")]
                {
                    Backend::Store(Store::S3(s3::S3::new(config.clone())))
                }
                #[cfg(not(feature = "s3"))]
                {
                    return Err(error::unsupported("enable the `s3` feature to use S3 disks"));
                }
            }
            DiskConfig::ReadThrough(config) => Backend::ReadThrough {
                primary: named(&config.primary)?,
                fallback: named(&config.fallback)?,
                promotion: config.promotion,
            },
        };
        Ok(Disk(Arc::new(backend)))
    }

    /// Replaces a disk with an empty local disk in a temporary directory, for tests. The directory
    /// is deleted once the last handle to the fake is dropped.
    ///
    /// Install fakes before the application resolves any disk, since handles to the real disk
    /// aren't replaced. A fake of a local disk keeps its mount and visibility. A fake of a disk
    /// without a mount, such as an S3 disk, generates unsigned application URLs under the disk's
    /// name.
    ///
    /// # Errors
    ///
    /// Fails when any disk has been resolved, when no disk has the name, or when the temporary
    /// directory can't be created.
    pub fn fake(&self, name: &str) -> Result<FakeDisk> {
        let mut registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
        if registry.resolved {
            return Err(error::unsupported("install storage fakes before resolving disks"));
        }
        let config = match self.config.disks.get(name) {
            Some(DiskConfig::Local(config)) => Some(config),
            Some(_) => None,
            None => return Err(error::unknown_disk(name)),
        };
        let local = Local::fake(Fake::new(name)?, config);
        let disk = Disk(Arc::new(Backend::Store(Store::Local(Arc::new(local)))));
        registry.disks.insert(name.into(), disk.clone());
        Ok(FakeDisk(disk))
    }
}

/// Resolve the application's storage manager from its context.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn manager() -> Inject<StorageManager> {
    crate::container::built("laravel::storage::manager()")
}

/// A disk by name, from the application context. See [`StorageManager::disk`].
///
/// # Errors
///
/// Fails when no disk has the name, or its configuration is invalid.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn disk(name: &str) -> Result<Disk> {
    manager().disk(name)
}

/// The default disk, from the application context. See [`StorageManager::default_disk`].
///
/// # Errors
///
/// Fails when the default disk isn't defined, or its configuration is invalid.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn default_disk() -> Result<Disk> {
    manager().default_disk()
}

/// Creates a disk from `config` without naming it. See [`StorageManager::build`].
///
/// # Errors
///
/// Fails when the configuration is invalid, or names a disk that isn't defined.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn build(config: impl Into<DiskConfig>) -> Result<Disk> {
    manager().build(config)
}

macro_rules! default_disk_operation {
    ($( $(#[$meta:meta])* fn $name:ident($($arg:ident: $ty:ty),*) -> $output:ty; )*) => { $(
        $(#[$meta])*
        ///
        /// # Errors
        ///
        /// Fails when the default disk can't be resolved, and otherwise as the [`Disk`] method of
        /// the same name does.
        ///
        /// # Panics
        ///
        /// Panics outside an application context.
        pub async fn $name($($arg: $ty),*) -> $output {
            default_disk()?.$name($($arg),*).await
        }
    )* };
}

default_disk_operation! {
    /// Write `contents` to `path` on the default disk, replacing any file there. See [`Disk::put`].
    fn put(path: &str, contents: impl Contents) -> Result<()>;
    /// Read a file of up to 8 MiB from the default disk. See [`Disk::get`].
    fn get(path: &str) -> Result<bytes::Bytes>;
    /// Read a file of up to `limit` bytes from the default disk. See [`Disk::get_with_limit`].
    fn get_with_limit(path: &str, limit: u64) -> Result<bytes::Bytes>;
    /// Open a file on the default disk for streaming. See [`Disk::read_stream`].
    fn read_stream(path: &str) -> Result<ReadFile>;
    /// Write a stream to `path` on the default disk. See [`Disk::write_stream`].
    fn write_stream(path: &str, stream: ByteStream) -> Result<()>;
    /// Whether a file exists on the default disk. See [`Disk::exists`].
    fn exists(path: &str) -> Result<bool>;
    /// Whether a file is missing from the default disk. See [`Disk::missing`].
    fn missing(path: &str) -> Result<bool>;
    /// Delete a file from the default disk. See [`Disk::delete`].
    fn delete(path: &str) -> Result<()>;
    /// A file's size, MIME type, and modification time on the default disk. See [`Disk::metadata`].
    fn metadata(path: &str) -> Result<Metadata>;
    /// A file's size in bytes on the default disk. See [`Disk::size`].
    fn size(path: &str) -> Result<u64>;
    /// When a file on the default disk was last modified. See [`Disk::last_modified`].
    fn last_modified(path: &str) -> Result<Option<std::time::SystemTime>>;
    /// A file's MIME type on the default disk. See [`Disk::mime_type`].
    fn mime_type(path: &str) -> Result<Option<String>>;
    /// Copy a file to `destination` on the default disk. See [`Disk::copy`].
    fn copy(path: &str, destination: &str) -> Result<()>;
    /// Move a file to `destination` on the default disk. See [`Disk::move_to`].
    fn move_to(path: &str, destination: &str) -> Result<()>;
    /// Create a directory on the default disk. See [`Disk::make_directory`].
    fn make_directory(path: &str) -> Result<()>;
    /// Whether a directory exists on the default disk. See [`Disk::directory_exists`].
    fn directory_exists(path: &str) -> Result<bool>;
    /// Delete a directory and everything in it from the default disk. See [`Disk::delete_directory`].
    fn delete_directory(path: &str) -> Result<()>;
    /// Store an upload in `directory` on the default disk under a random name, and return its path.
    /// See [`Disk::put_file`].
    fn put_file(directory: &str, file: &crate::http::UploadedFile) -> Result<String>;
    /// Store an upload as `directory/name` on the default disk, and return its path. See
    /// [`Disk::put_file_as`].
    fn put_file_as(directory: &str, file: &crate::http::UploadedFile, name: &str) -> Result<String>;
    /// A public URL for a file on the default disk. See [`Disk::url`].
    fn url(path: &str) -> Result<String>;
    /// A URL that downloads a file from the default disk until `expiration`. See [`Disk::temporary_url`].
    fn temporary_url(path: &str, expiration: impl Into<crate::time::Moment>) -> Result<String>;
    /// A signed request that uploads a file to the default disk until `expiration`. See
    /// [`Disk::temporary_upload_url`].
    fn temporary_upload_url(path: &str, expiration: impl Into<crate::time::Moment>) -> Result<SignedRequest>;
}

macro_rules! default_disk_listing {
    ($( $(#[$meta:meta])* fn $name:ident; )*) => { $(
        $(#[$meta])*
        ///
        /// # Errors
        ///
        /// Fails when the default disk can't be resolved. The stream yields path and listing errors
        /// as items.
        ///
        /// # Panics
        ///
        /// Panics outside an application context.
        pub fn $name(path: &str) -> Result<EntryStream> {
            Ok(default_disk()?.$name(path))
        }
    )* };
}

default_disk_listing! {
    /// The files directly in a directory on the default disk. See [`Disk::files`].
    fn files;
    /// The files in a directory and its subdirectories on the default disk. See [`Disk::all_files`].
    fn all_files;
    /// The directories directly in a directory on the default disk. See [`Disk::directories`].
    fn directories;
    /// The directories in a directory and its subdirectories on the default disk. See
    /// [`Disk::all_directories`].
    fn all_directories;
}

/// A response that sends a file on the default disk as a download. See [`Disk::download`].
///
/// # Errors
///
/// Fails when the default disk can't be resolved, or the path is invalid.
///
/// # Panics
///
/// Panics outside an application context.
pub fn download(path: &str) -> Result<FileResponse> {
    default_disk()?.download(path)
}

/// A response that shows a file on the default disk in the browser. See [`Disk::response`].
///
/// # Errors
///
/// Fails when the default disk can't be resolved, or the path is invalid.
///
/// # Panics
///
/// Panics outside an application context.
pub fn response(path: &str) -> Result<FileResponse> {
    default_disk()?.response(path)
}

/// Read a JSON file of up to 8 MiB on the default disk as a `T`. See [`Disk::json`].
///
/// # Errors
///
/// Fails when the default disk can't be resolved, when the file can't be read, or when it isn't
/// JSON that matches `T`.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn json<T: serde::de::DeserializeOwned>(path: &str) -> Result<T> {
    default_disk()?.json(path).await
}
