//! Named local and S3 storage, streaming transfers, and read-through disks.
//!
//! ```no_run
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! use laravel::storage;
//!
//! let invoices = storage::disk("local")?;
//! invoices.put("invoices/paid.txt", "Paid").await?;
//! assert_eq!(invoices.get("invoices/paid.txt").await?, "Paid");
//! # Ok(()) }
//! ```

mod disk;
mod error;
mod local;
#[cfg(feature = "s3")]
mod s3;
mod testing;
pub(crate) mod web;

use self::disk::Backend;
pub use self::disk::{ByteStream, Disk, EntryStream, Metadata, ReadFile, Transfer};
pub use self::error::{Error, Result};
pub use self::testing::{FakeDisk, fake};
pub use self::web::{FileResponse, SignedRequest};
use crate::{
    config::filesystems::{DiskConfig, Filesystems},
    container::Inject,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

/// Application-scoped disk registry. Lookup validates configuration but opens no connections.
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
    /// Create a registry. Relative local roots resolve against `base_path`.
    pub fn new(config: &Filesystems, base_path: &Path) -> Self {
        Self {
            config: config.clone(),
            base_path: base_path.into(),
            registry: Mutex::new(Registry::default()),
        }
    }

    /// Resolve a named disk, without connecting or touching its root directory.
    ///
    /// # Errors
    /// Returns unknown names, invalid configuration, or cyclic read-through definitions.
    pub fn disk(&self, name: &str) -> Result<Disk> {
        let mut registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
        registry.resolved = true;
        self.resolve(name, &mut registry.disks, &mut Vec::new())
    }

    fn resolve(&self, name: &str, disks: &mut BTreeMap<String, Disk>, visiting: &mut Vec<String>) -> Result<Disk> {
        if let Some(disk) = disks.get(name) {
            return Ok(disk.clone());
        }
        if name.is_empty() || name.chars().any(char::is_control) {
            return Err(Error::UnknownDisk(name.to_owned()));
        }
        if visiting.iter().any(|n| n == name) {
            return Err(Error::config(format!(
                "read-through disk `{name}` reads through itself"
            )));
        }
        let config = self
            .config
            .disks
            .get(name)
            .ok_or_else(|| Error::UnknownDisk(name.to_owned()))?;
        visiting.push(name.into());
        let backend = match config {
            DiskConfig::ReadThrough(config) => Backend::ReadThrough {
                primary: self.resolve(&config.primary, disks, visiting)?,
                fallback: self.resolve(&config.fallback, disks, visiting)?,
                promotion: config.promotion,
            },
            _ => {
                let disk = self.build_backend(config)?;
                disks.insert(name.into(), disk.clone());
                visiting.pop();
                return Ok(disk);
            }
        };
        visiting.pop();
        let disk = Disk(Arc::new(backend));
        disks.insert(name.into(), disk.clone());
        Ok(disk)
    }

    /// Resolve the configured default disk.
    ///
    /// # Errors
    /// Returns the same configuration errors as `disk`.
    pub fn default_disk(&self) -> Result<Disk> {
        self.disk(&self.config.default)
    }

    pub(crate) fn owns_mount(&self, disk: &Disk, path: &str) -> bool {
        let Some((name, _)) = web::mounted_disk(&self.config, path) else {
            return false;
        };
        let registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
        registry
            .disks
            .get(name)
            .is_some_and(|registered| Arc::ptr_eq(&registered.0, &disk.0))
    }

    /// Build an on-demand disk without registering a name.
    ///
    /// # Errors
    /// Returns invalid configuration or missing referenced disks.
    pub fn build(&self, config: impl Into<DiskConfig>) -> Result<Disk> {
        let config = config.into();
        if let DiskConfig::ReadThrough(config) = &config {
            return Ok(Disk(Arc::new(Backend::ReadThrough {
                primary: self.disk(&config.primary)?,
                fallback: self.disk(&config.fallback)?,
                promotion: config.promotion,
            })));
        }
        self.build_backend(&config)
    }

    fn build_backend(&self, config: &DiskConfig) -> Result<Disk> {
        let backend = match config {
            DiskConfig::Local(config) => {
                if config.root.as_os_str().is_empty() {
                    return Err(Error::config("the local disk's root is empty"));
                }
                if let Some(mount) = &config.mount
                    && (!mount.starts_with('/')
                        || mount.contains(['?', '#', '\\'])
                        || mount.split('/').any(|p| matches!(p, "." | "..")))
                {
                    return Err(Error::config(format!(
                        "the local mount `{mount}` isn't an absolute URL path"
                    )));
                }
                Backend::Local(Arc::new(local::Local::new(
                    self.base_path.join(&config.root),
                    config.clone(),
                )))
            }
            DiskConfig::S3(config) => {
                if config.bucket.is_empty() || config.region.is_empty() {
                    return Err(Error::config("S3 disks need a bucket and a region"));
                }
                for url in [&config.endpoint, &config.public_url].into_iter().flatten() {
                    let parsed = url::Url::parse(url).map_err(|error| Error::Config {
                        reason: format!("the S3 URL `{url}` isn't valid"),
                        source: Some(Box::new(error)),
                    })?;
                    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
                        return Err(Error::config(format!("the S3 URL `{url}` isn't an HTTP or HTTPS URL")));
                    }
                }
                #[cfg(feature = "s3")]
                {
                    Backend::S3(s3::S3::new(config.clone()))
                }
                #[cfg(not(feature = "s3"))]
                {
                    return Err(Error::Unsupported("enable the `s3` feature to use S3 disks".into()));
                }
            }
            DiskConfig::ReadThrough(_) => unreachable!(),
        };
        Ok(Disk(Arc::new(backend)))
    }

    /// Replace an unresolved disk with an isolated temporary local disk.
    ///
    /// Install fakes before resolving any disks; existing disk handles are never silently replaced.
    /// A fake of a disk without a mount generates unsigned application URLs under the disk's name.
    /// # Errors
    /// Returns an error after resolution has started, for unknown names, or if a temp directory cannot be made.
    pub fn fake(&self, name: &str) -> Result<FakeDisk> {
        let mut registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
        if registry.resolved {
            return Err(Error::Unsupported(
                "install storage fakes before resolving disks".into(),
            ));
        }
        if !self.config.disks.contains_key(name) {
            return Err(Error::UnknownDisk(name.to_owned()));
        }
        let directory = Arc::new(tempfile::tempdir()?);
        let mut config = match self.config.disks.get(name) {
            Some(DiskConfig::Local(config)) => config.clone(),
            _ => crate::config::filesystems::LocalDisk::new(directory.path()),
        };
        config.root = directory.path().into();
        let mut local = local::Local::new(directory.path().into(), config);
        local.fake = Some(name.into());
        local._lifetime = Some(directory);
        let disk = Disk(Arc::new(Backend::Local(Arc::new(local))));
        registry.disks.insert(name.into(), disk.clone());
        Ok(FakeDisk(disk))
    }
}

/// Resolve the application's storage manager.
///
/// # Panics
/// Panics outside an application context.
#[track_caller]
pub fn manager() -> Inject<StorageManager> {
    crate::container::built("laravel::storage::manager()")
}

/// Resolve a named disk.
///
/// # Errors
/// Returns invalid disk configuration.
/// # Panics
/// Panics outside an application context.
#[track_caller]
pub fn disk(name: &str) -> Result<Disk> {
    manager().disk(name)
}

/// Resolve the default disk.
///
/// # Errors
/// Returns invalid disk configuration.
/// # Panics
/// Panics outside an application context.
#[track_caller]
pub fn default_disk() -> Result<Disk> {
    manager().default_disk()
}

/// Build an unregistered disk using the application's base path and registry.
///
/// # Errors
/// Returns invalid disk configuration.
/// # Panics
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
        /// Returns disk configuration or operation errors.
        /// # Panics
        /// Panics outside an application context.
        pub async fn $name($($arg: $ty),*) -> $output {
            default_disk()?.$name($($arg),*).await
        }
    )* };
}

default_disk_operation! {
    /// Write bytes on the default disk.
    fn put(path: &str, contents: impl Into<bytes::Bytes>) -> Result<()>;
    /// Read bytes from the default disk with the default buffered-read limit.
    fn get(path: &str) -> Result<bytes::Bytes>;
    /// Read bytes from the default disk with an explicit limit.
    fn get_with_limit(path: &str, limit: u64) -> Result<bytes::Bytes>;
    /// Open a stream on the default disk.
    fn read_stream(path: &str) -> Result<ReadFile>;
    /// Write a stream on the default disk.
    fn write_stream(path: &str, stream: ByteStream) -> Result<()>;
    /// Check whether a file exists on the default disk.
    fn exists(path: &str) -> Result<bool>;
    /// Check whether a file is missing on the default disk.
    fn missing(path: &str) -> Result<bool>;
    /// Delete a file from the default disk.
    fn delete(path: &str) -> Result<()>;
    /// Read metadata on the default disk.
    fn metadata(path: &str) -> Result<Metadata>;
    /// Read a file's size on the default disk.
    fn size(path: &str) -> Result<u64>;
    /// Read a file's modification time on the default disk.
    fn last_modified(path: &str) -> Result<Option<std::time::SystemTime>>;
    /// Read a file's MIME type on the default disk.
    fn mime_type(path: &str) -> Result<Option<String>>;
    /// Copy a file on the default disk.
    fn copy(path: &str, destination: &str) -> Result<()>;
    /// Move a file on the default disk.
    fn move_to(path: &str, destination: &str) -> Result<()>;
    /// Create a directory on the default disk.
    fn make_directory(path: &str) -> Result<()>;
    /// Check whether a directory exists on the default disk.
    fn directory_exists(path: &str) -> Result<bool>;
    /// Delete a directory on the default disk.
    fn delete_directory(path: &str) -> Result<()>;
    /// Persist an upload on the default disk.
    fn put_file(directory: &str, file: &crate::http::UploadedFile) -> Result<String>;
    /// Persist an upload with an explicit filename on the default disk.
    fn put_file_as(directory: &str, file: &crate::http::UploadedFile, name: &str) -> Result<String>;
    /// Generate a public URL on the default disk. The disk must support public URLs.
    fn url(path: &str) -> crate::Result<String>;
    /// Generate a temporary download URL on the default disk.
    fn temporary_url(path: &str, expiration: impl crate::url::Expiration) -> crate::Result<String>;
    /// Generate a temporary upload URL with its required method and headers on the default disk.
    fn temporary_upload_url(path: &str, expiration: impl crate::url::Expiration) -> crate::Result<SignedRequest>;
    /// Send a default-disk file as a download. Read errors are handled by the HTTP response boundary.
    fn download(path: &str) -> crate::Result<FileResponse>;
    /// Send a default-disk file inline. Read errors are handled by the HTTP response boundary.
    fn response(path: &str) -> crate::Result<FileResponse>;
}

macro_rules! default_disk_listing {
    ($( $(#[$meta:meta])* fn $name:ident; )*) => { $(
        $(#[$meta])*
        ///
        /// # Errors
        /// Returns disk configuration errors. The returned stream reports path and listing errors.
        /// # Panics
        /// Panics outside an application context.
        pub fn $name(path: &str) -> Result<EntryStream> {
            Ok(default_disk()?.$name(path))
        }
    )* };
}

default_disk_listing! {
    /// List immediate files on the default disk.
    fn files;
    /// List files recursively on the default disk.
    fn all_files;
    /// List immediate directories on the default disk.
    fn directories;
    /// List directories recursively on the default disk.
    fn all_directories;
}

/// Decode a JSON file on the default disk.
///
/// # Errors
/// Returns disk configuration, read, or JSON errors.
/// # Panics
/// Panics outside an application context.
pub async fn json<T: serde::de::DeserializeOwned>(path: &str) -> Result<T> {
    default_disk()?.json(path).await
}
