//! The `session` configuration section.

use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use super::{App, Env, Section, UnknownValue};

/// Sessions, read from the environment by [`Session::from_env`].
#[derive(Debug, Clone, PartialEq, Eq, Section)]
pub struct Session {
    /// Where session data is kept.
    #[env("SESSION_DRIVER", default = Driver::Cookie)]
    pub driver: Driver,
    /// How long an idle session lasts.
    #[env("SESSION_LIFETIME", minutes, default = 120)]
    pub lifetime: Duration,
    /// Whether the session ends when the browser closes.
    #[env("SESSION_EXPIRE_ON_CLOSE", default = false)]
    pub expire_on_close: bool,
    /// Whether to encrypt session data at rest.
    #[env("SESSION_ENCRYPT", default = false)]
    pub encrypt: bool,
    /// Where the `file` driver keeps sessions, in the application's
    /// [base path](super::App::base_path) unless absolute.
    #[section(default = "storage/framework/sessions")]
    pub files: PathBuf,
    /// The database connection the `database` driver uses, or the Redis connection the `redis` driver uses.
    /// `None` uses the default connection.
    #[env("SESSION_CONNECTION")]
    pub connection: Option<String>,
    /// The table the `database` driver uses, optionally qualified by its schema, as `app.sessions`.
    #[env("SESSION_TABLE", default = "sessions")]
    pub table: String,
    /// The odds of cleaning up expired sessions on a request: 2 in 100 by default.
    #[section(default = Lottery { wins: 2, out_of: 100 })]
    pub lottery: Lottery,
    /// The name of the session cookie: by default, the app's name, as `my_app_session`.
    #[env(with = cookie_from_env, default = cookie_name(&App::default().name))]
    pub cookie: String,
    /// The path the session cookie is sent for.
    #[env("SESSION_PATH", default = "/")]
    pub path: String,
    /// The domain the session cookie is sent for.
    #[env("SESSION_DOMAIN")]
    pub domain: Option<String>,
    /// Whether the cookie is only sent over HTTPS. `None` follows `APP_URL`.
    #[env("SESSION_SECURE_COOKIE")]
    pub secure: Option<bool>,
    /// Whether JavaScript is prevented from reading the cookie.
    #[env("SESSION_HTTP_ONLY", default = true)]
    pub http_only: bool,
    /// The cookie's `SameSite` attribute.
    #[env("SESSION_SAME_SITE", default = SameSite::Lax)]
    pub same_site: SameSite,
}

/// `SESSION_COOKIE`, or else a cookie named after `APP_NAME`.
fn cookie_from_env(env: &Env) -> Option<String> {
    env.get("SESSION_COOKIE")
        .or_else(|| env.get::<String>("APP_NAME").map(|name| cookie_name(&name)))
}

/// The session cookie named after the application: `My App` uses `my_app_session`.
fn cookie_name(app_name: &str) -> String {
    format!("{}_session", super::app::slug(app_name))
}

/// The odds of something happening on a request, such as cleaning up
/// expired sessions: `Lottery { wins: 2, out_of: 100 }` is 2 in 100.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lottery {
    /// The draws that win.
    pub wins: u32,
    /// Out of how many.
    pub out_of: u32,
}

impl Lottery {
    /// Draw: whether this request wins. A lottery out of 0 never does.
    pub(crate) fn draw(self) -> bool {
        let mut bytes = [0; 4];

        self.out_of > 0 && getrandom::fill(&mut bytes).is_ok() && u32::from_le_bytes(bytes) % self.out_of < self.wins
    }
}

/// Where session data is kept.
///
/// The default is the cookie, which needs no storage. Custom names select
/// stores registered through [`Drivers`](crate::session::Drivers).
///
/// ```
/// use laravel::config::session::Driver;
/// assert_eq!("dynamodb".parse::<Driver>()?, Driver::Custom("dynamodb".to_owned()));
/// # Ok::<(), laravel::config::UnknownValue>(())
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Driver {
    /// In files, under [`Session::files`].
    File,
    /// In a database table, [`Session::table`], on [`Session::connection`].
    Database,
    /// In Redis, on the Redis connection [`Session::connection`] names, with the cache prefix. Needs the
    /// `redis` feature.
    Redis,
    /// In the encrypted session cookie itself.
    #[default]
    Cookie,
    /// In memory, for tests: lost when the process exits.
    Memory,
    /// In a store registered by an application or package.
    Custom(String),
}

impl FromStr for Driver {
    type Err = UnknownValue;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "file" => Ok(Self::File),
            "database" => Ok(Self::Database),
            "redis" => Ok(Self::Redis),
            "cookie" => Ok(Self::Cookie),
            "memory" => Ok(Self::Memory),
            "" => Err(UnknownValue::new(value, "a session driver name")),
            name => Ok(Self::Custom(name.to_owned())),
        }
    }
}

/// The `SameSite` attribute of a cookie.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SameSite {
    /// Sent with top-level navigations from other sites.
    #[default]
    Lax,
    /// Only sent with requests from the same site.
    Strict,
    /// Sent with every request. Requires `secure`.
    None,
}

impl From<SameSite> for cookie::SameSite {
    fn from(same_site: SameSite) -> Self {
        match same_site {
            SameSite::Lax => Self::Lax,
            SameSite::Strict => Self::Strict,
            SameSite::None => Self::None,
        }
    }
}

impl FromStr for SameSite {
    type Err = UnknownValue;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "lax" => Ok(Self::Lax),
            "strict" => Ok(Self::Strict),
            "none" => Ok(Self::None),
            _ => Err(UnknownValue::new(value, "lax, strict, none")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_database_driver_reads_its_connection_and_table() {
        let session = Session::from_env(&Env::from_iter([
            ("SESSION_DRIVER", "Database"),
            ("SESSION_CONNECTION", "sessions"),
            ("SESSION_TABLE", "app.sessions"),
        ]));

        assert_eq!(session.driver, Driver::Database);
        assert_eq!(session.connection.as_deref(), Some("sessions"));
        assert_eq!(session.table, "app.sessions");
        assert_eq!(Session::from_env(&Env::default()).table, "sessions");
    }

    #[test]
    fn custom_drivers_parse_case_insensitively() {
        assert_eq!("Redis".parse::<Driver>(), Ok(Driver::Redis));
        assert_eq!("DynamoDB".parse::<Driver>(), Ok(Driver::Custom("dynamodb".to_owned())));
        assert!("".parse::<Driver>().is_err());
    }

    #[test]
    fn same_site_parses() {
        assert_eq!("strict".parse::<SameSite>(), Ok(SameSite::Strict));
    }

    #[test]
    fn cookie_names_are_the_app_names_slug() {
        assert_eq!(cookie_name("Laravel"), "laravel_session");
        assert_eq!(cookie_name("My App!"), "my_app_session");
        assert_eq!(cookie_name("Café Olé"), "caf_ol_session");
    }
}
