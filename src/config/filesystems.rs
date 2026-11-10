//! The `filesystems` configuration section: named local, S3, and read-through disks.

use super::Env;
use std::{collections::BTreeMap, path::PathBuf};

/// File storage: the default disk and any number of named disks.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `default` | `FILESYSTEM_DISK` | `local` |
/// | `disks` | | `local` in `storage/app/private`, served from `/storage/private/local` to signed URLs, `public` in `storage/app/public`, served to anyone from `/storage`, and `s3`, which [`S3Disk::from_env`] reads |
///
/// Reading configuration and looking up a disk don't contact S3.
///
/// ```
/// use laravel::config::filesystems::{Filesystems, LocalDisk};
/// use laravel::config::{self, Env};
///
/// #[config::section]
/// fn filesystems(env: &Env) -> Filesystems {
///     let mut filesystems = Filesystems::from_env(env);
///
///     filesystems.add_disk("invoices", LocalDisk::new("storage/app/invoices"));
///
///     filesystems
/// }
/// ```
#[derive(Debug, Clone)]
pub struct Filesystems {
    /// The name of the disk that [`laravel::storage`](crate::storage)'s helpers use unless you name
    /// another.
    pub default: String,
    /// The disks, by name.
    pub disks: BTreeMap<String, DiskConfig>,
}

impl Default for Filesystems {
    fn default() -> Self {
        let mut config = Self {
            default: "local".into(),
            disks: BTreeMap::new(),
        };
        config.add_disk(
            "local",
            LocalDisk::new("storage/app/private").mount("/storage/private/local"),
        );
        config.add_disk(
            "public",
            LocalDisk::new("storage/app/public").mount("/storage").public(),
        );
        config
    }
}

impl Filesystems {
    /// Reads the section from the environment: the default disk from `FILESYSTEM_DISK`, and the
    /// `s3` disk from the variables [`S3Disk::from_env`] lists.
    pub fn from_env(env: &Env) -> Self {
        let mut filesystems = Self {
            default: env.get("FILESYSTEM_DISK").unwrap_or_else(|| "local".into()),
            ..Self::default()
        };
        filesystems.add_disk("s3", S3Disk::from_env(env));
        filesystems
    }

    /// Adds a named disk, replacing any disk with the same name.
    pub fn add_disk(&mut self, name: impl Into<String>, disk: impl Into<DiskConfig>) -> &mut Self {
        self.disks.insert(name.into(), disk.into());

        self
    }
}

/// Where a named disk keeps its files.
#[derive(Debug, Clone)]
pub enum DiskConfig {
    /// In a directory on the server. Paths can't reach outside the disk's root.
    Local(LocalDisk),
    /// In an S3-compatible bucket.
    S3(S3Disk),
    /// In a primary disk, reading from a fallback disk for files the primary doesn't have.
    ReadThrough(ReadThroughDisk),
}

/// A disk in a directory on the server.
///
/// A relative root resolves against the application's
/// [base path](crate::config::app::App::base_path). A disk without a mount isn't served over
/// HTTP.
///
/// ```
/// use laravel::config::filesystems::LocalDisk;
///
/// let images = LocalDisk::new("storage/app/images").mount("/images").public();
/// ```
#[derive(Debug, Clone)]
#[must_use]
pub struct LocalDisk {
    /// The directory that holds the disk's files.
    pub root: PathBuf,
    /// The URL path the application serves the disk's files from, or `None` to not serve them.
    pub mount: Option<String>,
    /// Whether anyone may download the files from the mount. When `false`, only signed temporary
    /// URLs work.
    pub public: bool,
}

impl LocalDisk {
    /// Returns a private disk in `root`, without a mount.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            mount: None,
            public: false,
        }
    }
    /// Sets the URL path where the application serves the disk's files. Each mount needs
    /// a path of its own other than `/`. The longest matching mount wins, so
    /// `/storage/private/local/invoice.pdf` belongs to a disk mounted there, not to one mounted at
    /// `/storage`. Generating a URL that would point into another disk's mount fails. Application
    /// routes take precedence over mounts.
    pub fn mount(mut self, mount: impl Into<String>) -> Self {
        self.mount = Some(mount.into());
        self
    }
    /// Lets anyone download the disk's files from its mount, without a signed URL.
    pub fn public(mut self) -> Self {
        self.public = true;
        self
    }
}

/// The credentials an S3 disk signs its requests with. Debug output never includes them.
///
/// A disk without credentials uses the AWS SDK's default credential chain, such as an
/// instance role.
#[derive(Clone)]
pub struct S3Credentials {
    /// The access key ID, from `AWS_ACCESS_KEY_ID`.
    pub access_key: String,
    /// The secret access key, from `AWS_SECRET_ACCESS_KEY`.
    pub secret_key: String,
    /// The session token for temporary credentials, from `AWS_SESSION_TOKEN`.
    pub session_token: Option<String>,
}

impl std::fmt::Debug for S3Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("S3Credentials { .. }")
    }
}

/// A disk in an S3-compatible bucket.
///
/// Requests send no ACL, so the bucket's policy decides who may download its files.
///
/// ```
/// use laravel::config::filesystems::S3Disk;
///
/// let mut documents = S3Disk::new("acme-documents", "eu-west-1");
/// documents.public_url = Some("https://documents.example.com".into());
/// ```
#[derive(Debug, Clone)]
pub struct S3Disk {
    /// The bucket's name, from `AWS_BUCKET`. Looking up the disk fails when it's empty.
    pub bucket: String,
    /// The region that requests are signed for, from `AWS_DEFAULT_REGION`.
    pub region: String,
    /// The endpoint of an S3-compatible service other than AWS, from `AWS_ENDPOINT`.
    pub endpoint: Option<String>,
    /// Whether URLs put the bucket in the path rather than the host, as some S3-compatible services
    /// need, from `AWS_USE_PATH_STYLE_ENDPOINT`.
    pub path_style: bool,
    /// The credentials to sign requests with, or `None` for the AWS SDK's default credential chain.
    pub credentials: Option<S3Credentials>,
    /// The start of the disk's public URLs, such as a CDN's URL, from `AWS_URL`.
    pub public_url: Option<String>,
}

impl S3Disk {
    /// Reads the disk from the environment. Without both an access key ID and a secret access key,
    /// the disk uses the AWS SDK's default credential chain.
    ///
    /// It reads `AWS_BUCKET`, `AWS_DEFAULT_REGION`, `AWS_ENDPOINT`, `AWS_URL`,
    /// `AWS_USE_PATH_STYLE_ENDPOINT`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, and
    /// `AWS_SESSION_TOKEN`. The region defaults to `us-east-1`. Looking up the disk fails when the
    /// bucket name is empty.
    pub fn from_env(env: &Env) -> Self {
        let mut disk = Self::new(
            env.get::<String>("AWS_BUCKET").unwrap_or_default(),
            env.get::<String>("AWS_DEFAULT_REGION")
                .unwrap_or_else(|| "us-east-1".into()),
        );
        disk.endpoint = env.get("AWS_ENDPOINT");
        disk.public_url = env.get("AWS_URL");
        disk.path_style = env.get("AWS_USE_PATH_STYLE_ENDPOINT").unwrap_or(false);
        if let (Some(access_key), Some(secret_key)) = (env.get("AWS_ACCESS_KEY_ID"), env.get("AWS_SECRET_ACCESS_KEY")) {
            disk.credentials = Some(S3Credentials {
                access_key,
                secret_key,
                session_token: env.get("AWS_SESSION_TOKEN"),
            });
        }
        disk
    }

    /// Returns a disk for this bucket and region, without reading the environment.
    pub fn new(bucket: impl Into<String>, region: impl Into<String>) -> Self {
        Self {
            bucket: bucket.into(),
            region: region.into(),
            endpoint: None,
            path_style: false,
            credentials: None,
            public_url: None,
        }
    }
}

/// A disk that reads from a fallback disk while you move files to a primary disk.
///
/// Reads try the primary first. Writes go to the primary, and deletes remove the file from both.
/// When a read finds the file on the fallback, [`promotion`](Self::promotion) decides whether it
/// copies the file to the primary.
///
/// ```
/// use laravel::config::filesystems::ReadThroughDisk;
///
/// let uploads = ReadThroughDisk::new("s3", "local");
/// ```
#[derive(Debug, Clone)]
#[must_use]
pub struct ReadThroughDisk {
    /// The name of the disk that receives writes and promoted files.
    pub primary: String,
    /// The name of the disk that reads use when the primary doesn't have the file.
    pub fallback: String,
    /// What a read does with a file it finds on the fallback.
    pub promotion: Promotion,
}

impl ReadThroughDisk {
    /// Returns a read-through disk over two named disks, with [`Promotion::BestEffort`].
    pub fn new(primary: impl Into<String>, fallback: impl Into<String>) -> Self {
        Self {
            primary: primary.into(),
            fallback: fallback.into(),
            promotion: Promotion::BestEffort,
        }
    }
    /// Leaves files read from the fallback where they are, with [`Promotion::Disabled`].
    pub fn without_promotion(mut self) -> Self {
        self.promotion = Promotion::Disabled;
        self
    }
    /// Fails a read when copying the file to the primary fails, with [`Promotion::Required`].
    pub fn throw_on_promotion_failure(mut self) -> Self {
        self.promotion = Promotion::Required;
        self
    }
}

/// Whether a read-through disk copies a file it reads from its fallback to its primary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Promotion {
    /// Serve the fallback's file without copying it.
    Disabled,
    /// Copy the file. If the copy fails, report the error and serve the file anyway.
    #[default]
    BestEffort,
    /// Copy the file, and fail the read if the copy fails.
    Required,
}

impl From<LocalDisk> for DiskConfig {
    fn from(value: LocalDisk) -> Self {
        Self::Local(value)
    }
}
impl From<S3Disk> for DiskConfig {
    fn from(value: S3Disk) -> Self {
        Self::S3(value)
    }
}
impl From<ReadThroughDisk> for DiskConfig {
    fn from(value: ReadThroughDisk) -> Self {
        Self::ReadThrough(value)
    }
}
