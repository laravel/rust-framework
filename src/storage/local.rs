//! Disks on the local filesystem: the `local` driver.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use jiff::Timestamp;

use super::filesystem::{Entry, Filesystem, Metadata, Visibility};
use super::{Error, path};
use crate::error::Result;

/// Keeps a disk's files in a directory, its root, which is created when
/// the first file is written.
pub(crate) struct LocalFilesystem {
    root: PathBuf,
    visibility: Visibility,
    url: Option<String>,
    /// A test's temporary root, removed with the disk.
    _temporary: Option<Arc<tempfile::TempDir>>,
}

impl LocalFilesystem {
    /// A disk in the directory, whose files and directories have the
    /// visibility, and are at the URL if it has one.
    pub(crate) fn new(root: PathBuf, visibility: Visibility, url: Option<String>) -> Self {
        Self {
            root,
            visibility,
            url: url.map(|url| url.trim_end_matches('/').to_owned()),
            _temporary: None,
        }
    }

    /// A disk in a temporary directory of its own, removed with the disk.
    pub(crate) fn temporary(visibility: Visibility, url: Option<String>) -> std::io::Result<Self> {
        let directory = tempfile::Builder::new().prefix("laravel-disk-").tempdir()?;

        Ok(Self {
            _temporary: Some(Arc::new(directory)),
            ..Self::new(PathBuf::new(), visibility, url)
        })
    }

    /// The directory the disk's files are in.
    pub(crate) fn root(&self) -> &Path {
        match &self._temporary {
            Some(directory) => directory.path(),
            None => &self.root,
        }
    }

    fn full_path(&self, path: &str) -> PathBuf {
        if path.is_empty() {
            self.root().to_owned()
        } else {
            self.root().join(path)
        }
    }

    /// Make a directory and its parents, with the disk's visibility.
    async fn make_directories(&self, directory: &Path) -> std::io::Result<()> {
        let mut builder = tokio::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        builder.mode(mode(self.visibility, true));
        builder.create(directory).await
    }

    /// Make the directory a file goes in.
    async fn make_parent(&self, file: &Path) -> std::io::Result<()> {
        match file.parent() {
            Some(parent) => self.make_directories(parent).await,
            None => Ok(()),
        }
    }

    /// Write a file through a temporary one beside it, so nobody reads it
    /// half written, then give it the disk's visibility.
    async fn replace<F, Fut>(&self, path: &str, write: F) -> Result<()>
    where
        F: FnOnce(PathBuf) -> Fut,
        Fut: Future<Output = std::io::Result<()>>,
    {
        let destination = self.full_path(path);
        self.make_parent(&destination)
            .await
            .map_err(|error| failed(error, "write", path))?;

        let temporary = temporary_beside(&destination);
        let written = async {
            write(temporary.clone()).await?;
            set_mode(&temporary, self.visibility, false).await?;
            tokio::fs::rename(&temporary, &destination).await
        }
        .await;
        if let Err(error) = written {
            let _ = tokio::fs::remove_file(&temporary).await;
            return Err(failed(error, "write", path));
        }
        Ok(())
    }

    async fn walk(&self, directory: &str, recursive: bool, entries: &mut Vec<Entry>) -> std::io::Result<()> {
        let mut reading = match tokio::fs::read_dir(self.full_path(directory)).await {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            reading => reading?,
        };

        while let Some(entry) = reading.next_entry().await? {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let path = path::join(directory, &name);
            // Links could lead out of the disk, so they're skipped, as
            // Flysystem's `SKIP_LINKS` does.
            let kind = entry.file_type().await?;
            if kind.is_dir() {
                entries.push(Entry::directory(path.clone()));
                if recursive {
                    Box::pin(self.walk(&path, recursive, entries)).await?;
                }
            } else if kind.is_file() {
                entries.push(Entry::file(path));
            }
        }
        Ok(())
    }
}

impl Filesystem for LocalFilesystem {
    async fn read(&self, path: &str) -> Result<Option<Bytes>> {
        match tokio::fs::read(self.full_path(path)).await {
            Ok(contents) => Ok(Some(Bytes::from(contents))),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(failed(error, "read", path)),
        }
    }

    async fn write(&self, path: &str, contents: Bytes) -> Result<()> {
        self.replace(path, |temporary| tokio::fs::write(temporary, contents))
            .await
    }

    async fn write_file(&self, path: &str, source: &Path) -> Result<()> {
        self.replace(path, |temporary| async move {
            tokio::fs::copy(source, temporary).await.map(|_| ())
        })
        .await
    }

    async fn metadata(&self, path: &str) -> Result<Option<Metadata>> {
        let metadata = match tokio::fs::metadata(self.full_path(path)).await {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(failed(error, "check", path)),
        };
        let modified = metadata
            .modified()
            .ok()
            .and_then(|modified| Timestamp::try_from(modified).ok());

        Ok(Some(if metadata.is_dir() {
            Metadata::directory(modified)
        } else {
            Metadata::file(metadata.len(), modified)
        }))
    }

    async fn list(&self, directory: &str, recursive: bool) -> Result<Vec<Entry>> {
        let mut entries = Vec::new();
        self.walk(directory, recursive, &mut entries)
            .await
            .map_err(|error| failed(error, "list", directory))?;
        Ok(entries)
    }

    async fn copy(&self, from: &str, to: &str) -> Result<()> {
        let source = self.full_path(from);
        if !tokio::fs::metadata(&source)
            .await
            .is_ok_and(|metadata| metadata.is_file())
        {
            return Err(Error::NotFound(from.to_owned()).into());
        }
        self.replace(to, |temporary| async move {
            tokio::fs::copy(source, temporary).await.map(|_| ())
        })
        .await
    }

    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        let source = self.full_path(from);
        if !tokio::fs::metadata(&source)
            .await
            .is_ok_and(|metadata| metadata.is_file())
        {
            return Err(Error::NotFound(from.to_owned()).into());
        }
        let destination = self.full_path(to);
        self.make_parent(&destination)
            .await
            .map_err(|error| failed(error, "move", from))?;
        tokio::fs::rename(source, destination)
            .await
            .map_err(|error| failed(error, "move", from))
    }

    async fn delete(&self, path: &str) -> Result<()> {
        match tokio::fs::remove_file(self.full_path(path)).await {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(failed(error, "delete", path)),
            _ => Ok(()),
        }
    }

    async fn make_directory(&self, path: &str) -> Result<()> {
        self.make_directories(&self.full_path(path))
            .await
            .map_err(|error| failed(error, "make", path))
    }

    async fn delete_directory(&self, path: &str) -> Result<()> {
        match tokio::fs::remove_dir_all(self.full_path(path)).await {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(failed(error, "delete", path)),
            _ => Ok(()),
        }
    }

    async fn visibility(&self, path: &str) -> Result<Visibility> {
        let metadata = match tokio::fs::metadata(self.full_path(path)).await {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Err(Error::NotFound(path.to_owned()).into()),
            Err(error) => return Err(failed(error, "check", path)),
        };

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let private = mode(Visibility::Private, metadata.is_dir());
            if metadata.permissions().mode() & 0o777 == private {
                return Ok(Visibility::Private);
            }
        }
        #[cfg(not(unix))]
        let _ = metadata;

        Ok(Visibility::Public)
    }

    async fn set_visibility(&self, path: &str, visibility: Visibility) -> Result<()> {
        let full_path = self.full_path(path);
        let metadata = match tokio::fs::metadata(&full_path).await {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Err(Error::NotFound(path.to_owned()).into()),
            Err(error) => return Err(failed(error, "check", path)),
        };
        set_mode(&full_path, visibility, metadata.is_dir())
            .await
            .map_err(|error| failed(error, "change", path))
    }

    fn url(&self, path: &str) -> Option<String> {
        let url = self.url.as_deref()?;
        Some(format!("{url}/{}", path::encode_url(path)))
    }

    /// A fake's temporary URLs are its files' URLs, or the application's,
    /// with when they expire, as PHP Laravel's fakes give them.
    async fn temporary_url(&self, path: &str, expires_at: Timestamp) -> Result<Option<String>> {
        if self._temporary.is_none() {
            return Ok(None);
        }
        let url = match &self.url {
            Some(url) => url.clone(),
            None => crate::context::Context::current()
                .map(|context| context.config().app.url.trim_end_matches('/').to_owned())
                .unwrap_or_default(),
        };
        Ok(Some(format!(
            "{url}/{}?expiration={}",
            path::encode_url(path),
            expires_at.as_second()
        )))
    }

    fn local_path(&self, path: &str) -> Option<PathBuf> {
        Some(self.full_path(path))
    }
}

/// The permissions for a visibility, as Flysystem gives them.
#[cfg(unix)]
fn mode(visibility: Visibility, directory: bool) -> u32 {
    match (visibility, directory) {
        (Visibility::Public, false) => 0o644,
        (Visibility::Private, false) => 0o600,
        (Visibility::Public, true) => 0o755,
        (Visibility::Private, true) => 0o700,
    }
}

async fn set_mode(path: &Path, visibility: Visibility, directory: bool) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let permissions = std::fs::Permissions::from_mode(mode(visibility, directory));
        tokio::fs::set_permissions(path, permissions).await
    }
    #[cfg(not(unix))]
    {
        let _ = (path, visibility, directory);
        Ok(())
    }
}

/// A unique name beside a file, to write it under first.
fn temporary_beside(file: &Path) -> PathBuf {
    let mut bytes = [0; 8];
    let _ = getrandom::fill(&mut bytes);
    let name = file.file_name().map(|name| name.to_string_lossy()).unwrap_or_default();

    file.with_file_name(format!(".{name}.{}.tmp", hex::encode(bytes)))
}

/// An I/O error, saying what couldn't be done to which path.
fn failed(error: std::io::Error, action: &str, path: &str) -> crate::Error {
    anyhow::Error::new(error)
        .context(format!("Unable to {action} [{path}]"))
        .into()
}
