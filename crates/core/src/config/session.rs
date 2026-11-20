//! The `session` configuration section.

use std::path::PathBuf;
use std::str::FromStr;

use super::app::App;
use super::{Env, Section, UnknownValue};
use crate::cookie::same_site::SameSite;
use crate::lottery::Lottery;
use crate::time::ExactDuration;

/// Sessions, read from the environment by [`Session::from_env`]. Read it as
/// `laravel::config().session`.
#[derive(Debug, Clone, PartialEq, Eq, Section)]
pub struct Session {
    /// Where session data is kept.
    #[env("SESSION_DRIVER", default = Driver::Cookie)]
    pub driver: Driver,
    /// How long an idle session lasts, read from `SESSION_LIFETIME` in minutes.
    #[env("SESSION_LIFETIME", minutes, default = 120)]
    pub lifetime: ExactDuration,
    /// Whether the session ends when the browser closes.
    #[env("SESSION_EXPIRE_ON_CLOSE", default = false)]
    pub expire_on_close: bool,
    /// Whether to encrypt session data in the `file`, `database`, `redis`, and custom stores. The
    /// `cookie` driver always encrypts.
    #[env("SESSION_ENCRYPT", default = false)]
    pub encrypt: bool,
    /// Where the `file` driver keeps sessions, in the application's
    /// [base path](super::app::App::base_path) unless absolute.
    #[section(default = "storage/framework/sessions")]
    pub files: PathBuf,
    /// The database connection the `database` driver uses, or the Redis connection the `redis`
    /// driver uses. `None` uses the default connection.
    #[env("SESSION_CONNECTION")]
    pub connection: Option<String>,
    /// The table the `database` driver uses, optionally qualified by its schema, as `app.sessions`.
    /// It may contain only letters, digits, and underscores. Any other name stops the application
    /// from starting.
    #[env("SESSION_TABLE", default = "sessions")]
    pub table: String,
    /// The odds of cleaning up expired sessions on a request, 2 in 100 by default.
    #[section(default = Lottery::odds(2, 100))]
    pub lottery: Lottery,
    /// The name of the session cookie. The default comes from `APP_NAME`, as `my_app_session`.
    #[env(with = cookie_from_env, default = cookie_name(&App::default().name))]
    pub cookie: String,
    /// The path the session cookie is sent for.
    #[env("SESSION_PATH", default = "/")]
    pub path: String,
    /// The domain the session cookie is sent for.
    #[env("SESSION_DOMAIN")]
    pub domain: Option<String>,
    /// Whether the cookie is sent only over HTTPS. `None` sends it only over HTTPS when `APP_URL`
    /// starts with `https`.
    #[env("SESSION_SECURE_COOKIE")]
    pub secure: Option<bool>,
    /// Whether the browser hides the cookie from JavaScript.
    #[env("SESSION_HTTP_ONLY", default = true)]
    pub http_only: bool,
    /// The cookie's `SameSite` attribute.
    #[env("SESSION_SAME_SITE", default = SameSite::Lax)]
    pub same_site: SameSite,
}

fn cookie_from_env(env: &Env) -> Option<String> {
    env.get("SESSION_COOKIE")
        .or_else(|| env.get::<String>("APP_NAME").map(|name| cookie_name(&name)))
}

fn cookie_name(app_name: &str) -> String {
    format!("{}_session", super::app::slug(app_name))
}

/// Where session data is kept.
///
/// The default is the cookie, which needs no storage. Names are case-insensitive. Any other
/// name selects a store registered through [`Drivers`](crate::session::Drivers). A name that no
/// store is registered for stops the application at startup. An empty name fails to parse.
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
    /// In a database table, [`Session::table`], on [`Session::connection`]. Sessions are always read
    /// from the write connection, never a read replica, and expired rows are deleted as the
    /// [`lottery`](Session::lottery) decides.
    Database,
    /// In Redis, on the Redis connection [`Session::connection`] names, with the cache prefix. Needs the
    /// `redis` feature. Each request writes its session's key again with the session's lifetime, so
    /// Redis expires idle sessions. Unless `REDIS_URL` names a database, the default connection uses a
    /// different database from the `cache` connection, so clearing the cache keeps sessions.
    Redis,
    /// In the encrypted session cookie itself.
    #[default]
    Cookie,
    /// In memory, for tests. The sessions are lost when the process exits.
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
    fn cookie_names_are_the_app_names_slug() {
        assert_eq!(cookie_name("Laravel"), "laravel_session");
        assert_eq!(cookie_name("My App!"), "my_app_session");
        assert_eq!(cookie_name("Café Olé"), "caf_ol_session");
    }
}
