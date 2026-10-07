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
/// | `disks` | | `local` and `public`, below, and `s3` with the `s3` feature |
/// | `links` | | `public/storage` to `storage/app/public` |
///
/// | Disk | Where | URL | Visibility |
/// | --- | --- | --- | --- |
/// | `local` | `storage/app/private` | none | private |
/// | `public` | `storage/app/public` | `APP_URL` and `/storage` | public |
/// | `s3` | the `AWS_BUCKET` bucket: see `S3Disk::from_env` | `AWS_URL` | private |
///
/// Add a disk in a config file:
///
/// ```
/// use laravel::config::filesystems::LocalDisk;
/// use laravel::config::{Config, Env};
///
/// pub fn configure(config: &mut Config, env: &Env) {
///     config.filesystems.disks.insert("backups".into(), LocalDisk::new("storage/backups").into());
/// }
/// ```
///
/// With the `s3` feature, the buckets [Laravel Cloud](https://cloud.laravel.com)
/// attaches to an environment are disks too, by the names they're given
/// there, and the one marked as the default is the default disk unless
/// `FILESYSTEM_DISK` names another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filesystems {
    /// The disk [`storage::default_disk`](crate::storage::default_disk) is,
    /// and uploads are [stored](crate::http::UploadedFile::store) on.
    pub default: String,
    /// The disks, by name. Packages add disks of other kinds in their
    /// [`disks`](crate::foundation::ServiceProvider::disks) hook.
    pub disks: IndexMap<String, DiskConfig>,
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
        #[cfg(feature = "s3")]
        {
            filesystems.disks.insert("s3".to_owned(), S3Disk::from_env(env).into());
            if let Some(default) = cloud::add_disks(&mut filesystems.disks, env) {
                filesystems.default = default;
            }
        }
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
                ("local".to_owned(), LocalDisk::new("storage/app/private").into()),
                (
                    "public".to_owned(),
                    LocalDisk::new("storage/app/public")
                        .url(format!("{}/storage", app_url.trim_end_matches('/')))
                        .visibility(Visibility::Public)
                        .into(),
                ),
                #[cfg(feature = "s3")]
                ("s3".to_owned(), S3Disk::default().into()),
            ]),
            links: IndexMap::from([(PathBuf::from("public/storage"), PathBuf::from("storage/app/public"))]),
        }
    }
}

/// A disk in [`config.filesystems.disks`](Filesystems::disks), by where it
/// keeps its files: PHP Laravel's `driver`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DiskConfig {
    /// On the local filesystem.
    Local(LocalDisk),
    /// In an S3-compatible bucket.
    #[cfg(feature = "s3")]
    S3(S3Disk),
}

impl DiskConfig {
    /// The URL the disk's files are served at, if it's set.
    pub fn url(&self) -> Option<&str> {
        match self {
            Self::Local(disk) => disk.url.as_deref(),
            #[cfg(feature = "s3")]
            Self::S3(disk) => disk.url.as_deref(),
        }
    }

    /// Whether the disk's files are public or private.
    pub fn visibility(&self) -> Visibility {
        match self {
            Self::Local(disk) => disk.visibility,
            #[cfg(feature = "s3")]
            Self::S3(disk) => disk.visibility,
        }
    }
}

impl From<LocalDisk> for DiskConfig {
    fn from(disk: LocalDisk) -> Self {
        Self::Local(disk)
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

#[cfg(feature = "s3")]
pub use self::s3::S3Disk;

#[cfg(feature = "s3")]
mod s3 {
    use std::fmt;

    use super::{DiskConfig, Env, Visibility};

    /// A disk in a bucket on Amazon S3 or a service compatible with it, such
    /// as Cloudflare R2, MinIO or a [Laravel Cloud](https://cloud.laravel.com)
    /// bucket: PHP Laravel's `s3` driver. Needs the `s3` feature.
    ///
    /// ```
    /// use laravel::config::filesystems::S3Disk;
    /// use laravel::config::{Config, Env};
    /// use laravel::storage::Visibility;
    ///
    /// pub fn configure(config: &mut Config, env: &Env) {
    ///     config.filesystems.disks.insert(
    ///         "media".into(),
    ///         S3Disk::new("acme-media")
    ///             .region("eu-west-1")
    ///             .url("https://media.example.com")
    ///             .visibility(Visibility::Public)
    ///             .into(),
    ///     );
    /// }
    /// ```
    ///
    /// The bucket decides who may read its files: anyone, through their
    /// [URL](crate::storage::Disk::url), for a public bucket, and only those
    /// given a [temporary URL](crate::storage::Disk::temporary_url) for a
    /// private one. The disk's `visibility` says which its bucket is. Files
    /// have a visibility of their own only with [`acl`](Self::acl).
    ///
    /// Without a `key` and `secret`, credentials come from the AWS SDK's
    /// default chain: its environment variables, profile files, a web
    /// identity token, or a container's or EC2 instance's role. Profiles
    /// may use `credential_process`, but not SSO.
    #[derive(Clone, PartialEq, Eq)]
    #[non_exhaustive]
    pub struct S3Disk {
        /// The access key ID.
        pub key: Option<String>,
        /// The secret access key, which `Debug` doesn't show.
        pub secret: Option<String>,
        /// The bucket's region, such as `us-east-1`, or `auto` for R2.
        pub region: String,
        /// The bucket.
        pub bucket: String,
        /// The URL the bucket's files are served at, such as a CDN's or a
        /// public bucket's, for [`Disk::url`](crate::storage::Disk::url).
        /// Without one, URLs are the bucket's own, at its endpoint.
        pub url: Option<String>,
        /// The endpoint of a service other than Amazon S3, such as
        /// `https://<account>.r2.cloudflarestorage.com` or
        /// `http://localhost:9000`.
        pub endpoint: Option<String>,
        /// Whether the bucket is in the endpoint's path, as
        /// `endpoint/bucket/key`, rather than its host, as
        /// `bucket.endpoint/key`. MinIO usually needs it.
        pub use_path_style_endpoint: bool,
        /// A directory in the bucket to keep the disk's files in, such as
        /// `tenants/1`, or `""` for the whole bucket.
        pub root: String,
        /// Whether the bucket's files are public or private.
        pub visibility: Visibility,
        /// Whether files have a visibility of their own, kept in their ACLs:
        /// see [`acl`](Self::acl).
        pub acl: bool,
    }

    impl Default for S3Disk {
        fn default() -> Self {
            Self::new("")
        }
    }

    impl S3Disk {
        /// A private disk in the bucket, in `us-east-1`, with credentials
        /// from the AWS SDK's default chain.
        pub fn new(bucket: impl Into<String>) -> Self {
            Self {
                key: None,
                secret: None,
                region: "us-east-1".to_owned(),
                bucket: bucket.into(),
                url: None,
                endpoint: None,
                use_path_style_endpoint: false,
                root: String::new(),
                visibility: Visibility::Private,
                acl: false,
            }
        }

        /// PHP Laravel's `s3` disk, from the same variables:
        ///
        /// | Field | Variable | Default |
        /// | --- | --- | --- |
        /// | `key` | `AWS_ACCESS_KEY_ID` | the default chain's |
        /// | `secret` | `AWS_SECRET_ACCESS_KEY` | the default chain's |
        /// | `region` | `AWS_DEFAULT_REGION`, or `AWS_REGION` | `us-east-1` |
        /// | `bucket` | `AWS_BUCKET` | none |
        /// | `url` | `AWS_URL` | none |
        /// | `endpoint` | `AWS_ENDPOINT`, or `AWS_ENDPOINT_URL` | Amazon S3 |
        /// | `use_path_style_endpoint` | `AWS_USE_PATH_STYLE_ENDPOINT` | `false` |
        ///
        /// `AWS_REGION` and `AWS_ENDPOINT_URL` are the AWS SDKs' names, which
        /// Laravel Cloud sets for applications that aren't PHP.
        pub fn from_env(env: &Env) -> Self {
            let default = Self::default();

            Self {
                key: env.get("AWS_ACCESS_KEY_ID"),
                secret: env.get("AWS_SECRET_ACCESS_KEY"),
                region: env
                    .get("AWS_DEFAULT_REGION")
                    .or_else(|| env.get("AWS_REGION"))
                    .unwrap_or(default.region),
                bucket: env.get("AWS_BUCKET").unwrap_or_default(),
                url: env.get("AWS_URL"),
                endpoint: env.get("AWS_ENDPOINT").or_else(|| env.get("AWS_ENDPOINT_URL")),
                use_path_style_endpoint: env.get("AWS_USE_PATH_STYLE_ENDPOINT").unwrap_or(false),
                ..default
            }
        }

        /// The access key ID and secret access key.
        #[must_use]
        pub fn credentials(mut self, key: impl Into<String>, secret: impl Into<String>) -> Self {
            self.key = Some(key.into());
            self.secret = Some(secret.into());
            self
        }

        /// The bucket's region.
        #[must_use]
        pub fn region(mut self, region: impl Into<String>) -> Self {
            self.region = region.into();
            self
        }

        /// The URL the bucket's files are served at.
        #[must_use]
        pub fn url(mut self, url: impl Into<String>) -> Self {
            self.url = Some(url.into());
            self
        }

        /// The endpoint of a service other than Amazon S3.
        #[must_use]
        pub fn endpoint(mut self, endpoint: impl Into<String>) -> Self {
            self.endpoint = Some(endpoint.into());
            self
        }

        /// Put the bucket in the endpoint's path rather than its host.
        #[must_use]
        pub fn use_path_style_endpoint(mut self, path_style: bool) -> Self {
            self.use_path_style_endpoint = path_style;
            self
        }

        /// Keep the disk's files in a directory in the bucket.
        #[must_use]
        pub fn root(mut self, root: impl Into<String>) -> Self {
            self.root = root.into();
            self
        }

        /// Whether the bucket's files are public or private.
        #[must_use]
        pub fn visibility(mut self, visibility: Visibility) -> Self {
            self.visibility = visibility;
            self
        }

        /// Give each file a visibility of its own, kept in its ACL, as PHP
        /// Laravel does: files are written with the disk's visibility, and
        /// [`set_visibility`](crate::storage::Disk::set_visibility) changes
        /// one's. Only for buckets that have ACLs. Laravel Cloud's buckets
        /// don't, since Cloudflare R2 has none, and neither do Amazon S3
        /// buckets made since April 2023, unless their ACLs were enabled.
        ///
        /// Without ACLs, the default, every file has the disk's visibility,
        /// and giving one another is an error.
        #[must_use]
        pub fn acl(mut self, acl: bool) -> Self {
            self.acl = acl;
            self
        }
    }

    impl From<S3Disk> for DiskConfig {
        fn from(disk: S3Disk) -> Self {
            Self::S3(disk)
        }
    }

    /// The secret isn't shown.
    impl fmt::Debug for S3Disk {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("S3Disk")
                .field("key", &self.key)
                .field("secret", &self.secret.as_ref().map(|_| "[redacted]"))
                .field("region", &self.region)
                .field("bucket", &self.bucket)
                .field("url", &self.url)
                .field("endpoint", &self.endpoint)
                .field("use_path_style_endpoint", &self.use_path_style_endpoint)
                .field("root", &self.root)
                .field("visibility", &self.visibility)
                .field("acl", &self.acl)
                .finish()
        }
    }
}

/// The buckets Laravel Cloud attaches to an environment.
#[cfg(feature = "s3")]
mod cloud {
    use indexmap::IndexMap;
    use serde::Deserialize;

    use super::{DiskConfig, Env, S3Disk, Visibility};

    const VARIABLE: &str = "LARAVEL_CLOUD_DISK_CONFIG";

    /// A bucket, as Laravel Cloud describes it, or a directory in another disk.
    #[derive(Deserialize)]
    struct CloudDisk {
        disk: String,
        access_key_id: Option<String>,
        access_key_secret: Option<String>,
        bucket: Option<String>,
        url: Option<String>,
        endpoint: Option<String>,
        region: Option<String>,
        is_default: Option<bool>,
        scoped_disk: Option<String>,
        prefix: Option<String>,
    }

    /// Add the disks `LARAVEL_CLOUD_DISK_CONFIG` lists, as PHP Laravel's
    /// `CloudBootstrapper` does, and return the one that's the default.
    pub(super) fn add_disks(disks: &mut IndexMap<String, DiskConfig>, env: &Env) -> Option<String> {
        let json = env.get::<String>(VARIABLE)?;
        // Serde's errors can quote the value they're about, which may be a secret.
        let cloud: Vec<CloudDisk> = match serde_json::from_str(&json) {
            Ok(cloud) => cloud,
            Err(error) => {
                env.invalid(
                    VARIABLE,
                    format!(
                        "it isn't a list of disks in JSON, at line {}, column {}",
                        error.line(),
                        error.column()
                    ),
                );
                return None;
            }
        };

        let (scoped, buckets): (Vec<_>, Vec<_>) = cloud.into_iter().partition(|disk| disk.scoped_disk.is_some());
        let mut default = None;
        for disk in buckets {
            // Only public buckets have a URL.
            let visibility = match disk.url {
                Some(_) => Visibility::Public,
                None => Visibility::Private,
            };
            let s3 = S3Disk {
                key: disk.access_key_id,
                secret: disk.access_key_secret,
                region: disk.region.unwrap_or_else(|| "auto".to_owned()),
                bucket: disk.bucket.unwrap_or_default(),
                url: disk.url,
                endpoint: disk.endpoint,
                visibility,
                ..S3Disk::default()
            };
            disks.insert(disk.disk.clone(), s3.into());
            if disk.is_default == Some(true) {
                default = Some(disk.disk);
            }
        }
        for disk in scoped {
            let parent = disk.scoped_disk.as_deref().and_then(|parent| disks.get(parent));
            let prefix = crate::storage::path::normalize(disk.prefix.as_deref().unwrap_or_default());
            let scoped = match (parent.cloned(), prefix) {
                (Some(DiskConfig::Local(mut local)), Ok(prefix)) => {
                    local.root.push(prefix);
                    DiskConfig::Local(local)
                }
                (Some(DiskConfig::S3(mut s3)), Ok(prefix)) => {
                    s3.root = crate::storage::path::join(s3.root.trim_matches('/'), &prefix);
                    DiskConfig::S3(s3)
                }
                (None, _) => {
                    let message = format!("the `{}` disk is in a disk that doesn't exist", disk.disk);
                    env.invalid(VARIABLE, message);
                    continue;
                }
                (_, Err(error)) => {
                    env.invalid(
                        VARIABLE,
                        format!("the `{}` disk's prefix is invalid: {error}", disk.disk),
                    );
                    continue;
                }
            };
            disks.insert(disk.disk.clone(), scoped);
            if disk.is_default == Some(true) {
                default = Some(disk.disk);
            }
        }
        default
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_public_disk_is_at_the_application_url() {
        let filesystems = Filesystems::from_env(&Env::from_iter([("APP_URL", "https://example.com/")]));

        assert_eq!(filesystems.disks["public"].url(), Some("https://example.com/storage"));
    }

    #[test]
    fn the_default_disk_is_read_from_the_environment() {
        let filesystems = Filesystems::from_env(&Env::from_iter([("FILESYSTEM_DISK", "public")]));

        assert_eq!(filesystems.default, "public");
        assert_eq!(Filesystems::default().default, "local");
    }

    #[cfg(feature = "s3")]
    mod s3 {
        use super::*;

        fn s3(filesystems: &Filesystems, name: &str) -> S3Disk {
            match &filesystems.disks[name] {
                DiskConfig::S3(disk) => disk.clone(),
                disk => panic!("`{name}` isn't an S3 disk: {disk:?}"),
            }
        }

        #[test]
        fn the_s3_disk_is_read_from_laravel_classic_variables() {
            let env = Env::from_iter([
                ("AWS_ACCESS_KEY_ID", "AKIA123"),
                ("AWS_SECRET_ACCESS_KEY", "shh"),
                ("AWS_DEFAULT_REGION", "eu-west-1"),
                ("AWS_BUCKET", "acme"),
                ("AWS_URL", "https://cdn.example.com"),
                ("AWS_ENDPOINT", "http://localhost:9000"),
                ("AWS_USE_PATH_STYLE_ENDPOINT", "true"),
            ]);
            let disk = s3(&Filesystems::from_env(&env), "s3");

            assert_eq!(disk.key.as_deref(), Some("AKIA123"));
            assert_eq!(disk.secret.as_deref(), Some("shh"));
            assert_eq!(disk.region, "eu-west-1");
            assert_eq!(disk.bucket, "acme");
            assert_eq!(disk.url.as_deref(), Some("https://cdn.example.com"));
            assert_eq!(disk.endpoint.as_deref(), Some("http://localhost:9000"));
            assert!(disk.use_path_style_endpoint);
            assert_eq!(disk.visibility, Visibility::Private);
            assert!(!disk.acl);
            assert!(env.validate().is_ok());
        }

        #[test]
        fn the_s3_disk_falls_back_to_the_sdk_variables() {
            let env = Env::from_iter([
                ("AWS_REGION", "auto"),
                ("AWS_ENDPOINT_URL", "https://account.r2.cloudflarestorage.com"),
                ("AWS_BUCKET", "acme"),
            ]);
            let disk = s3(&Filesystems::from_env(&env), "s3");

            assert_eq!(disk.region, "auto");
            assert_eq!(
                disk.endpoint.as_deref(),
                Some("https://account.r2.cloudflarestorage.com")
            );
            assert_eq!(disk.key, None);

            let disk = s3(&Filesystems::default(), "s3");
            assert_eq!(disk.region, "us-east-1");
            assert_eq!(disk.bucket, "");
        }

        #[test]
        fn debug_hides_the_secret() {
            let disk = S3Disk::new("acme").credentials("AKIA123", "very-secret");
            let debug = format!("{disk:?}");

            assert!(!debug.contains("very-secret"), "{debug}");
            assert!(debug.contains("[redacted]"), "{debug}");
        }

        const CLOUD: &str = r#"[
            {"disk": "media", "access_key_id": "key-1", "access_key_secret": "secret-1", "bucket": "media-bucket",
             "url": "https://media.example.r2.dev", "endpoint": "https://account.r2.cloudflarestorage.com",
             "is_default": true},
            {"disk": "private", "access_key_id": "key-2", "access_key_secret": "secret-2", "bucket": "private-bucket",
             "url": null, "endpoint": "https://account.r2.cloudflarestorage.com", "is_default": false},
            {"disk": "tenants", "scoped_disk": "private", "prefix": "tenants/1/"}
        ]"#;

        #[test]
        fn laravel_cloud_buckets_are_disks() {
            let env = Env::from_iter([("LARAVEL_CLOUD_DISK_CONFIG", CLOUD)]);
            let filesystems = Filesystems::from_env(&env);

            assert_eq!(filesystems.default, "media");

            let media = s3(&filesystems, "media");
            assert_eq!(media.bucket, "media-bucket");
            assert_eq!(media.key.as_deref(), Some("key-1"));
            assert_eq!(media.secret.as_deref(), Some("secret-1"));
            assert_eq!(media.region, "auto");
            assert_eq!(
                media.endpoint.as_deref(),
                Some("https://account.r2.cloudflarestorage.com")
            );
            assert_eq!(media.url.as_deref(), Some("https://media.example.r2.dev"));
            assert!(!media.use_path_style_endpoint);
            assert_eq!(media.visibility, Visibility::Public);

            let private = s3(&filesystems, "private");
            assert_eq!(private.visibility, Visibility::Private);
            assert_eq!(private.url, None);

            let tenants = s3(&filesystems, "tenants");
            assert_eq!(tenants.bucket, "private-bucket");
            assert_eq!(tenants.root, "tenants/1");
            assert!(env.validate().is_ok());
        }

        #[test]
        fn filesystem_disk_wins_over_laravel_clouds_default() {
            let env = Env::from_iter([("LARAVEL_CLOUD_DISK_CONFIG", CLOUD), ("FILESYSTEM_DISK", "local")]);

            assert_eq!(Filesystems::from_env(&env).default, "local");
        }

        #[test]
        fn invalid_laravel_cloud_config_is_reported_without_its_secrets() {
            let env = Env::from_iter([(
                "LARAVEL_CLOUD_DISK_CONFIG",
                r#"[{"disk": "media", "access_key_secret": "very-secret", "is_default": "very-secret"}]"#,
            )]);
            let filesystems = Filesystems::from_env(&env);

            assert_eq!(filesystems.default, "local");
            let error = env.validate().unwrap_err().to_string();
            assert!(error.contains("LARAVEL_CLOUD_DISK_CONFIG"), "{error}");
            assert!(!error.contains("very-secret"), "{error}");
        }
    }
}
