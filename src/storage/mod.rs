//! File storage, like PHP Laravel's `Storage` facade: named disks, each
//! keeping files somewhere, behind one API.
//!
//! ```no_run
//! use laravel::storage;
//!
//! # async fn example() -> laravel::Result<()> {
//! storage::disk("local").put("reports/q3.txt", "Revenue is up.").await?;
//!
//! let report = storage::disk("local").get("reports/q3.txt").await?;
//! let url = storage::disk("public").url("avatars/taylor.jpg")?; // http://localhost/storage/avatars/taylor.jpg
//! # Ok(())
//! # }
//! ```
//!
//! Disks are configured in [`config.filesystems`](crate::config::Filesystems).
//! See [File Storage](https://github.com/laravel/omega-framework/blob/main/docs/filesystem.md).

mod filesystem;
mod local;
pub(crate) mod path;
#[cfg(feature = "s3")]
mod s3;

use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, PoisonError, RwLock};

use bytes::Bytes;
use indexmap::IndexMap;
use jiff::Timestamp;
use serde::de::DeserializeOwned;

use self::filesystem::DynFilesystem;
pub use self::filesystem::{Entry, Filesystem, Kind, Metadata, Visibility};
pub(crate) use self::local::LocalFilesystem;
use crate::config::Config;
use crate::config::filesystems::DiskConfig;
use crate::context::Context;
use crate::http::{File, UploadedFile};
use crate::url::Expiration;

/// A disk, by its name in [`config.filesystems.disks`](crate::config::Filesystems::disks),
/// or added by a package: PHP Laravel's `Storage::disk()`.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// laravel::storage::disk("public").put("avatars/taylor.jpg", vec![0xff, 0xd8]).await?;
/// # Ok(())
/// # }
/// ```
///
/// # Panics
///
/// Panics when the application has no disk by that name, which is a
/// mistake in the code, and outside of the application: see
/// [`Context`](crate::context::Context).
#[track_caller]
pub fn disk(name: &str) -> Disk {
    let context = Context::expect("laravel::storage::disk()");
    let Some(disk) = context.storage().disk(name) else {
        panic!("The application has no `{name}` disk: add it to `config.filesystems.disks`");
    };
    disk
}

/// The default disk, which `FILESYSTEM_DISK` names: PHP Laravel's
/// `Storage::` calls without a disk.
///
/// # Panics
///
/// Panics outside of the application: see [`Context`](crate::context::Context).
#[track_caller]
pub fn default_disk() -> Disk {
    Context::expect("laravel::storage::default_disk()")
        .storage()
        .default_disk()
}

/// Why a disk couldn't do what was asked. I/O failures are errors too, with
/// the path in their context.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// There's no file at the path.
    #[error("The file [{0}] doesn't exist")]
    NotFound(String),
    /// The path steps out of the disk's root, such as `../.env`.
    #[error("The path [{0}] is outside of the disk")]
    OutsideRoot(String),
    /// The path has control characters, such as a null byte.
    #[error("The path {0:?} contains control characters")]
    InvalidPath(String),
    /// The disk has no URL to give a file's.
    #[error("The `{0}` disk has no URL: set one in `config.filesystems.disks`")]
    NoUrl(String),
    /// The disk doesn't keep its files on the local filesystem.
    #[error("The `{0}` disk isn't on the local filesystem")]
    NotLocal(String),
    /// The disk can't make [temporary URLs](Disk::temporary_url), as only
    /// disks in S3-compatible buckets can.
    #[error("The `{0}` disk can't make temporary URLs")]
    NoTemporaryUrls(String),
    /// The disk's bucket gives every file the disk's visibility, so one
    /// can't have another.
    #[error("The `{0}` disk's files all have its visibility, which is its bucket's: a file can't have another")]
    FixedVisibility(String),
}

/// A disk: where files are kept, by path, such as `avatars/taylor.jpg`.
/// Get one with [`disk`] or [`default_disk`]; it's cheap to clone.
///
/// <a name="paths"></a>
/// Paths are relative to the disk's root, whatever their leading `/`.
/// `.` and `..` are resolved, and `\` is `/`, so `/photos/old/../me.jpg`
/// is `photos/me.jpg`. A path that steps out of the root, such as
/// `../.env`, is an [`Error::OutsideRoot`], so a user's input can't reach
/// another file, but validate input that names files all the same.
#[derive(Clone)]
pub struct Disk {
    name: Arc<str>,
    filesystem: Arc<dyn DynFilesystem>,
}

impl Disk {
    pub(crate) fn new(name: &str, filesystem: Arc<dyn DynFilesystem>) -> Self {
        Self {
            name: Arc::from(name),
            filesystem,
        }
    }

    /// The disk's name, such as `public`.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// A file's contents, or `None` when there's no file: PHP Laravel's
    /// `get`. A missing file is often a `404`:
    ///
    /// ```no_run
    /// use laravel::OrAbort;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// let report = laravel::storage::disk("local").get("reports/q3.txt").await?.or_abort(404)?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails for an invalid path, or when the file can't be read.
    pub async fn get(&self, path: &str) -> crate::Result<Option<Bytes>> {
        let path = path::normalize(path)?;
        self.filesystem.read(&path).await
    }

    /// A JSON file's contents, or `None` when there's no file.
    ///
    /// # Errors
    ///
    /// Fails for an invalid path, when the file can't be read, or when
    /// it isn't a `T` in JSON.
    pub async fn json<T: DeserializeOwned>(&self, path: &str) -> crate::Result<Option<T>> {
        match self.get(path).await? {
            Some(contents) => Ok(Some(serde_json::from_slice(&contents)?)),
            None => Ok(None),
        }
    }

    /// Write a file, replacing it if it exists, and making the directories
    /// it's in. Readers never see it half written.
    ///
    /// # Errors
    ///
    /// Fails for an invalid path, or when the file can't be written.
    pub async fn put(&self, path: &str, contents: impl Into<Bytes>) -> crate::Result<()> {
        let path = path::normalize(path)?;
        self.filesystem.write(&path, contents.into()).await
    }

    /// Store an upload in a directory, named by 40 random letters and digits
    /// and the extension for its content, as `avatars/AbC...xyz.jpg`, and
    /// return its path: PHP Laravel's `putFile`.
    ///
    /// ```no_run
    /// use laravel::{OrAbort, Request};
    ///
    /// async fn update_avatar(request: Request) -> laravel::Result<String> {
    ///     let avatar = request.file("avatar").or_abort(422)?;
    ///
    ///     laravel::storage::disk("public").put_file("avatars", avatar).await
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails for an invalid directory, or when the file can't be written.
    pub async fn put_file(&self, directory: &str, file: &UploadedFile) -> crate::Result<String> {
        self.put_file_as(directory, file, &hash_name(file.extension())).await
    }

    /// Store an upload in a directory, by the given name, and return its
    /// path: PHP Laravel's `putFileAs`. The name is used as it is, so don't
    /// take it from the user, as [`client_name`](UploadedFile::client_name) is.
    ///
    /// # Errors
    ///
    /// Fails for an invalid path, or when the file can't be written.
    pub async fn put_file_as(&self, directory: &str, file: &UploadedFile, name: &str) -> crate::Result<String> {
        let path = path::normalize(&path::join(directory, name))?;
        self.filesystem.write_file(&path, file.path()).await?;
        Ok(path)
    }

    /// Whether there's a file or a directory at the path.
    ///
    /// # Errors
    ///
    /// Fails for an invalid path, or when it can't be checked.
    pub async fn exists(&self, path: &str) -> crate::Result<bool> {
        Ok(self.metadata(path).await?.is_some())
    }

    /// Whether there's nothing at the path.
    ///
    /// # Errors
    ///
    /// Fails for an invalid path, or when it can't be checked.
    pub async fn missing(&self, path: &str) -> crate::Result<bool> {
        Ok(!self.exists(path).await?)
    }

    /// Whether there's a file at the path.
    ///
    /// # Errors
    ///
    /// Fails for an invalid path, or when it can't be checked.
    pub async fn file_exists(&self, path: &str) -> crate::Result<bool> {
        Ok(self.metadata(path).await?.is_some_and(|metadata| metadata.is_file()))
    }

    /// Whether there's a directory at the path.
    ///
    /// # Errors
    ///
    /// Fails for an invalid path, or when it can't be checked.
    pub async fn directory_exists(&self, path: &str) -> crate::Result<bool> {
        Ok(self
            .metadata(path)
            .await?
            .is_some_and(|metadata| metadata.is_directory()))
    }

    /// What the disk knows about the file or directory at the path, or
    /// `None` when there's nothing there.
    ///
    /// # Errors
    ///
    /// Fails for an invalid path, or when it can't be checked.
    pub async fn metadata(&self, path: &str) -> crate::Result<Option<Metadata>> {
        let path = path::normalize(path)?;
        self.filesystem.metadata(&path).await
    }

    /// Delete a file. A missing file isn't an error.
    ///
    /// # Errors
    ///
    /// Fails for an invalid path, or when the file can't be deleted.
    pub async fn delete(&self, path: &str) -> crate::Result<()> {
        let path = path::normalize(path)?;
        self.filesystem.delete(&path).await
    }

    /// Copy a file, replacing the destination if it exists.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::NotFound`] when there's no file to copy, for an
    /// invalid path, or when it can't be copied.
    pub async fn copy(&self, from: &str, to: &str) -> crate::Result<()> {
        let (from, to) = (path::normalize(from)?, path::normalize(to)?);
        self.filesystem.copy(&from, &to).await
    }

    /// Move a file, replacing the destination if it exists: PHP Laravel's
    /// `move`, which is a keyword in Rust.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::NotFound`] when there's no file to move, for an
    /// invalid path, or when it can't be moved.
    #[doc(alias = "move")]
    pub async fn rename(&self, from: &str, to: &str) -> crate::Result<()> {
        let (from, to) = (path::normalize(from)?, path::normalize(to)?);
        self.filesystem.rename(&from, &to).await
    }

    /// A file's size, in bytes.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::NotFound`] when there's no file, for an invalid
    /// path, or when it can't be checked.
    pub async fn size(&self, path: &str) -> crate::Result<u64> {
        Ok(self.file_metadata(path).await?.size())
    }

    /// When a file was last modified.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::NotFound`] when there's no file, for an invalid
    /// path, or when it can't be checked or the disk doesn't know.
    pub async fn last_modified(&self, path: &str) -> crate::Result<Timestamp> {
        self.file_metadata(path)
            .await?
            .last_modified()
            .ok_or_else(|| anyhow::anyhow!("The `{}` disk doesn't know when [{path}] was modified", self.name).into())
    }

    /// A file's content type, such as `image/png`: from its contents when
    /// they're a format that's recognized, then from its extension, and
    /// otherwise `text/plain` for text and `application/octet-stream`.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::NotFound`] when there's no file, for an invalid
    /// path, or when it can't be read.
    pub async fn mime_type(&self, path: &str) -> crate::Result<String> {
        let normalized = path::normalize(path)?;
        let start = match self.filesystem.local_path(&normalized) {
            Some(local) => read_start(&local).await?,
            None => self.filesystem.read_start(&normalized, START).await?,
        };
        let start = start.ok_or(Error::NotFound(normalized.clone()))?;

        Ok(content_type(&normalized, &start))
    }

    /// The files in a directory, sorted by path: `""` for the root.
    ///
    /// # Errors
    ///
    /// Fails for an invalid path, or when the directory can't be read.
    pub async fn files(&self, directory: &str) -> crate::Result<Vec<String>> {
        self.list(directory, false, Kind::File).await
    }

    /// The files in a directory and in its directories, sorted by path.
    ///
    /// # Errors
    ///
    /// Fails for an invalid path, or when a directory can't be read.
    pub async fn all_files(&self, directory: &str) -> crate::Result<Vec<String>> {
        self.list(directory, true, Kind::File).await
    }

    /// The directories in a directory, sorted by path.
    ///
    /// # Errors
    ///
    /// Fails for an invalid path, or when the directory can't be read.
    pub async fn directories(&self, directory: &str) -> crate::Result<Vec<String>> {
        self.list(directory, false, Kind::Directory).await
    }

    /// The directories in a directory and in its directories, sorted by path.
    ///
    /// # Errors
    ///
    /// Fails for an invalid path, or when a directory can't be read.
    pub async fn all_directories(&self, directory: &str) -> crate::Result<Vec<String>> {
        self.list(directory, true, Kind::Directory).await
    }

    /// Make a directory, and the directories it's in.
    ///
    /// # Errors
    ///
    /// Fails for an invalid path, or when the directory can't be made.
    pub async fn make_directory(&self, path: &str) -> crate::Result<()> {
        let path = path::normalize(path)?;
        self.filesystem.make_directory(&path).await
    }

    /// Delete a directory and everything in it. A missing directory isn't
    /// an error.
    ///
    /// # Errors
    ///
    /// Fails for an invalid path, or when the directory can't be deleted.
    pub async fn delete_directory(&self, path: &str) -> crate::Result<()> {
        let path = path::normalize(path)?;
        self.filesystem.delete_directory(&path).await
    }

    /// Whether a file or directory is public or private.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::NotFound`] when there's nothing at the path, for
    /// an invalid path, or when it can't be checked.
    pub async fn visibility(&self, path: &str) -> crate::Result<Visibility> {
        let path = path::normalize(path)?;
        self.filesystem.visibility(&path).await
    }

    /// Make a file or directory public or private.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::NotFound`] when there's nothing at the path, for
    /// an invalid path, or when it can't be changed.
    pub async fn set_visibility(&self, path: &str, visibility: Visibility) -> crate::Result<()> {
        let path = path::normalize(path)?;
        self.filesystem.set_visibility(&path, visibility).await
    }

    /// A file's public URL, from the disk's `url`, such as
    /// `http://localhost/storage/avatars/taylor.jpg` on the `public` disk.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::NoUrl`] for a disk without a URL, such as `local`,
    /// or for an invalid path.
    pub fn url(&self, path: &str) -> crate::Result<String> {
        let path = path::normalize(path)?;
        Ok(self
            .filesystem
            .url(&path)
            .ok_or_else(|| Error::NoUrl(self.name.to_string()))?)
    }

    /// A URL that gives anyone who has it the file until it expires, such as
    /// for a file on a private bucket: PHP Laravel's `temporaryUrl`. It
    /// expires after a [`Duration`](std::time::Duration) or a
    /// [`Span`](crate::time::Span), or at a time.
    ///
    /// ```no_run
    /// use laravel::time::ToSpan;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// let url = laravel::storage::disk("s3").temporary_url("invoices/1234.pdf", 5.minutes()).await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// Disks in S3-compatible buckets presign a URL, for at most a week. A
    /// [fake](crate::Application::fake_storage) gives the file's URL with an
    /// `expiration` timestamp in its query.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::NoTemporaryUrls`] for a disk that can't make them,
    /// such as one on the local filesystem, for an invalid path, or when the
    /// URL can't be made, such as for an expiration that has passed.
    pub async fn temporary_url(&self, path: &str, expiration: impl Expiration) -> crate::Result<String> {
        let path = path::normalize(path)?;
        let expires_at = Timestamp::try_from(expiration.expires_at()).unwrap_or(Timestamp::MAX);
        self.filesystem
            .temporary_url(&path, expires_at)
            .await?
            .ok_or_else(|| Error::NoTemporaryUrls(self.name.to_string()).into())
    }

    /// The URL of the disk's root, for a fake to keep.
    pub(crate) fn root_url(&self) -> Option<String> {
        let url = self.filesystem.url("")?;
        Some(url.trim_end_matches('/').to_owned())
    }

    /// Where a file is on the local filesystem: PHP Laravel's `path`.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::NotLocal`] for a disk elsewhere, such as S3, or
    /// for an invalid path.
    pub fn path(&self, path: &str) -> crate::Result<PathBuf> {
        let path = path::normalize(path)?;
        Ok(self
            .filesystem
            .local_path(&path)
            .ok_or_else(|| Error::NotLocal(self.name.to_string()))?)
    }

    /// A file, as a response to show in the browser, such as an image or a
    /// PDF. A [`File`], so it can be given a [`name`](File::name) or headers,
    /// and a missing file is a `404`.
    ///
    /// ```no_run
    /// use laravel::http::File;
    ///
    /// async fn invoice() -> laravel::Result<File> {
    ///     laravel::storage::disk("local").response("invoices/1234.pdf").await
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails for an invalid path, or when a disk elsewhere can't read the file.
    pub async fn response(&self, path: &str) -> crate::Result<File> {
        let path = path::normalize(path)?;
        match self.filesystem.local_path(&path) {
            Some(local) => Ok(File::new(local)),
            None => {
                let contents = self.filesystem.read(&path).await?.ok_or_else(|| crate::abort(404))?;
                Ok(File::contents(path, contents))
            }
        }
    }

    /// A file, as a response to download, named after the file unless given
    /// a [`name`](File::name).
    ///
    /// ```no_run
    /// use laravel::http::File;
    ///
    /// async fn report() -> laravel::Result<File> {
    ///     Ok(laravel::storage::disk("local").download("reports/q3.pdf").await?.name("Q3 Report.pdf"))
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails for an invalid path, or when a disk elsewhere can't read the file.
    pub async fn download(&self, path: &str) -> crate::Result<File> {
        Ok(self.response(path).await?.into_download())
    }

    async fn file_metadata(&self, path: &str) -> crate::Result<Metadata> {
        let normalized = path::normalize(path)?;
        match self.filesystem.metadata(&normalized).await? {
            Some(metadata) if metadata.is_file() => Ok(metadata),
            _ => Err(Error::NotFound(normalized).into()),
        }
    }

    async fn list(&self, directory: &str, recursive: bool, kind: Kind) -> crate::Result<Vec<String>> {
        let directory = path::normalize(directory)?;
        let mut paths: Vec<String> = self
            .filesystem
            .list(&directory, recursive)
            .await?
            .into_iter()
            .filter(|entry| entry.kind() == kind)
            .map(|entry| entry.path().to_owned())
            .collect();
        paths.sort();
        Ok(paths)
    }
}

impl fmt::Debug for Disk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Disk").field("name", &self.name).finish_non_exhaustive()
    }
}

/// How much of a file's start is read to recognize its format.
const START: usize = 8192;

/// A file's content type: from the start of its contents when they're a
/// format that's recognized, then from its extension, and otherwise
/// `text/plain` for text and `application/octet-stream`.
pub(crate) fn content_type(path: &str, start: &[u8]) -> String {
    if let Some(kind) = infer::get(start) {
        return kind.mime_type().to_owned();
    }
    if let Some(guess) = mime_guess::from_path(path).first() {
        return guess.essence_str().to_owned();
    }
    // The start of a file may end inside a character, which is still text.
    let text = std::str::from_utf8(start).map_or_else(|error| error.error_len().is_none(), |_| true);
    if text { "text/plain" } else { "application/octet-stream" }.to_owned()
}

/// The start of a local file, which is enough to recognize its format,
/// or `None` when there's no file.
async fn read_start(path: &std::path::Path) -> crate::Result<Option<Bytes>> {
    use tokio::io::AsyncReadExt;

    let file = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !file.metadata().await?.is_file() {
        return Ok(None);
    }
    let mut start = Vec::with_capacity(START);
    file.take(START as u64).read_to_end(&mut start).await?;
    Ok(Some(Bytes::from(start)))
}

/// A name for a stored upload: 40 random letters and digits, and the
/// extension, as PHP Laravel's `hashName` gives it.
pub(crate) fn hash_name(extension: Option<&str>) -> String {
    const ALPHABET: &[u8; 62] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

    let mut name = String::with_capacity(48);
    while name.len() < 40 {
        let mut bytes = [0; 64];
        getrandom::fill(&mut bytes).expect("the system's random number generator should be available");
        // Bytes past the last whole multiple of 62 would favor some letters.
        for byte in bytes.into_iter().filter(|&byte| byte < 248).take(40 - name.len()) {
            name.push(char::from(ALPHABET[usize::from(byte % 62)]));
        }
    }
    if let Some(extension) = extension {
        name.push('.');
        name.push_str(extension);
    }
    name
}

/// The first disk in the configuration that's invalid, and why.
#[cfg(feature = "s3")]
pub(crate) fn invalid_disk(filesystems: &crate::config::Filesystems) -> Option<(String, Error)> {
    filesystems.disks.iter().find_map(|(name, disk)| match disk {
        DiskConfig::S3(disk) => path::normalize(&disk.root).err().map(|error| (name.clone(), error)),
        DiskConfig::Local(_) => None,
    })
}

/// Disks on the local filesystem can't be invalid.
#[cfg(not(feature = "s3"))]
pub(crate) fn invalid_disk(_: &crate::config::Filesystems) -> Option<(String, Error)> {
    None
}

/// Disks to add to the application, by name: from its config's local disks,
/// then providers' and the application's [`disks`](crate::foundation::ServiceProvider::disks)
/// hooks, which may replace them.
pub struct Disks {
    disks: IndexMap<String, Arc<dyn DynFilesystem>>,
}

impl Disks {
    /// The disks in the configuration.
    pub(crate) fn from_config(config: &Config) -> Self {
        let disks = config
            .filesystems
            .disks
            .iter()
            .map(|(name, disk)| {
                let filesystem: Arc<dyn DynFilesystem> = match disk {
                    DiskConfig::Local(disk) => Arc::new(LocalFilesystem::new(
                        config.app.base_path.join(&disk.root),
                        disk.visibility,
                        disk.url.clone(),
                    )),
                    #[cfg(feature = "s3")]
                    DiskConfig::S3(disk) => Arc::new(s3::S3Filesystem::new(name, disk)),
                };
                (name.clone(), filesystem)
            })
            .collect();

        Self { disks }
    }

    /// Add a disk, replacing any by the same name.
    pub fn add(&mut self, name: impl Into<String>, filesystem: impl Filesystem) -> &mut Self {
        self.disks.insert(name.into(), Arc::new(filesystem));
        self
    }

    /// The names of the disks so far, in the order they were added.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.disks.keys().map(String::as_str)
    }
}

impl fmt::Debug for Disks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.names()).finish()
    }
}

/// An application's disks.
pub(crate) struct Storage {
    default: String,
    /// Behind a lock so a test can swap a disk for a fake.
    disks: RwLock<IndexMap<String, Disk>>,
}

impl Storage {
    /// The disks, with the default one, which must be among them.
    pub(crate) fn new(default: &str, disks: Disks) -> Result<Self, String> {
        if !disks.disks.contains_key(default) {
            return Err(default.to_owned());
        }
        let disks = disks
            .disks
            .into_iter()
            .map(|(name, filesystem)| {
                let disk = Disk::new(&name, filesystem);
                (name, disk)
            })
            .collect();

        Ok(Self {
            default: default.to_owned(),
            disks: RwLock::new(disks),
        })
    }

    pub(crate) fn disk(&self, name: &str) -> Option<Disk> {
        self.disks
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .cloned()
    }

    pub(crate) fn default_disk(&self) -> Disk {
        self.disk(&self.default)
            .expect("the default disk is checked when the application is created")
    }

    /// Add a disk, or replace one, such as with a test's fake.
    pub(crate) fn set(&self, disk: Disk) {
        self.disks
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(disk.name().to_owned(), disk);
    }
}

impl fmt::Debug for Storage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let disks = self.disks.read().unwrap_or_else(PoisonError::into_inner);
        f.debug_struct("Storage")
            .field("default", &self.default)
            .field("disks", &disks.keys().collect::<Vec<_>>())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_names_are_40_letters_and_digits() {
        let name = hash_name(None);

        assert_eq!(name.len(), 40);
        assert!(name.bytes().all(|byte| byte.is_ascii_alphanumeric()), "{name}");
        assert_ne!(name, hash_name(None));
    }

    #[test]
    fn hash_names_end_with_the_extension() {
        let name = hash_name(Some("png"));

        assert_eq!(name.len(), 44);
        assert!(name.ends_with(".png"), "{name}");
    }
}
