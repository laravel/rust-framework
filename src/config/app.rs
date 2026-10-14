//! The `app` configuration section.

use std::convert::Infallible;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use super::{Env, Section};
use crate::crypt::Cipher;
use crate::str::Str;

/// The application: its name, environment, URL and encryption key, read from the environment
/// by [`App::from_env`].
#[derive(Clone, PartialEq, Eq, Section)]
pub struct App {
    /// The application name.
    #[env("APP_NAME", default = "Laravel")]
    pub name: String,
    /// The environment it runs in, such as local or production.
    #[env("APP_ENV", default = Environment::Production)]
    pub env: Environment,
    /// Whether to show detailed error pages. Never enable this in production.
    #[env("APP_DEBUG", default = false)]
    pub debug: bool,
    /// The URL the application is served at, for URLs built outside of a request,
    /// without a trailing slash.
    #[env(with = url_from_env, default = "http://localhost")]
    pub url: String,
    /// The encryption key, such as `base64:...`: run `key:generate` to set it.
    #[env("APP_KEY")]
    pub key: Option<String>,
    /// Keys that encrypted values may still be decrypted with, after rotating `key`.
    #[env("APP_PREVIOUS_KEYS", separator = ",")]
    pub previous_keys: Vec<String>,
    /// The encryption cipher.
    #[env("APP_CIPHER", default = Cipher::Aes256Cbc)]
    pub cipher: Cipher,
    /// Query parameters every [signed URL](crate::url::signed_route) may have
    /// added or changed, such as the `utm_source` an email service adds to
    /// links.
    #[env("APP_SIGNED_URL_IGNORE", separator = ",")]
    pub signed_url_ignore: Vec<String>,
    /// The application's root directory, which its `public`, `storage`
    /// and `resources` directories, and relative paths given to
    /// [`File`](crate::http::File), are in. Set it when the application
    /// isn't started from its root, such as by a process manager.
    #[env("APP_BASE_PATH", default = ".")]
    pub base_path: PathBuf,
    /// Whether the application runs on [Laravel Cloud](https://cloud.laravel.com),
    /// which sets `LARAVEL_CLOUD=1`. Its
    /// load balancers are trusted as proxies unless the application says
    /// which to trust.
    #[env("LARAVEL_CLOUD", default = false)]
    pub laravel_cloud: bool,
}

impl App {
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
    #[must_use]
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
    #[must_use]
    pub fn is_local(&self) -> bool {
        *self == Self::Local
    }

    /// Whether this is production.
    #[must_use]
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

/// The app's name as a slug with underscores, for the names of its cookies
/// and keys: `My App!` is `my_app`.
pub(super) fn slug(name: &str) -> String {
    // Cookie names are ASCII, so other letters are left out...
    let ascii: String = name.chars().filter(char::is_ascii).collect();

    ascii.slug_with("_")
}

/// `APP_URL`, without the trailing slash URLs are built after.
fn url_from_env(env: &Env) -> Option<String> {
    env.get::<String>("APP_URL")
        .map(|url| url.trim_end_matches('/').to_owned())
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
