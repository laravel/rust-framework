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
pub struct StorageManager {
    config: Filesystems,
    base_path: PathBuf,
    registry: Mutex<Registry>,
}

#[derive(Default)]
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
            return Err(Error::Invalid("Invalid disk name".into()));
        }
        if visiting.iter().any(|n| n == name) {
            return Err(Error::Invalid(format!("Read-through disk cycle at `{name}`")));
        }
        let config = self
            .config
            .disks
            .get(name)
            .ok_or_else(|| Error::Invalid(format!("Disk `{name}` is not defined")))?;
        visiting.push(name.into());
        let backend = match config {
            DiskConfig::ReadThrough(config) => Backend::ReadThrough {
                primary: self.resolve(&config.primary, disks, visiting)?,
                fallback: self.resolve(&config.fallback, disks, visiting)?,
                promote: config.promote,
                throw: config.throw_on_promotion_failure,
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

    pub(crate) fn owns_mount(&self, disk: &Disk, mount: &str) -> bool {
        let registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
        self.config.disks.iter().any(|(name, config)| {
            matches!(config, DiskConfig::Local(local) if local.mount.as_deref() == Some(mount))
                && registry
                    .disks
                    .get(name)
                    .is_some_and(|registered| Arc::ptr_eq(&registered.0, &disk.0))
        })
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
                promote: config.promote,
                throw: config.throw_on_promotion_failure,
            })));
        }
        self.build_backend(&config)
    }

    fn build_backend(&self, config: &DiskConfig) -> Result<Disk> {
        let backend = match config {
            DiskConfig::Local(config) => {
                if config.root.as_os_str().is_empty() {
                    return Err(Error::Invalid("Local disk root is empty".into()));
                }
                if let Some(mount) = &config.mount
                    && (!mount.starts_with('/')
                        || mount.contains(['?', '#', '\\'])
                        || mount.split('/').any(|p| matches!(p, "." | "..")))
                {
                    return Err(Error::Invalid("Local mount must be an absolute URL path".into()));
                }
                Backend::Local(Arc::new(local::Local::new(
                    self.base_path.join(&config.root),
                    config.clone(),
                )))
            }
            DiskConfig::S3(config) => {
                if config.bucket.is_empty() || config.region.is_empty() {
                    return Err(Error::Invalid("S3 bucket and region are required".into()));
                }
                for url in [&config.endpoint, &config.public_url].into_iter().flatten() {
                    let url = url::Url::parse(url).map_err(|e| Error::Invalid(e.to_string()))?;
                    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
                        return Err(Error::Invalid("S3 URLs must be HTTP(S)".into()));
                    }
                }
                #[cfg(feature = "s3")]
                {
                    Backend::S3(s3::S3::new(config.clone()))
                }
                #[cfg(not(feature = "s3"))]
                {
                    return Err(Error::Unsupported("Enable the `s3` feature to use S3 disks".into()));
                }
            }
            DiskConfig::ReadThrough(_) => unreachable!(),
        };
        Ok(Disk(Arc::new(backend)))
    }

    /// Replace an unresolved disk with an isolated temporary local disk.
    ///
    /// Install fakes before resolving any disks; existing disk handles are never silently replaced.
    /// # Errors
    /// Returns an error after resolution has started, for unknown names, or if a temp directory cannot be made.
    pub fn fake(&self, name: &str) -> Result<FakeDisk> {
        let mut registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
        if registry.resolved {
            return Err(Error::Invalid("Install storage fakes before resolving disks".into()));
        }
        if !self.config.disks.contains_key(name) {
            return Err(Error::Invalid(format!("Disk `{name}` is not defined")));
        }
        let directory = Arc::new(tempfile::tempdir()?);
        let mut config = match self.config.disks.get(name) {
            Some(DiskConfig::Local(config)) => config.clone(),
            _ => crate::config::filesystems::LocalDisk::new(directory.path()),
        };
        config.root = directory.path().into();
        let mut local = local::Local::new(directory.path().into(), config);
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
        pub async fn $name($($arg: $ty),*) -> Result<$output> {
            default_disk()?.$name($($arg),*).await
        }
    )* };
}

default_disk_operation! {
    /// Write bytes on the default disk.
    fn put(path: &str, contents: impl Into<bytes::Bytes>) -> ();
    /// Read bytes from the default disk with the default buffered-read limit.
    fn get(path: &str) -> bytes::Bytes;
    /// Read bytes from the default disk with an explicit limit.
    fn get_with_limit(path: &str, limit: u64) -> bytes::Bytes;
    /// Open a stream on the default disk.
    fn read_stream(path: &str) -> ReadFile;
    /// Write a stream on the default disk.
    fn write_stream(path: &str, stream: ByteStream) -> ();
    /// Check whether a file exists on the default disk.
    fn exists(path: &str) -> bool;
    /// Check whether a file is missing on the default disk.
    fn missing(path: &str) -> bool;
    /// Delete a file from the default disk.
    fn delete(path: &str) -> ();
    /// Read metadata on the default disk.
    fn metadata(path: &str) -> Metadata;
    /// Read a file's size on the default disk.
    fn size(path: &str) -> u64;
    /// Read a file's modification time on the default disk.
    fn last_modified(path: &str) -> Option<std::time::SystemTime>;
    /// Read a file's MIME type on the default disk.
    fn mime_type(path: &str) -> Option<String>;
    /// Copy a file on the default disk.
    fn copy(path: &str, destination: &str) -> ();
    /// Move a file on the default disk.
    fn move_to(path: &str, destination: &str) -> ();
    /// Create a directory on the default disk.
    fn make_directory(path: &str) -> ();
    /// Delete a directory on the default disk.
    fn delete_directory(path: &str) -> ();
    /// Persist an upload on the default disk.
    fn put_file(directory: &str, file: &crate::http::UploadedFile) -> String;
    /// Persist an upload with an explicit filename on the default disk.
    fn put_file_as(directory: &str, file: &crate::http::UploadedFile, name: &str) -> String;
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
