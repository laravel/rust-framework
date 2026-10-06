//! The `filesystems` configuration section.

use std::path::PathBuf;

use indexmap::IndexMap;

use super::{App, Env};
use crate::storage::Visibility;

/// File storage: the application's [disks](crate::storage), and the links
/// `storage:link` makes to them.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `default` | `FILESYSTEM_DISK` | `local` |
/// | `disks` | | `local` and `public`, below |
/// | `links` | | `public/storage` to `storage/app/public` |
///
/// | Disk | Root | URL | Visibility |
/// | --- | --- | --- | --- |
/// | `local` | `storage/app/private` | none | private |
/// | `public` | `storage/app/public` | `APP_URL` and `/storage` | public |
///
/// Add a disk in a config file:
///
/// ```
/// use laravel::config::filesystems::{Filesystems, LocalDisk};
/// use laravel::config::{Config, Env};
///
/// pub fn configure(config: &mut Config, env: &Env) {
///     config.filesystems.disks.insert("backups".into(), LocalDisk::new("storage/backups"));
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filesystems {
    /// The disk [`storage::default_disk`](crate::storage::default_disk) is,
    /// and uploads are [stored](crate::http::UploadedFile::store) on.
    pub default: String,
    /// The disks on the local filesystem, by name. Packages add disks kept
    /// elsewhere in their [`disks`](crate::foundation::ServiceProvider::disks) hook.
    pub disks: IndexMap<String, LocalDisk>,
    /// The links `storage:link` makes, from where the link is to where it
    /// leads, in the application's [base path](App::base_path) unless absolute.
    pub links: IndexMap<PathBuf, PathBuf>,
}

impl Default for Filesystems {
    fn default() -> Self {
        Self::with_url(&App::default().url)
    }
}

impl Filesystems {
    /// Read the section from the environment, over its defaults.
    pub fn from_env(env: &Env) -> Self {
        let mut filesystems = env
            .get::<String>("APP_URL")
            .map_or_else(Self::default, |url| Self::with_url(&url));
        if let Some(disk) = env.get("FILESYSTEM_DISK") {
            filesystems.default = disk;
        }
        filesystems
    }

    /// The defaults, for an application at the URL.
    fn with_url(app_url: &str) -> Self {
        Self {
            default: "local".to_owned(),
            disks: IndexMap::from([
                ("local".to_owned(), LocalDisk::new("storage/app/private")),
                (
                    "public".to_owned(),
                    LocalDisk::new("storage/app/public")
                        .url(format!("{}/storage", app_url.trim_end_matches('/')))
                        .visibility(Visibility::Public),
                ),
            ]),
            links: IndexMap::from([(PathBuf::from("public/storage"), PathBuf::from("storage/app/public"))]),
        }
    }
}

/// A disk on the local filesystem: PHP Laravel's `local` driver.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LocalDisk {
    /// The directory the disk's files are in, in the application's
    /// [base path](App::base_path) unless absolute. It's made when the
    /// first file is written.
    pub root: PathBuf,
    /// The URL the disk's files are served at, such as with a link from
    /// `public/storage`, for [`Disk::url`](crate::storage::Disk::url).
    pub url: Option<String>,
    /// Whether the disk's files and directories are public or private.
    pub visibility: Visibility,
}

impl LocalDisk {
    /// A private disk in the directory, without a URL.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            url: None,
            visibility: Visibility::Private,
        }
    }

    /// The URL the disk's files are served at.
    #[must_use]
    pub fn url(mut self, url: impl Into<String>) -> Self {
        self.url = Some(url.into());
        self
    }

    /// Whether the disk's files are public or private.
    #[must_use]
    pub fn visibility(mut self, visibility: Visibility) -> Self {
        self.visibility = visibility;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_public_disk_is_at_the_application_url() {
        let filesystems = Filesystems::from_env(&Env::from_iter([("APP_URL", "https://example.com/")]));

        assert_eq!(
            filesystems.disks["public"].url.as_deref(),
            Some("https://example.com/storage")
        );
    }

    #[test]
    fn the_default_disk_is_read_from_the_environment() {
        let filesystems = Filesystems::from_env(&Env::from_iter([("FILESYSTEM_DISK", "public")]));

        assert_eq!(filesystems.default, "public");
        assert_eq!(Filesystems::default().default, "local");
    }
}
