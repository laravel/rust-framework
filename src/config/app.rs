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
    /// The encryption key, such as `base64:...`.
    pub key: Option<String>,
    /// Keys that encrypted values may still be decrypted with, after rotating `key`.
    pub previous_keys: Vec<String>,
    /// The encryption cipher.
    pub cipher: Cipher,
    /// Query parameters every [signed URL](crate::url::signed_route) may have
    /// added or changed, such as the `utm_source` an email service adds to
    /// links.
    pub signed_url_ignore: Vec<String>,
    /// The application's root directory, which its `public`, `storage`
    /// and `resources` directories, and relative paths given to
    /// [`File`](crate::http::File), are in. Set it when the application
    /// isn't started from its root, such as by a process manager.
    pub base_path: PathBuf,
    /// Whether the application runs on [Laravel Cloud](https://cloud.laravel.com),
    /// which sets `LARAVEL_CLOUD=1`. Its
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
            key: env.get("APP_KEY").or(default.key),
            previous_keys: env
                .get::<String>("APP_PREVIOUS_KEYS")
                .map_or(default.previous_keys, |keys| comma_separated(&keys)),
            cipher: env.get("APP_CIPHER").unwrap_or(default.cipher),
            signed_url_ignore: env
                .get::<String>("APP_SIGNED_URL_IGNORE")
                .map_or(default.signed_url_ignore, |parameters| comma_separated(&parameters)),
            base_path: env.get("APP_BASE_PATH").unwrap_or(default.base_path),
            laravel_cloud: env.get("LARAVEL_CLOUD").unwrap_or(default.laravel_cloud),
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

/// Parse known environment names, preserving other names as [`Environment::Other`].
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

/// A name in snake case, for names derived from the app's: `My App!` is `my_app`.
pub(super) fn snake(name: &str) -> String {
    let snake: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();

    snake.trim_matches('_').to_owned()
}

/// A comma-separated list: `a, b,c` is `["a", "b", "c"]`.
fn comma_separated(value: &str) -> Vec<String> {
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
            .field("key", &self.key.as_ref().map(|_| "[redacted]"))
            .field("previous_keys", &format!("[{} redacted]", self.previous_keys.len()))
            .field("cipher", &self.cipher)
            .field("signed_url_ignore", &self.signed_url_ignore)
            .field("base_path", &self.base_path)
            .field("laravel_cloud", &self.laravel_cloud)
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
