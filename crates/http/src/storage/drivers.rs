use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::ops::Range;
use std::sync::Arc;
use std::time::SystemTime;

use futures_util::future::BoxFuture;
use futures_util::{StreamExt, stream};

use super::disk::{ByteStream, EntryStream, Metadata, ReadFile};
use super::{SignedRequest, error};
use crate::Result;
use crate::config::DriverSettings;
use crate::config::filesystems::{CustomDisk, DiskConfig};
use crate::container::{Bindings, Container, LazyDriver};

/// A storage backend that keeps files by path. Every custom disk uses one.
///
/// The framework provides local, S3, and Laravel Cloud disks, and [`MemoryDisk`](super::MemoryDisk)
/// for tests. To add another, such as WebDAV or an [OpenDAL](https://opendal.apache.org) service,
/// implement this trait and register a named factory with [`Drivers::extend`]. The
/// [`Disk`](super::Disk) API does the rest: it validates and normalizes every path, streams
/// uploads and downloads, resolves read-through disks, serves ranges, and copies files between
/// disks.
///
/// Paths arrive relative to the disk's root, with no leading or trailing slash, no `.` or `..`
/// segments, and no empty segments, except that listing accepts an empty path for the root.
///
/// ```
/// use laravel::storage::{ByteStream, DiskDriver, EntryStream, Metadata, NotFound, ReadFile};
///
/// struct WebDavDisk { /* a client */ }
///
/// impl DiskDriver for WebDavDisk {
///     async fn read_range(&self, path: &str, range: Option<std::ops::Range<u64>>) -> laravel::Result<ReadFile> {
///         // GET the file, sending a `Range` header for `range`...
///         # Err(NotFound::new(path).into())
///     }
///
///     async fn write(&self, path: &str, contents: ByteStream) -> laravel::Result<()> {
///         // PUT the stream, creating parent collections...
///         # Ok(())
///     }
///
///     async fn metadata(&self, path: &str) -> laravel::Result<Metadata> {
///         // PROPFIND the file, failing with `NotFound` when it's missing...
///         # Err(NotFound::new(path).into())
///     }
///
///     async fn delete(&self, path: &str) -> laravel::Result<()> {
///         // DELETE the file, succeeding when it's already missing...
///         # Ok(())
///     }
///
///     async fn make_directory(&self, path: &str) -> laravel::Result<()> {
///         // MKCOL the directory and its parents...
///         # Ok(())
///     }
///
///     async fn directory_exists(&self, path: &str) -> laravel::Result<bool> {
///         // PROPFIND the directory...
///         # Ok(false)
///     }
///
///     async fn delete_directory(&self, path: &str) -> laravel::Result<()> {
///         // DELETE the directory and everything in it...
///         # Ok(())
///     }
///
///     fn list(&self, path: &str, recursive: bool, directories: bool) -> EntryStream {
///         // Stream the entries' paths, relative to the disk's root...
///         # Box::pin(futures_util::stream::empty())
///     }
/// }
/// ```
///
/// A missing file fails with [`NotFound`](super::NotFound), which `Disk::exists` and read-through
/// disks rely on. Listing a directory that doesn't exist yields nothing. Deleting something that
/// doesn't exist succeeds.
///
/// The remaining methods are optional. By default, a copy or a move streams the bytes through
/// the framework, and the disk has no URLs.
pub trait DiskDriver: Send + Sync + 'static {
    /// Opens a file for reading. With a `range`, the stream starts at the range's first byte and
    /// may stop at its end, and the metadata still describes the whole file. The range lies
    /// within the file.
    ///
    /// # Errors
    ///
    /// Fails with [`NotFound`](super::NotFound) when the file doesn't exist, or when the disk
    /// can't be read.
    fn read_range(&self, path: &str, range: Option<Range<u64>>) -> impl Future<Output = Result<ReadFile>> + Send;

    /// Writes the stream to `path`, replacing any file there. A file that is only partly written
    /// shouldn't replace the existing one. The framework creates no parent directories, so
    /// create them here when the backend needs it.
    ///
    /// # Errors
    ///
    /// Fails with the stream's error, or when the disk can't be written.
    fn write(&self, path: &str, contents: ByteStream) -> impl Future<Output = Result<()>> + Send;

    /// A file's size, MIME type, and modification time.
    ///
    /// # Errors
    ///
    /// Fails with [`NotFound`](super::NotFound) when the file doesn't exist, or when the disk
    /// can't be read.
    fn metadata(&self, path: &str) -> impl Future<Output = Result<Metadata>> + Send;

    /// Deletes a file. A missing file succeeds.
    ///
    /// # Errors
    ///
    /// Fails when the disk can't be written.
    fn delete(&self, path: &str) -> impl Future<Output = Result<()>> + Send;

    /// Creates a directory and its parents. An existing directory succeeds. A backend without
    /// directories may do nothing.
    ///
    /// # Errors
    ///
    /// Fails when the disk can't be written.
    fn make_directory(&self, path: &str) -> impl Future<Output = Result<()>> + Send;

    /// Whether a directory exists.
    ///
    /// # Errors
    ///
    /// Fails when the disk can't be read. A missing directory is `false`, not an error.
    fn directory_exists(&self, path: &str) -> impl Future<Output = Result<bool>> + Send;

    /// Deletes a directory and everything in it. A missing directory succeeds.
    ///
    /// # Errors
    ///
    /// Fails when the disk can't be written.
    fn delete_directory(&self, path: &str) -> impl Future<Output = Result<()>> + Send;

    /// Lists the files, or with `directories`, the directories, in the directory at `path`, and
    /// with `recursive`, in its subdirectories. Each entry is a path relative to the disk's
    /// root. The stream reads the disk as it's polled, and yields an error if a read fails.
    fn list(&self, path: &str, recursive: bool, directories: bool) -> EntryStream;

    /// Copies a file to `destination` on this disk on the backend's side, and returns whether it
    /// did. By default, it returns `false`, and the framework streams the bytes instead.
    ///
    /// # Errors
    ///
    /// Fails with [`NotFound`](super::NotFound) when the file doesn't exist, or when the copy
    /// fails.
    fn copy(&self, path: &str, destination: &str) -> impl Future<Output = Result<bool>> + Send {
        let _ = (path, destination);
        async { Ok(false) }
    }

    /// Moves a file to `destination` on this disk on the backend's side, and returns whether it
    /// did. By default, it returns `false`, and the framework copies the file and deletes the
    /// original.
    ///
    /// # Errors
    ///
    /// Fails with [`NotFound`](super::NotFound) when the file doesn't exist, or when the move
    /// fails.
    fn rename(&self, path: &str, destination: &str) -> impl Future<Output = Result<bool>> + Send {
        let _ = (path, destination);
        async { Ok(false) }
    }

    /// The public URL of a file, or `None` when the disk has no public URLs, which is the
    /// default. The framework doesn't check that the file exists.
    ///
    /// # Errors
    ///
    /// Fails when the URL can't be built.
    fn public_url(&self, path: &str) -> impl Future<Output = Result<Option<String>>> + Send {
        let _ = path;
        async { Ok(None) }
    }

    /// A signed request that downloads the file, or with `upload`, uploads to `path`, until
    /// `expires`. Returns `None` when the disk can't sign requests, which is the default.
    ///
    /// # Errors
    ///
    /// Fails when the request can't be signed.
    fn presign(
        &self,
        path: &str,
        expires: SystemTime,
        upload: bool,
    ) -> impl Future<Output = Result<Option<SignedRequest>>> + Send {
        let _ = (path, expires, upload);
        async { Ok(None) }
    }

    /// Where a file lives, for error messages such as ``can't write `webdav://host/path` ``.
    /// Defaults to the path.
    fn location(&self, path: &str) -> String {
        path.to_owned()
    }
}

/// [`DiskDriver`] with its futures boxed, so that a disk can hold any driver.
trait ErasedDisk: Send + Sync {
    fn read_range<'a>(&'a self, path: &'a str, range: Option<Range<u64>>) -> BoxFuture<'a, Result<ReadFile>>;
    fn write<'a>(&'a self, path: &'a str, contents: ByteStream) -> BoxFuture<'a, Result<()>>;
    fn metadata<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Metadata>>;
    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<()>>;
    fn make_directory<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<()>>;
    fn directory_exists<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<bool>>;
    fn delete_directory<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<()>>;
    fn list(&self, path: &str, recursive: bool, directories: bool) -> EntryStream;
    fn copy<'a>(&'a self, path: &'a str, destination: &'a str) -> BoxFuture<'a, Result<bool>>;
    fn rename<'a>(&'a self, path: &'a str, destination: &'a str) -> BoxFuture<'a, Result<bool>>;
    fn public_url<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Option<String>>>;
    fn presign<'a>(
        &'a self,
        path: &'a str,
        expires: SystemTime,
        upload: bool,
    ) -> BoxFuture<'a, Result<Option<SignedRequest>>>;
    fn location(&self, path: &str) -> String;
}

impl<D: DiskDriver> ErasedDisk for D {
    fn read_range<'a>(&'a self, path: &'a str, range: Option<Range<u64>>) -> BoxFuture<'a, Result<ReadFile>> {
        Box::pin(DiskDriver::read_range(self, path, range))
    }

    fn write<'a>(&'a self, path: &'a str, contents: ByteStream) -> BoxFuture<'a, Result<()>> {
        Box::pin(DiskDriver::write(self, path, contents))
    }

    fn metadata<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Metadata>> {
        Box::pin(DiskDriver::metadata(self, path))
    }

    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(DiskDriver::delete(self, path))
    }

    fn make_directory<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(DiskDriver::make_directory(self, path))
    }

    fn directory_exists<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<bool>> {
        Box::pin(DiskDriver::directory_exists(self, path))
    }

    fn delete_directory<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(DiskDriver::delete_directory(self, path))
    }

    fn list(&self, path: &str, recursive: bool, directories: bool) -> EntryStream {
        DiskDriver::list(self, path, recursive, directories)
    }

    fn copy<'a>(&'a self, path: &'a str, destination: &'a str) -> BoxFuture<'a, Result<bool>> {
        Box::pin(DiskDriver::copy(self, path, destination))
    }

    fn rename<'a>(&'a self, path: &'a str, destination: &'a str) -> BoxFuture<'a, Result<bool>> {
        Box::pin(DiskDriver::rename(self, path, destination))
    }

    fn public_url<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(DiskDriver::public_url(self, path))
    }

    fn presign<'a>(
        &'a self,
        path: &'a str,
        expires: SystemTime,
        upload: bool,
    ) -> BoxFuture<'a, Result<Option<SignedRequest>>> {
        Box::pin(DiskDriver::presign(self, path, expires, upload))
    }

    fn location(&self, path: &str) -> String {
        DiskDriver::location(self, path)
    }
}

type Factory = Arc<dyn Fn(Container, DiskDefinition) -> BoxFuture<'static, Result<Arc<dyn ErasedDisk>>> + Send + Sync>;

/// The registered drivers' factories, which the application hands to its [`StorageManager`](super::StorageManager).
#[doc(hidden)]
pub struct Factories(HashMap<String, Factory>);

impl fmt::Debug for Factories {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Factories").finish_non_exhaustive()
    }
}

/// Storage driver factories, configured before the application boots.
///
/// A disk configured with [`CustomDisk`] names its driver, and the driver's factory creates the
/// disk's backend when the disk is first used. The built-in `local`, `s3`, `laravel-cloud`, and
/// `read-through` disks have their own configuration, which a driver doesn't replace.
///
/// ```
/// use laravel::Application;
/// use laravel::config::filesystems::CustomDisk;
/// use laravel::storage::MemoryDisk;
///
/// Application::configure()
///     .with_config(|config, _| {
///         config.filesystems.add_disk("scratch", CustomDisk::new("memory"));
///     })
///     .with_services(|app| {
///         app.storage().extend("memory", |_app, _definition| async { Ok(MemoryDisk::default()) });
///     });
/// ```
///
/// The factory runs once for each disk that uses the driver, and receives that disk's
/// [`DiskDefinition`]. To use one driver differently in several disks, give each disk its own
/// [settings](CustomDisk::settings), and read them in the factory with
/// [`DiskDefinition::settings`].
#[derive(Default)]
pub struct Drivers {
    factories: HashMap<String, Factory>,
}

impl fmt::Debug for Drivers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut names: Vec<_> = self.factories.keys().collect();
        names.sort();
        f.debug_struct("Drivers").field("drivers", &names).finish()
    }
}

impl Drivers {
    /// Registers a disk factory under a case-insensitive driver name.
    ///
    /// The factory receives the container, which has the final configuration and resolves
    /// services asynchronously. It also receives the definition of the disk it creates. The
    /// factory runs on the disk's first operation, in a context of its own, as a service's
    /// factory does. If the factory fails or panics, that operation fails, and the next operation
    /// calls the factory again. Looking up a disk never runs the factory.
    ///
    /// The application's `with_services` callbacks run after every provider's `register`, so a
    /// driver that a callback registers replaces a provider's driver of the same name.
    pub fn extend<D, F, Fut>(&mut self, name: &str, factory: F) -> &mut Self
    where
        D: DiskDriver,
        F: Fn(Container, DiskDefinition) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<D>> + Send + 'static,
    {
        self.factories.insert(
            name.to_ascii_lowercase(),
            Arc::new(move |app, definition| {
                let disk = factory(app, definition);
                Box::pin(async move { Ok(Arc::new(disk.await?) as Arc<dyn ErasedDisk>) })
            }),
        );
        self
    }
}

/// Checks that every custom disk's driver is registered. Returns the factories, unless the
/// application already binds its own [`StorageManager`](super::StorageManager).
///
/// # Errors
///
/// Fails when a configured disk uses a driver that isn't registered.
#[doc(hidden)]
pub fn register(drivers: Drivers, app: &Bindings) -> Result<Option<Factories>> {
    for (name, disk) in &app.config().filesystems.disks {
        if let DiskConfig::Custom(disk) = disk
            && !drivers.factories.contains_key(&disk.driver.to_ascii_lowercase())
        {
            return Err(crate::error::fail(format!(
                "storage disk `{name}` uses driver `{}`, which isn't registered",
                disk.driver
            )));
        }
    }

    if app.is_bound::<super::StorageManager>() {
        return Ok(None);
    }

    Ok(Some(Factories(drivers.factories)))
}

/// The name and configuration of the disk that a driver's factory creates.
#[derive(Debug, Clone)]
pub struct DiskDefinition {
    name: Option<String>,
    config: CustomDisk,
}

impl DiskDefinition {
    /// The disk's name, as configured, or `None` for a disk from
    /// [`storage::build`](super::build).
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// The disk's own settings, given with [`CustomDisk::settings`], as the driver's own type.
    ///
    /// # Errors
    ///
    /// Fails when the disk wasn't given settings, or when the settings have another type.
    pub fn settings<T: 'static>(&self) -> Result<&T> {
        DriverSettings::downcast(
            self.config.settings.as_ref(),
            format_args!("storage disk `{}`", self.name.as_deref().unwrap_or("(unnamed)")),
        )
    }
}

/// A custom disk's backend, which its driver's factory creates on first use.
#[derive(Clone)]
pub(crate) struct Custom {
    driver: Arc<LazyDriver<DiskDefinition, Arc<dyn ErasedDisk>>>,
}

impl fmt::Debug for Custom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Custom").finish_non_exhaustive()
    }
}

impl Factories {
    /// Returns a disk that uses the driver `config` names, or `None` when no such driver is
    /// registered.
    pub(super) fn open(&self, name: Option<&str>, config: &CustomDisk, services: &Container) -> Option<Custom> {
        let factory = self.0.get(&config.driver.to_ascii_lowercase())?;
        let what = format!("storage disk `{}`", name.unwrap_or("(unnamed)"));
        let definition = DiskDefinition {
            name: name.map(str::to_owned),
            config: config.clone(),
        };

        Some(Custom {
            driver: Arc::new(LazyDriver::new(what, definition, Arc::clone(factory), services.clone())),
        })
    }
}

impl Custom {
    pub(super) fn same_disk(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.driver, &other.driver)
    }

    async fn driver(&self) -> Result<Arc<dyn ErasedDisk>> {
        self.driver.get().await
    }

    /// Adds the operation and the file's location to `error`, unless it's a
    /// [`NotFound`](super::NotFound), which already names its path.
    fn failed(driver: &dyn ErasedDisk, operation: &str, path: &str, error: crate::Error) -> crate::Error {
        if error.is::<super::NotFound>() {
            return error;
        }

        error.context(format!("can't {operation} `{}`", driver.location(path)))
    }

    pub(super) async fn read_range(&self, path: &str, range: Option<&str>) -> Result<ReadFile> {
        let driver = self.driver().await?;
        let range = match range {
            Some(header) => {
                let size = driver
                    .metadata(path)
                    .await
                    .map_err(|error| Self::failed(&*driver, "read", path, error))?
                    .size;
                match super::web::byte_range(header, size) {
                    Ok(Some((start, length))) => Some(start..start + length),
                    _ => None,
                }
            }
            None => None,
        };

        driver
            .read_range(path, range)
            .await
            .map_err(|error| Self::failed(&*driver, "read", path, error))
    }

    pub(super) async fn write(&self, path: &str, contents: ByteStream) -> Result<()> {
        let driver = self.driver().await?;

        driver
            .write(path, contents)
            .await
            .map_err(|error| Self::failed(&*driver, "write", path, error))
    }

    pub(super) async fn metadata(&self, path: &str) -> Result<Metadata> {
        let driver = self.driver().await?;

        driver
            .metadata(path)
            .await
            .map_err(|error| Self::failed(&*driver, "read", path, error))
    }

    pub(super) async fn delete(&self, path: &str) -> Result<()> {
        let driver = self.driver().await?;

        driver
            .delete(path)
            .await
            .map_err(|error| Self::failed(&*driver, "delete", path, error))
    }

    pub(super) async fn make_directory(&self, path: &str) -> Result<()> {
        let driver = self.driver().await?;

        driver
            .make_directory(path)
            .await
            .map_err(|error| Self::failed(&*driver, "create", path, error))
    }

    pub(super) async fn directory_exists(&self, path: &str) -> Result<bool> {
        self.driver().await?.directory_exists(path).await
    }

    pub(super) async fn delete_directory(&self, path: &str) -> Result<()> {
        let driver = self.driver().await?;

        driver
            .delete_directory(path)
            .await
            .map_err(|error| Self::failed(&*driver, "delete", path, error))
    }

    pub(super) fn list(self, path: String, recursive: bool, directories: bool) -> EntryStream {
        Box::pin(
            stream::once(async move {
                match self.driver().await {
                    Ok(driver) => driver.list(&path, recursive, directories),
                    Err(error) => Box::pin(stream::once(async { Err(error) })) as EntryStream,
                }
            })
            .flatten(),
        )
    }

    /// Copies a file on the driver's side, when `source` is this same disk.
    pub(super) async fn copy_from(&self, source: &Self, path: &str, destination: &str) -> Result<bool> {
        if !self.same_disk(source) {
            return Ok(false);
        }
        let driver = self.driver().await?;

        driver
            .copy(path, destination)
            .await
            .map_err(|error| Self::failed(&*driver, "copy", path, error))
    }

    pub(super) async fn rename(&self, path: &str, destination: &str) -> Result<bool> {
        let driver = self.driver().await?;

        driver
            .rename(path, destination)
            .await
            .map_err(|error| Self::failed(&*driver, "move", path, error))
    }

    pub(super) async fn public_url(&self, path: &str) -> Result<String> {
        self.driver()
            .await?
            .public_url(path)
            .await?
            .ok_or_else(|| error::unsupported("this disk has no public URL"))
    }

    pub(super) async fn presign(&self, path: &str, expires: SystemTime, upload: bool) -> Result<SignedRequest> {
        self.driver()
            .await?
            .presign(path, expires, upload)
            .await?
            .ok_or_else(|| error::unsupported("this disk can't sign URLs"))
    }
}
