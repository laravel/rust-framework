use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use super::{File, HEADER};

/// The files that [`sync`] wrote or removed, or would have.
#[derive(Debug, Default)]
pub struct Changes {
    pub written: Vec<PathBuf>,
    pub removed: Vec<PathBuf>,
}

impl Changes {
    /// Whether the directory already held the files.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.written.is_empty() && self.removed.is_empty()
    }
}

/// Bring `directory` in line with `files`: write each file whose contents differ, and remove each
/// file that an earlier run wrote and `files` no longer has. A file is left alone unless it starts
/// with [`HEADER`], so a mistyped directory loses nothing. With `write` off, only report what would
/// change, as `--check` does.
///
/// Unchanged files aren't rewritten, so a bundler watching them doesn't reload the page.
///
/// # Errors
///
/// Fails when a file can't be read or written, or when one of `files` would replace a file that
/// `wayfinder:generate` didn't write.
pub fn sync(directory: &Path, files: &[File], write: bool) -> io::Result<Changes> {
    let mut wanted = BTreeMap::new();
    for file in files {
        if wanted
            .insert(directory.join(&file.path), file.contents.as_bytes())
            .is_some()
        {
            return Err(io::Error::other(format!(
                "two generated files share the path `{}`",
                file.path
            )));
        }
    }

    let mut changes = Changes::default();
    let mut directories = vec![directory.to_path_buf()];
    while let Some(current) = directories.pop() {
        let entries = match std::fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                if wanted.keys().any(|file| file.starts_with(&path)) {
                    return Err(io::Error::other(format!("`{}` is a symbolic link", path.display())));
                }
            } else if kind.is_dir() {
                directories.push(path);
            } else if kind.is_file()
                && path.extension().is_some_and(|ext| ext == "ts")
                && !wanted.contains_key(&path)
                && std::fs::read(&path)?.starts_with(HEADER.as_bytes())
            {
                changes.removed.push(path);
            }
        }
    }
    for (path, contents) in &wanted {
        match std::fs::read(path) {
            Ok(existing) if existing == *contents => {}
            Ok(existing) if !existing.starts_with(HEADER.as_bytes()) => {
                return Err(io::Error::other(format!(
                    "`{}` exists, and `wayfinder:generate` didn't write it: move it, or generate into another directory with `--path`",
                    path.display()
                )));
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => changes.written.push(path.clone()),
        }
    }
    changes.removed.sort();

    if write {
        for path in &changes.removed {
            std::fs::remove_file(path)?;
        }
        for path in &changes.written {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, wanted[path])?;
        }
    }
    Ok(changes)
}
