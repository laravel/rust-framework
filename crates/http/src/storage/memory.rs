use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use bytes::{Bytes, BytesMut};
use futures_util::TryStreamExt;

use super::disk::{ByteStream, EntryStream, Metadata, ReadFile};
use super::{DiskDriver, error};
use crate::Result;

/// A [`DiskDriver`] that keeps files in memory, for tests and examples. Clones share the same
/// files, and the files are gone when the last clone is dropped.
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
#[derive(Debug, Clone, Default)]
pub struct MemoryDisk(Arc<Mutex<Files>>);

#[derive(Debug, Default)]
struct Files {
    files: BTreeMap<String, (Bytes, SystemTime)>,
    /// Directories made with `make_directory`. A file's parents exist without being listed here.
    directories: Vec<String>,
}

impl Files {
    fn directory_exists(&self, path: &str) -> bool {
        let prefix = format!("{path}/");

        self.directories.iter().any(|d| d == path || d.starts_with(&prefix))
            || self.files.keys().any(|file| file.starts_with(&prefix))
    }
}

impl MemoryDisk {
    fn files(&self) -> std::sync::MutexGuard<'_, Files> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl DiskDriver for MemoryDisk {
    async fn read_range(&self, path: &str, range: Option<Range<u64>>) -> Result<ReadFile> {
        let (contents, modified) = self
            .files()
            .files
            .get(path)
            .cloned()
            .ok_or_else(|| error::not_found(path))?;
        let metadata = Metadata {
            size: contents.len() as u64,
            content_type: mime_guess::from_path(path).first_raw().map(str::to_owned),
            last_modified: Some(modified),
        };
        let contents = match range {
            Some(range) => contents.slice(range.start as usize..range.end as usize),
            None => contents,
        };

        Ok(ReadFile {
            metadata,
            stream: Box::pin(futures_util::stream::once(async { Ok(contents) })),
        })
    }

    async fn write(&self, path: &str, contents: ByteStream) -> Result<()> {
        let contents: BytesMut = contents
            .try_fold(BytesMut::new(), |mut all, chunk| async move {
                all.extend_from_slice(&chunk);
                Ok(all)
            })
            .await?;
        self.files()
            .files
            .insert(path.to_owned(), (contents.freeze(), SystemTime::now()));

        Ok(())
    }

    async fn metadata(&self, path: &str) -> Result<Metadata> {
        let files = self.files();
        let (contents, modified) = files.files.get(path).ok_or_else(|| error::not_found(path))?;

        Ok(Metadata {
            size: contents.len() as u64,
            content_type: mime_guess::from_path(path).first_raw().map(str::to_owned),
            last_modified: Some(*modified),
        })
    }

    async fn delete(&self, path: &str) -> Result<()> {
        self.files().files.remove(path);

        Ok(())
    }

    async fn make_directory(&self, path: &str) -> Result<()> {
        self.files().directories.push(path.to_owned());

        Ok(())
    }

    async fn directory_exists(&self, path: &str) -> Result<bool> {
        Ok(self.files().directory_exists(path))
    }

    async fn delete_directory(&self, path: &str) -> Result<()> {
        let prefix = format!("{path}/");
        let mut files = self.files();
        files.files.retain(|file, _| !file.starts_with(&prefix));
        files.directories.retain(|d| d != path && !d.starts_with(&prefix));

        Ok(())
    }

    fn list(&self, path: &str, recursive: bool, directories: bool) -> EntryStream {
        let files = self.files();
        let prefix = if path.is_empty() {
            String::new()
        } else {
            format!("{path}/")
        };
        // Every directory is a file's parent, or was made on its own...
        let candidates: Box<dyn Iterator<Item = &str>> = if directories {
            Box::new(
                files
                    .files
                    .keys()
                    .map(|file| file.rsplit_once('/').map_or("", |(parent, _)| parent))
                    .chain(files.directories.iter().map(String::as_str)),
            )
        } else {
            Box::new(files.files.keys().map(String::as_str))
        };
        let mut entries = std::collections::BTreeSet::new();
        for candidate in candidates {
            let Some(rest) = candidate.strip_prefix(&prefix) else {
                continue;
            };
            if directories {
                // Add the candidate and each of its parents below `path`...
                let mut end = 0;
                for part in rest.split('/').filter(|part| !part.is_empty()) {
                    end += usize::from(end > 0) + part.len();
                    if !recursive && end != part.len() {
                        break;
                    }
                    entries.insert(format!("{prefix}{}", &rest[..end]));
                }
            } else if recursive || !rest.contains('/') {
                entries.insert(candidate.to_owned());
            }
        }

        Box::pin(futures_util::stream::iter(entries.into_iter().map(Ok)))
    }
}
