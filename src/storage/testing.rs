use super::{Disk, Result};
use std::ops::Deref;

/// A temporary disk with public-behavior assertions. Cloned disks keep the directory alive.
#[derive(Clone, Debug)]
pub struct FakeDisk(pub(super) Disk);

impl Deref for FakeDisk {
    type Target = Disk;
    fn deref(&self) -> &Disk {
        &self.0
    }
}

impl FakeDisk {
    /// Assert a file exists.
    ///
    /// # Panics
    /// Panics if the file is absent or the existence check fails.
    pub async fn assert_exists(&self, path: &str) {
        assert!(
            self.exists(path)
                .await
                .unwrap_or_else(|error| panic!("storage existence check for `{path}` failed: {error}")),
            "expected storage file `{path}` to exist"
        );
    }
    /// Assert a file is absent.
    ///
    /// # Panics
    /// Panics if the file exists or the existence check fails.
    pub async fn assert_missing(&self, path: &str) {
        assert!(
            self.missing(path)
                .await
                .unwrap_or_else(|error| panic!("storage existence check for `{path}` failed: {error}")),
            "expected storage file `{path}` to be missing"
        );
    }
    /// Assert exact file contents, using the default read limit.
    ///
    /// # Panics
    /// Panics on a read failure or differing contents.
    pub async fn assert_contents(&self, path: &str, expected: impl AsRef<[u8]>) {
        assert_eq!(
            self.get(path)
                .await
                .unwrap_or_else(|error| panic!("storage read of `{path}` failed: {error}"))
                .as_ref(),
            expected.as_ref(),
            "unexpected storage file contents for `{path}`"
        );
    }
}

/// Install an application-local fake before any disks are resolved.
///
/// # Errors
/// Fails for unknown disks, late installation, or temporary-directory errors.
/// # Panics
/// Panics outside an application context.
pub fn fake(name: &str) -> Result<FakeDisk> {
    super::manager().fake(name)
}
