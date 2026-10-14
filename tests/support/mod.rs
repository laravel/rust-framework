//! Fixtures the integration tests share.

#![allow(dead_code, reason = "each test file uses what it needs")]

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use laravel::Application;

/// A temporary directory of a test's own, removed when it's dropped.
///
/// Tests run in parallel, so each directory is unique to the call, not
/// just to the process or the test's name.
#[derive(Debug)]
pub struct TempDir(PathBuf);

impl TempDir {
    /// An empty directory, named for what it's for.
    pub fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);

        let path = std::env::temp_dir().join(format!(
            "laravel-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("the directory should be created");

        Self(path)
    }

    /// A directory holding the given files, by path and contents.
    pub fn with_files(name: &str, files: &[(&str, &str)]) -> Self {
        let directory = Self::new(name);
        for (path, contents) in files {
            directory.write(path, contents);
        }
        directory
    }

    /// Write a file in the directory, creating its parents.
    pub fn write(&self, path: &str, contents: &str) {
        let path = self.0.join(path);
        std::fs::create_dir_all(path.parent().expect("a file's directory")).expect("the directory should be created");
        std::fs::write(path, contents).expect("the file should be written");
    }
}

impl Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An application with a temporary directory that lives as long as it does,
/// such as its base path.
pub struct WithDir {
    app: Application,
    _directory: TempDir,
}

impl WithDir {
    pub fn new(app: Application, directory: TempDir) -> Self {
        Self {
            app,
            _directory: directory,
        }
    }
}

impl Deref for WithDir {
    type Target = Application;

    fn deref(&self) -> &Application {
        &self.app
    }
}

/// Field errors from validating input directly, for asserting on them.
pub trait Invalid {
    /// The field errors, panicking on an operational failure.
    fn invalid(&self) -> &laravel::validation::InvalidInput;
}

impl Invalid for laravel::validation::ValidationError {
    fn invalid(&self) -> &laravel::validation::InvalidInput {
        match self {
            Self::Invalid(errors) => errors,
            Self::Failed(error) => panic!("validation failed operationally: {error}"),
        }
    }
}

/// A cookie's value as the browser receives it: encrypted, unless the
/// cookie is excepted.
pub fn received_cookie(response: &laravel::testing::TestResponse, name: &str) -> Option<String> {
    response
        .headers()
        .get_all(laravel::http::header::SET_COOKIE)
        .iter()
        .filter_map(|value| cookie::Cookie::parse_encoded(value.to_str().ok()?).ok())
        .find(|cookie| cookie.name() == name)
        .map(|cookie| cookie.value().to_owned())
}
