//! Named local, S3, and read-through disks.

use super::Env;
use std::{collections::BTreeMap, path::PathBuf};

/// Filesystem definitions. Looking up a disk does not connect to a remote service.
#[derive(Debug, Clone)]
pub struct Filesystems {
    /// Default disk name.
    pub default: String,
    /// Named disks.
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
    /// Read `FILESYSTEM_DISK` and define an S3 disk from `AWS_*` settings.
    pub fn from_env(env: &Env) -> Self {
        let mut filesystems = Self {
            default: env.get("FILESYSTEM_DISK").unwrap_or_else(|| "local".into()),
            ..Self::default()
        };
        filesystems.add_disk("s3", S3Disk::from_env(env));
        filesystems
    }

    /// Define a disk.
    pub fn add_disk(&mut self, name: impl Into<String>, disk: impl Into<DiskConfig>) {
        self.disks.insert(name.into(), disk.into());
    }
}

/// A disk backend or a primary/fallback pair.
#[derive(Debug, Clone)]
pub enum DiskConfig {
    /// Capability-confined local storage.
    Local(LocalDisk),
    /// S3-compatible object storage.
    S3(S3Disk),
    /// Reads from a fallback and promotes to the primary.
    ReadThrough(ReadThroughDisk),
}

/// Local disk settings. Relative roots resolve against the application's base path.
#[derive(Debug, Clone)]
#[must_use]
pub struct LocalDisk {
    /// Root directory.
    pub root: PathBuf,
    /// HTTP mount, when local serving is enabled.
    pub mount: Option<String>,
    /// Whether unsigned downloads are permitted.
    pub public: bool,
}

impl LocalDisk {
    /// Configure a private local root.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            mount: None,
            public: false,
        }
    }
    /// Set the HTTP mount path.
    pub fn mount(mut self, mount: impl Into<String>) -> Self {
        self.mount = Some(mount.into());
        self
    }
    /// Permit unsigned downloads.
    pub fn public(mut self) -> Self {
        self.public = true;
        self
    }
}

/// Explicit S3 credentials. When absent, the AWS default credential provider chain is used.
#[derive(Clone)]
pub struct S3Credentials {
    /// Access key ID.
    pub access_key: String,
    /// Secret access key.
    pub secret_key: String,
    /// Optional session token.
    pub session_token: Option<String>,
}

impl std::fmt::Debug for S3Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("S3Credentials { .. }")
    }
}

/// S3-compatible disk configuration; no ACLs are sent.
#[derive(Debug, Clone)]
pub struct S3Disk {
    /// Bucket name.
    pub bucket: String,
    /// Signing region.
    pub region: String,
    /// Optional custom endpoint.
    pub endpoint: Option<String>,
    /// Use path-style bucket addressing.
    pub path_style: bool,
    /// Explicit credentials, or the AWS default chain.
    pub credentials: Option<S3Credentials>,
    /// Public base URL, for example a CDN URL.
    pub public_url: Option<String>,
}

impl S3Disk {
    /// Read bucket, region, endpoint, public URL, addressing, and credentials from `AWS_*` variables.
    /// Missing explicit credentials use the AWS default credential provider chain.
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

    /// Configure a bucket and region without reading the environment.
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

/// A read-through disk refers to two named disks.
#[derive(Debug, Clone)]
#[must_use]
pub struct ReadThroughDisk {
    /// Disk receiving writes and promotions.
    pub primary: String,
    /// Disk consulted only when the primary has no file.
    pub fallback: String,
    /// What a read does with a file it finds on the fallback.
    pub promotion: Promotion,
}

impl ReadThroughDisk {
    /// Configure read-through storage with best-effort promotion.
    pub fn new(primary: impl Into<String>, fallback: impl Into<String>) -> Self {
        Self {
            primary: primary.into(),
            fallback: fallback.into(),
            promotion: Promotion::BestEffort,
        }
    }
    /// Disable promotion of fallback reads.
    pub fn without_promotion(mut self) -> Self {
        self.promotion = Promotion::Disabled;
        self
    }
    /// Fail reads if promotion fails.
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
