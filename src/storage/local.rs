use super::{ByteStream, EntryStream, Metadata, ReadFile, Result};
use bytes::Bytes;
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use futures_util::StreamExt;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(crate) struct Local {
    root: PathBuf,
    dir: tokio::sync::OnceCell<Arc<Dir>>,
    pub config: crate::config::filesystems::LocalDisk,
    pub _lifetime: Option<Arc<tempfile::TempDir>>,
}

impl Local {
    pub fn new(root: PathBuf, config: crate::config::filesystems::LocalDisk) -> Self {
        Self {
            root,
            dir: tokio::sync::OnceCell::new(),
            config,
            _lifetime: None,
        }
    }

    async fn dir(&self) -> Result<Arc<Dir>> {
        self.dir
            .get_or_try_init(|| async {
                let root = self.root.clone();
                tokio::task::spawn_blocking(move || {
                    std::fs::create_dir_all(&root)?;
                    Dir::open_ambient_dir(root, ambient_authority()).map(Arc::new)
                })
                .await
                .map_err(|e| super::Error::Backend(Box::new(e)))?
                .map_err(Into::into)
            })
            .await
            .cloned()
    }

    pub async fn read(&self, path: &str) -> Result<ReadFile> {
        let dir = self.dir().await?;
        let file = dir.open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "Not a regular file").into());
        }
        let metadata = Metadata {
            size: metadata.len(),
            content_type: mime_guess::from_path(path).first_raw().map(str::to_owned),
            last_modified: metadata.modified().ok().map(|time| time.into_std()),
        };
        Ok(ReadFile {
            metadata,
            stream: stream_file(file.into_std()),
        })
    }

    pub async fn write(&self, path: &str, mut stream: ByteStream) -> Result<()> {
        let dir = self.dir().await?;
        let path = Path::new(path);
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        dir.create_dir_all(parent)?;
        let dir = Arc::new(dir.open_dir(parent)?);
        let destination = path
            .file_name()
            .ok_or_else(|| super::Error::Invalid("Empty filename".into()))?;
        let temporary = format!(".omega-storage-{}", ulid::Ulid::new());
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = dir.open_with(&temporary, &options)?;
        let cleanup = Temporary {
            dir: dir.clone(),
            path: temporary.clone(),
        };
        let mut file = tokio::fs::File::from_std(file.into_std());
        while let Some(chunk) = stream.next().await {
            file.write_all(&chunk?).await?;
        }
        file.flush().await?;
        file.sync_all().await?;
        drop(file);
        dir.rename(&temporary, &dir, destination)?;
        drop(cleanup);
        Ok(())
    }

    pub async fn metadata(&self, path: &str) -> Result<Metadata> {
        let dir = self.dir().await?;
        let metadata = dir.metadata(path)?;
        if !metadata.is_file() {
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "Not a file").into());
        }
        Ok(Metadata {
            size: metadata.len(),
            content_type: mime_guess::from_path(path).first_raw().map(str::to_owned),
            last_modified: metadata.modified().ok().map(|time| time.into_std()),
        })
    }

    pub async fn delete(&self, path: &str) -> Result<()> {
        let dir = self.dir().await?;
        match dir.remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn make_directory(&self, path: &str) -> Result<()> {
        self.dir().await?.create_dir_all(path)?;
        Ok(())
    }
    pub async fn directory_exists(&self, path: &str) -> Result<bool> {
        match self.dir().await?.metadata(path) {
            Ok(metadata) => Ok(metadata.is_dir()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
    pub async fn delete_directory(&self, path: &str) -> Result<()> {
        match self.dir().await?.remove_dir_all(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn list(self: Arc<Self>, path: String, recursive: bool, directories: bool) -> EntryStream {
        Box::pin(async_stream::try_stream! {
            let root = self.dir().await?;
            let entries = match root.read_dir(if path.is_empty() { "." } else { &path }) {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
                Err(e) => Err(e)?,
            };
            let mut stack = vec![(path, entries)];
            while let Some((prefix, entries)) = stack.last_mut() {
                let Some(entry) = entries.next() else { stack.pop(); continue; };
                let entry = entry?;
                let kind = entry.file_type()?;
                if kind.is_symlink() { continue; }
                let name = entry.file_name().into_string().map_err(|_| super::Error::Invalid("Non-UTF-8 storage filename".into()))?;
                if name.starts_with(".omega-storage-") { continue; }
                let path = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
                if kind.is_dir() {
                    if directories { yield path.clone(); }
                    if recursive { let entries = root.read_dir(&path)?; stack.push((path, entries)); }
                } else if kind.is_file() && !directories { yield path; }
            }
        })
    }

    pub fn same_root(&self, other: &Self) -> bool {
        self.root == other.root
            || match (std::fs::canonicalize(&self.root), std::fs::canonicalize(&other.root)) {
                (Ok(a), Ok(b)) => a == b,
                _ => false,
            }
    }

    pub async fn same_file(&self, path: &str, other: &Self, destination: &str) -> Result<bool> {
        let a = self.dir().await?;
        let b = other.dir().await?;
        let a = a.open(path)?.into_std().metadata()?;
        let b = match b.open(destination) {
            Ok(file) => file.into_std().metadata()?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Ok(a.dev() == b.dev() && a.ino() == b.ino())
        }
        #[cfg(not(unix))]
        {
            let _ = (a, b);
            Ok(self.same_root(other) && path == destination)
        }
    }
}

struct Temporary {
    dir: Arc<Dir>,
    path: String,
}
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = self.dir.remove_file(&self.path);
    }
}

pub(crate) fn stream_file(file: std::fs::File) -> ByteStream {
    Box::pin(async_stream::try_stream! {
        let mut file = tokio::fs::File::from_std(file);
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let count = file.read(&mut buffer).await?;
            if count == 0 { break; }
            yield Bytes::copy_from_slice(&buffer[..count]);
        }
    })
}
