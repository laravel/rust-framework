use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::Application;
use crate::config::filesystems::DiskConfig;
use crate::storage::{Disk, LocalFilesystem, path};

impl Application {
    /// Replace a disk with an empty one in a temporary directory of its
    /// own, for this application only, and return it to make assertions
    /// about: PHP Laravel's `Storage::fake`.
    ///
    /// ```no_run
    /// use laravel::Application;
    /// use laravel::testing::MakesHttpRequests;
    ///
    /// #[laravel::test]
    /// async fn avatars_can_be_uploaded(app: Application) {
    ///     let disk = app.fake_storage("public");
    ///
    ///     app.post("/avatar")
    ///         .attach("avatar", "me.png", &b"\x89PNG\r\n\x1a\n"[..])
    ///         .await
    ///         .assert_ok();
    ///
    ///     disk.assert_count("avatars", 1);
    /// }
    /// ```
    ///
    /// The fake keeps the disk's URL and visibility, and its files are
    /// removed with the application. Tests can run in parallel, since each
    /// fake has a directory of its own.
    ///
    /// # Panics
    ///
    /// Panics when the temporary directory can't be made.
    #[track_caller]
    pub fn fake_storage(&self, name: &str) -> FakeDisk {
        let visibility = self.config().filesystems.disks.get(name).map(DiskConfig::visibility);
        let url = self.storage().disk(name).and_then(|disk| disk.root_url());
        let filesystem = match LocalFilesystem::temporary(visibility.unwrap_or_default(), url) {
            Ok(filesystem) => filesystem,
            Err(error) => panic!("A temporary directory for the `{name}` disk can't be made: {error}"),
        };
        let root = filesystem.root().to_owned();
        let disk = Disk::new(name, Arc::new(filesystem));
        self.storage().set(disk.clone());

        FakeDisk { disk, root }
    }
}

/// A disk that replaced the application's in a test, from
/// [`Application::fake_storage`]. It's a [`Disk`], with assertions about
/// its files.
#[derive(Debug, Clone)]
pub struct FakeDisk {
    disk: Disk,
    root: PathBuf,
}

impl FakeDisk {
    /// Assert there's a file or a directory at the path.
    ///
    /// # Panics
    ///
    /// Panics when there isn't.
    #[track_caller]
    pub fn assert_exists(&self, path: &str) -> &Self {
        assert!(
            self.local(path).exists(),
            "Unable to find a file or directory at [{path}] on the `{}` disk.{}",
            self.disk.name(),
            self.listing()
        );
        self
    }

    /// Assert there's a file at the path, with the contents.
    ///
    /// # Panics
    ///
    /// Panics when there isn't, or its contents are different.
    #[track_caller]
    pub fn assert_exists_with(&self, path: &str, contents: impl AsRef<[u8]>) -> &Self {
        let Ok(actual) = std::fs::read(self.local(path)) else {
            panic!(
                "Unable to find a file at [{path}] on the `{}` disk.{}",
                self.disk.name(),
                self.listing()
            );
        };
        let expected = contents.as_ref();
        assert!(
            actual == expected,
            "The file at [{path}] on the `{}` disk doesn't have the expected contents.\nExpected: {}\nActual:   {}",
            self.disk.name(),
            String::from_utf8_lossy(expected),
            String::from_utf8_lossy(&actual),
        );
        self
    }

    /// Assert there's nothing at the path.
    ///
    /// # Panics
    ///
    /// Panics when there is.
    #[track_caller]
    pub fn assert_missing(&self, path: &str) -> &Self {
        assert!(
            !self.local(path).exists(),
            "Found an unexpected file or directory at [{path}] on the `{}` disk.",
            self.disk.name()
        );
        self
    }

    /// Assert how many files a directory has, not counting those in its
    /// directories: `""` for the root.
    ///
    /// # Panics
    ///
    /// Panics when it has another number.
    #[track_caller]
    pub fn assert_count(&self, directory: &str, count: usize) -> &Self {
        let files = files(&self.local(directory), false);
        assert!(
            files.len() == count,
            "Expected [{count}] files in [{directory}] on the `{}` disk, but found [{}].{}",
            self.disk.name(),
            files.len(),
            self.listing()
        );
        self
    }

    /// Assert a directory has no files, in it or its directories.
    ///
    /// # Panics
    ///
    /// Panics when it has some.
    #[track_caller]
    pub fn assert_directory_empty(&self, directory: &str) -> &Self {
        let files = files(&self.local(directory), true);
        assert!(
            files.is_empty(),
            "The directory [{directory}] on the `{}` disk isn't empty.{}",
            self.disk.name(),
            self.listing()
        );
        self
    }

    /// Assert the disk has no files.
    ///
    /// # Panics
    ///
    /// Panics when it has some.
    #[track_caller]
    pub fn assert_empty(&self) -> &Self {
        self.assert_directory_empty("")
    }

    /// Where a path is in the fake's directory.
    #[track_caller]
    fn local(&self, path: &str) -> PathBuf {
        match path::normalize(path) {
            Ok(path) if path.is_empty() => self.root.clone(),
            Ok(path) => self.root.join(path),
            Err(error) => panic!("{error}"),
        }
    }

    /// The disk's files, to show in a failed assertion.
    fn listing(&self) -> String {
        let files = files(&self.root, true);
        if files.is_empty() {
            return "\nThe disk is empty.".to_owned();
        }
        let mut listing = "\nThe disk has:".to_owned();
        for file in files {
            listing.push_str("\n  ");
            listing.push_str(&file);
        }
        listing
    }
}

impl Deref for FakeDisk {
    type Target = Disk;

    fn deref(&self) -> &Disk {
        &self.disk
    }
}

/// The files in a directory, by their paths from it, sorted.
fn files(directory: &Path, recursive: bool) -> Vec<String> {
    fn walk(root: &Path, directory: &Path, recursive: bool, files: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else { continue };
            let path = entry.path();
            if kind.is_file() {
                let relative = path.strip_prefix(root).unwrap_or(&path);
                files.push(relative.to_string_lossy().replace('\\', "/"));
            } else if kind.is_dir() && recursive {
                walk(root, &path, recursive, files);
            }
        }
    }

    let mut files = Vec::new();
    walk(directory, directory, recursive, &mut files);
    files.sort();
    files
}
