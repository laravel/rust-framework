//! Files compiled into the binary, so a deployed application has them:
//! packages' views and assets, made with [`embed!`](crate::embed!).
//!
//! A Rust binary is deployed without its dependencies' sources, so
//! packages embed their files instead.

use std::borrow::Cow;
use std::fmt;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// A directory's files, embedded in the binary by
/// [`embed!`](crate::embed!): `laravel::embed!("resources/views")`.
///
/// In debug mode, while the directory it was embedded from still exists,
/// files are read from there instead, so edits show without a rebuild.
/// Otherwise, as in production, the embedded files are used.
#[derive(Clone, Copy)]
pub struct Embedded {
    directory: &'static str,
    /// Sorted by path.
    files: &'static [(&'static str, &'static [u8])],
}

impl Embedded {
    #[doc(hidden)]
    #[must_use]
    pub const fn __new(directory: &'static str, files: &'static [(&'static str, &'static [u8])]) -> Self {
        Self { directory, files }
    }

    /// The directory the files were embedded from, on the machine that
    /// built the binary.
    #[must_use]
    pub fn directory(&self) -> &Path {
        Path::new(self.directory)
    }

    /// An embedded file, by its path in the directory, such as `css/app.css`.
    #[must_use]
    pub fn get(&self, path: &str) -> Option<&'static [u8]> {
        self.files
            .binary_search_by(|(name, _)| (*name).cmp(path))
            .ok()
            .map(|index| self.files[index].1)
    }

    /// Every embedded file, by its path in the directory.
    pub fn files(&self) -> impl ExactSizeIterator<Item = (&'static str, &'static [u8])> {
        self.files.iter().copied()
    }

    /// Whether files are read from the directory rather than the binary:
    /// in debug mode, while the directory exists.
    pub(crate) fn on_disk(&self, debug: bool) -> bool {
        debug && self.directory().is_dir()
    }

    /// A file's contents, from the directory in debug mode while it exists,
    /// and otherwise from the binary. Paths that could leave the directory,
    /// or name a hidden file, have no contents.
    pub(crate) fn read(&self, path: &str, debug: bool) -> Option<Cow<'static, [u8]>> {
        if !is_plain_path(path) {
            return None;
        }

        if self.on_disk(debug) {
            return std::fs::read(self.path(path)).ok().map(Cow::Owned);
        }

        self.get(path).map(Cow::Borrowed)
    }

    /// Where a file is, or was when it was embedded: for messages.
    pub(crate) fn path(&self, path: &str) -> PathBuf {
        self.directory().join(path)
    }
}

impl fmt::Debug for Embedded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Embedded")
            .field("directory", &self.directory)
            .field("files", &self.files.len())
            .finish()
    }
}

/// Whether a path stays in its directory and names no hidden file: plain
/// names separated by `/`, as `embed!` keeps them.
pub(crate) fn is_plain_path(path: &str) -> bool {
    !path.is_empty()
        && path
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.contains(['\\', ':']))
}

/// A short hash of a file's contents, for cache-busting URLs and `ETag`s.
pub(crate) fn hash(contents: &[u8]) -> String {
    hex::encode(&Sha256::digest(contents)[..8])
}

#[cfg(test)]
mod tests {
    use super::*;

    static FILES: &[(&str, &[u8])] = &[("css/app.css", b"embedded"), ("index.html", b"<p>")];

    fn embedded(directory: &'static str) -> Embedded {
        Embedded::__new(directory, FILES)
    }

    #[test]
    fn files_are_found_by_their_path() {
        let files = embedded("/nowhere");

        assert_eq!(files.get("css/app.css"), Some(&b"embedded"[..]));
        assert_eq!(files.get("app.css"), None);
        assert_eq!(files.files().len(), 2);
    }

    #[test]
    fn debug_mode_reads_the_directory_while_it_exists() {
        let directory = std::env::temp_dir().join(format!("laravel-embedded-{}", std::process::id()));
        std::fs::create_dir_all(directory.join("css")).unwrap();
        std::fs::write(directory.join("css/app.css"), "edited").unwrap();
        let files = embedded(Box::leak(directory.to_str().unwrap().to_owned().into_boxed_str()));

        assert_eq!(files.read("css/app.css", true).as_deref(), Some(&b"edited"[..]));
        assert_eq!(files.read("css/app.css", false).as_deref(), Some(&b"embedded"[..]));

        // The source directory is absent on a server that only receives the binary...
        std::fs::remove_dir_all(&directory).unwrap();
        assert_eq!(files.read("css/app.css", true).as_deref(), Some(&b"embedded"[..]));
    }

    #[test]
    fn paths_cant_leave_the_directory_or_name_hidden_files() {
        let files = embedded("/nowhere");

        for path in [
            "",
            "../secret",
            "css/../app.css",
            "/etc/passwd",
            ".env",
            "css//app.css",
            "a\\b",
        ] {
            assert_eq!(files.read(path, true), None, "{path}");
            assert!(!is_plain_path(path), "{path}");
        }
    }
}
