//! The `app` configuration section.

use std::convert::Infallible;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use super::Env;
use crate::crypt::Cipher;

/// The application: its name, environment, URL and encryption key.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `name` | `APP_NAME` | `Laravel` |
/// | `env` | `APP_ENV` | `production` |
/// | `debug` | `APP_DEBUG` | `false` |
/// | `url` | `APP_URL` | `http://localhost` |
/// | `timezone` | `APP_TIMEZONE` | `UTC` |
/// | `key` | `APP_KEY` | none: run `key:generate` |
/// | `previous_keys` | `APP_PREVIOUS_KEYS` (comma-separated) | none |
/// | `cipher` | `APP_CIPHER` | `AES-256-CBC` |
/// | `signed_url_ignore` | `APP_SIGNED_URL_IGNORE` (comma-separated) | none |
/// | `base_path` | `APP_BASE_PATH` | `.`, the working directory |
/// | `laravel_cloud` | `LARAVEL_CLOUD`, set by Laravel Cloud | `false` |
#[derive(Clone, PartialEq, Eq)]
pub struct App {
    /// The application name.
    pub name: String,
    /// The environment it runs in, such as local or production.
    pub env: Environment,
    /// Whether to show detailed error pages. Never enable this in production.
    pub debug: bool,
    /// The URL the application is served at, for URLs built outside of a request.
    pub url: String,
    /// The timezone dates are shown in, such as by views' `date` filter.
    pub timezone: Timezone,
    /// The encryption key, such as `base64:...`.
    pub key: Option<String>,
    /// Keys that encrypted values may still be decrypted with, after rotating `key`.
    pub previous_keys: Vec<String>,
    /// The encryption cipher.
    pub cipher: Cipher,
    /// Query parameters every [signed URL](crate::url::signed_route) may have
    /// added or changed, such as the `utm_source` an email service adds to
    /// links. PHP Laravel's `ValidateSignature::except()`.
    pub signed_url_ignore: Vec<String>,
    /// The application's root directory, which its `public`, `storage`
    /// and `resources` directories, and relative paths given to
    /// [`File`](crate::http::File), are in. Set it when the application
    /// isn't started from its root, such as by a process manager.
    pub base_path: PathBuf,
    /// Whether the application runs on [Laravel Cloud](https://cloud.laravel.com),
    /// which sets `LARAVEL_CLOUD=1`: PHP Laravel's `laravel_cloud()`. Its
    /// load balancers are trusted as proxies unless the application says
    /// which to trust.
    pub laravel_cloud: bool,
}

impl Default for App {
    fn default() -> Self {
        Self {
            name: "Laravel".to_owned(),
            env: Environment::Production,
            debug: false,
            url: "http://localhost".to_owned(),
            timezone: Timezone::utc(),
            key: None,
            previous_keys: Vec::new(),
            cipher: Cipher::default(),
            signed_url_ignore: Vec::new(),
            base_path: PathBuf::from("."),
            laravel_cloud: false,
        }
    }
}

impl App {
    /// Read the section from the environment, over its defaults.
    pub fn from_env(env: &Env) -> Self {
        let default = Self::default();

        Self {
            name: env.get("APP_NAME").unwrap_or(default.name),
            env: env.get("APP_ENV").unwrap_or(default.env),
            debug: env.get("APP_DEBUG").unwrap_or(default.debug),
            url: env
                .get::<String>("APP_URL")
                .map_or(default.url, |url| url.trim_end_matches('/').to_owned()),
            timezone: env.get("APP_TIMEZONE").unwrap_or(default.timezone),
            key: env.get("APP_KEY").or(default.key),
            previous_keys: env
                .get::<String>("APP_PREVIOUS_KEYS")
                .map_or(default.previous_keys, |keys| list(&keys)),
            cipher: env.get("APP_CIPHER").unwrap_or(default.cipher),
            signed_url_ignore: env
                .get::<String>("APP_SIGNED_URL_IGNORE")
                .map_or(default.signed_url_ignore, |parameters| list(&parameters)),
            base_path: env.get("APP_BASE_PATH").unwrap_or(default.base_path),
            laravel_cloud: on_laravel_cloud(env),
        }
    }

    /// A path in the `storage` directory: `storage_path("app/invoices")`.
    pub fn storage_path(&self, path: impl AsRef<Path>) -> PathBuf {
        self.base_path.join("storage").join(path)
    }

    /// A path in the `public` directory, whose files are served as-is.
    pub fn public_path(&self, path: impl AsRef<Path>) -> PathBuf {
        self.base_path.join("public").join(path)
    }

    /// A path in the `resources` directory, such as a view.
    pub fn resource_path(&self, path: impl AsRef<Path>) -> PathBuf {
        self.base_path.join("resources").join(path)
    }
}

/// The environment the application runs in, from `APP_ENV`.
///
/// ```
/// # use laravel::config::Config;
/// use laravel::config::app::Environment;
///
/// # fn check(config: &Config) {
/// if config.app.env.is_local() {
///     // ...
/// }
///
/// if matches!(config.app.env, Environment::Local | Environment::Staging) {
///     // ...
/// }
/// # }
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub enum Environment {
    /// `local`: a developer's machine.
    Local,
    /// `testing`: the test suite.
    Testing,
    /// `staging`: a rehearsal of production.
    Staging,
    /// `production`, the default.
    #[default]
    Production,
    /// Any other name.
    Other(String),
}

impl Environment {
    /// The environment's name, as `APP_ENV` spells it.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Local => "local",
            Self::Testing => "testing",
            Self::Staging => "staging",
            Self::Production => "production",
            Self::Other(name) => name,
        }
    }

    /// Whether this is the local environment.
    pub fn is_local(&self) -> bool {
        *self == Self::Local
    }

    /// Whether this is production.
    pub fn is_production(&self) -> bool {
        *self == Self::Production
    }
}

/// Any name is an environment: the known ones by name, as PHP Laravel compares
/// them, and the rest as [`Environment::Other`].
/// A timezone, by its name in the IANA database, such as `UTC` or
/// `America/Chicago`. The database is part of Laravel Omega, so every name
/// works wherever the application runs, even without the system's.
#[derive(Clone)]
pub struct Timezone {
    name: String,
    zone: jiff::tz::TimeZone,
}

impl Timezone {
    /// Coordinated Universal Time, the default.
    pub fn utc() -> Self {
        Self {
            name: "UTC".to_owned(),
            zone: jiff::tz::TimeZone::UTC,
        }
    }

    /// Its name, such as `America/Chicago`.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn zone(&self) -> &jiff::tz::TimeZone {
        &self.zone
    }
}

impl FromStr for Timezone {
    type Err = String;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        let zone = jiff::tz::TimeZone::get(name)
            .map_err(|_| "it isn't a timezone, such as `UTC` or `America/Chicago`".to_owned())?;

        Ok(Self {
            name: name.to_owned(),
            zone,
        })
    }
}

impl PartialEq for Timezone {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl Eq for Timezone {}

impl fmt::Debug for Timezone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}

impl fmt::Display for Timezone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}

impl FromStr for Environment {
    type Err = Infallible;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Ok(match name {
            "local" => Self::Local,
            "testing" => Self::Testing,
            "staging" => Self::Staging,
            "production" => Self::Production,
            other => Self::Other(other.to_owned()),
        })
    }
}

impl fmt::Display for Environment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether the environment is Laravel Cloud's, for every section that
/// configures itself for it.
pub(super) fn on_laravel_cloud(env: &Env) -> bool {
    env.get("LARAVEL_CLOUD").unwrap_or(false)
}

/// A comma-separated list: `a, b,c` is `["a", "b", "c"]`.
fn list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

impl fmt::Debug for App {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("App")
            .field("name", &self.name)
            .field("env", &self.env)
            .field("debug", &self.debug)
            .field("url", &self.url)
            .field("timezone", &self.timezone)
            .field("key", &self.key.as_ref().map(|_| "[redacted]"))
            .field("previous_keys", &format!("[{} redacted]", self.previous_keys.len()))
            .field("cipher", &self.cipher)
            .field("signed_url_ignore", &self.signed_url_ignore)
            .field("base_path", &self.base_path)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_environments_parse_by_name() {
        assert_eq!("staging".parse(), Ok(Environment::Staging));
    }

    #[test]
    fn other_names_are_environments_too() {
        let env: Environment = "preview".parse().unwrap();

        assert_eq!(env, Environment::Other("preview".to_owned()));
        assert_eq!(env.as_str(), "preview");
    }

    #[test]
    fn paths_are_in_the_base_path() {
        let app = App::from_env(&Env::from_iter([("APP_BASE_PATH", "/srv/app")]));

        assert_eq!(
            app.storage_path("app/invoice.pdf"),
            Path::new("/srv/app/storage/app/invoice.pdf")
        );
        assert_eq!(app.public_path("build"), Path::new("/srv/app/public/build"));
        assert_eq!(app.resource_path("views"), Path::new("/srv/app/resources/views"));
    }

    #[test]
    fn app_env_is_read_from_the_environment() {
        let app = App::from_env(&Env::from_iter([("APP_ENV", "local")]));

        assert!(app.env.is_local());
    }

    #[test]
    fn lists_are_comma_separated() {
        let app = App::from_env(&Env::from_iter([("APP_SIGNED_URL_IGNORE", "utm_source, fbclid,")]));

        assert_eq!(app.signed_url_ignore, ["utm_source", "fbclid"]);
    }
}
