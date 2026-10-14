//! The `session` configuration section.

use std::num::ParseIntError;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use super::{App, Env, UnknownValue};

/// Sessions.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `driver` | `SESSION_DRIVER` | `cookie` |
/// | `lifetime` | `SESSION_LIFETIME`, in minutes | 120 minutes |
/// | `expire_on_close` | `SESSION_EXPIRE_ON_CLOSE` | `false` |
/// | `encrypt` | `SESSION_ENCRYPT` | `false` |
/// | `files` | | `storage/framework/sessions` |
/// | `connection` | `SESSION_CONNECTION` | the default database connection |
/// | `table` | `SESSION_TABLE` | `sessions` |
/// | `lottery` | | 2 in 100 |
/// | `cookie` | `SESSION_COOKIE` | the app name, as `my_app_session` |
/// | `path` | `SESSION_PATH` | `/` |
/// | `domain` | `SESSION_DOMAIN` | none |
/// | `secure` | `SESSION_SECURE_COOKIE` | when `APP_URL` is `https` |
/// | `http_only` | `SESSION_HTTP_ONLY` | `true` |
/// | `same_site` | `SESSION_SAME_SITE` | `lax` |
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// Where session data is kept.
    pub driver: Driver,
    /// How long an idle session lasts.
    pub lifetime: Duration,
    /// Whether the session ends when the browser closes.
    pub expire_on_close: bool,
    /// Whether to encrypt session data at rest.
    pub encrypt: bool,
    /// Where the `file` driver keeps sessions, in the application's
    /// [base path](super::App::base_path) unless absolute.
    pub files: PathBuf,
    /// The database connection the `database` driver uses, or `None` for the default connection.
    pub connection: Option<String>,
    /// The table the `database` driver uses, optionally qualified by its schema, as `app.sessions`.
    pub table: String,
    /// The odds of cleaning up expired sessions on a request.
    pub lottery: Lottery,
    /// The name of the session cookie.
    pub cookie: String,
    /// The path the session cookie is sent for.
    pub path: String,
    /// The domain the session cookie is sent for.
    pub domain: Option<String>,
    /// Whether the cookie is only sent over HTTPS. `None` follows `APP_URL`.
    pub secure: Option<bool>,
    /// Whether JavaScript is prevented from reading the cookie.
    pub http_only: bool,
    /// The cookie's `SameSite` attribute.
    pub same_site: SameSite,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            driver: Driver::default(),
            lifetime: Duration::from_mins(120),
            expire_on_close: false,
            encrypt: false,
            files: PathBuf::from("storage/framework/sessions"),
            connection: None,
            table: "sessions".to_owned(),
            lottery: Lottery { wins: 2, out_of: 100 },
            cookie: cookie_name(&App::default().name),
            path: "/".to_owned(),
            domain: None,
            secure: None,
            http_only: true,
            same_site: SameSite::default(),
        }
    }
}

impl Session {
    /// Read the section from the environment, over its defaults.
    pub fn from_env(env: &Env) -> Self {
        let default = Self::default();

        Self {
            driver: env.get("SESSION_DRIVER").unwrap_or(default.driver),
            lifetime: env
                .get("SESSION_LIFETIME")
                .map_or(default.lifetime, |Minutes(lifetime)| lifetime),
            expire_on_close: env.get("SESSION_EXPIRE_ON_CLOSE").unwrap_or(default.expire_on_close),
            encrypt: env.get("SESSION_ENCRYPT").unwrap_or(default.encrypt),
            connection: env.get("SESSION_CONNECTION").or(default.connection),
            table: env.get("SESSION_TABLE").unwrap_or(default.table),
            cookie: env
                .get("SESSION_COOKIE")
                .or_else(|| env.get::<String>("APP_NAME").map(|name| cookie_name(&name)))
                .unwrap_or(default.cookie),
            path: env.get("SESSION_PATH").unwrap_or(default.path),
            domain: env.get("SESSION_DOMAIN").or(default.domain),
            secure: env.get("SESSION_SECURE_COOKIE").or(default.secure),
            http_only: env.get("SESSION_HTTP_ONLY").unwrap_or(default.http_only),
            same_site: env.get("SESSION_SAME_SITE").unwrap_or(default.same_site),
            ..default
        }
    }
}

/// A number of minutes, as `SESSION_LIFETIME` is given.
struct Minutes(Duration);

impl FromStr for Minutes {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let minutes: u64 = value.parse().map_err(|error: ParseIntError| error.to_string())?;

        // Converting minutes to seconds can exceed the range of a `Duration`...
        u64::checked_mul(minutes, 60)
            .map(|seconds| Self(Duration::from_secs(seconds)))
            .ok_or_else(|| "it's too many minutes".to_owned())
    }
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
/// assert_eq!("redis".parse::<Driver>()?, Driver::Custom("redis".to_owned()));
/// # Ok::<(), laravel::config::UnknownValue>(())
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Driver {
    /// In files, under [`Session::files`].
    File,
    /// In a database table, [`Session::table`], on [`Session::connection`].
    Database,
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
    fn drivers_parse_case_insensitively() {
        assert_eq!("Cookie".parse::<Driver>(), Ok(Driver::Cookie));
    }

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
        assert_eq!("Redis".parse::<Driver>(), Ok(Driver::Custom("redis".to_owned())));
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
