//! The `passwords` configuration section, which says where password reset tokens are stored.

use std::str::FromStr;

use super::{Section, UnknownValue};
use crate::time::ExactDuration;

/// Where password reset tokens are stored, how long they last, and how often a user may ask for
/// one.
///
/// [`Passwords::from_env`] reads the section from the environment. Read it as
/// `laravel::config().passwords`. The defaults keep tokens in the default cache store for 60
/// minutes, and allow one new link a minute.
///
/// ```
/// use laravel::config::Env;
/// use laravel::config::passwords::{Passwords, Store};
///
/// let passwords = Passwords::from_env(&Env::from_iter([
///     ("PASSWORD_RESET_STORE", "database"),
///     ("PASSWORD_RESET_EXPIRE", "30"),
/// ]));
///
/// assert_eq!(passwords.store, Store::Database);
/// assert_eq!(passwords.table, "password_reset_tokens");
/// assert_eq!(passwords.expire.as_secs(), 30 * 60);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Section)]
pub struct Passwords {
    /// Where tokens are stored, read from `PASSWORD_RESET_STORE`. The default is the cache.
    #[env("PASSWORD_RESET_STORE", default = Store::Cache)]
    pub store: Store,
    /// The cache store the `cache` store uses, read from `PASSWORD_RESET_CACHE_STORE`. `None` uses
    /// the default cache store. A name that isn't a configured cache store stops the application
    /// from starting.
    #[env("PASSWORD_RESET_CACHE_STORE")]
    pub cache_store: Option<String>,
    /// The database connection the `database` store uses. `None` uses the default connection.
    #[env("PASSWORD_RESET_CONNECTION")]
    pub connection: Option<String>,
    /// The table the `database` store uses, optionally qualified by its schema, such as
    /// `app.password_reset_tokens`. The name may contain only letters, digits, and underscores,
    /// and any other name stops the application from starting.
    #[env("PASSWORD_RESET_TABLE", default = "password_reset_tokens")]
    pub table: String,
    /// How long a reset link works, read from `PASSWORD_RESET_EXPIRE` in minutes.
    #[env("PASSWORD_RESET_EXPIRE", minutes, default = 60)]
    pub expire: ExactDuration,
    /// How long after a link is sent that another request for a link does nothing, read from
    /// `PASSWORD_RESET_THROTTLE` in seconds.
    #[env("PASSWORD_RESET_THROTTLE", seconds, default = 60)]
    pub throttle: ExactDuration,
}

/// Where password reset tokens are stored. Store names are case-insensitive.
///
/// ```
/// use laravel::config::passwords::Store;
///
/// assert_eq!("Database".parse::<Store>()?, Store::Database);
/// assert!("redis".parse::<Store>().is_err());
/// # Ok::<(), laravel::config::UnknownValue>(())
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Store {
    /// Stores tokens in a cache store, which is the default cache store unless
    /// [`Passwords::cache_store`] names another. Clearing the cache deletes every outstanding
    /// token.
    #[default]
    Cache,
    /// Stores tokens in the [`Passwords::table`] table, on the [`Passwords::connection`] database
    /// connection. Needs a `database` Cargo feature.
    Database,
}

impl FromStr for Store {
    type Err = UnknownValue;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "cache" => Ok(Self::Cache),
            "database" => Ok(Self::Database),
            _ => Err(UnknownValue::new(value, "cache, database")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Env;

    #[test]
    fn the_defaults_keep_tokens_in_the_cache_for_an_hour() {
        let passwords = Passwords::from_env(&Env::default());

        assert_eq!(passwords.store, Store::Cache);
        assert_eq!(passwords.cache_store, None);
        assert_eq!(passwords.table, "password_reset_tokens");
        assert_eq!(passwords.expire.as_secs(), 3600);
        assert_eq!(passwords.throttle.as_secs(), 60);
    }

    #[test]
    fn every_setting_reads_its_variable() {
        let passwords = Passwords::from_env(&Env::from_iter([
            ("PASSWORD_RESET_STORE", "Database"),
            ("PASSWORD_RESET_CACHE_STORE", "tokens"),
            ("PASSWORD_RESET_CONNECTION", "auth"),
            ("PASSWORD_RESET_TABLE", "app.reset_tokens"),
            ("PASSWORD_RESET_EXPIRE", "15"),
            ("PASSWORD_RESET_THROTTLE", "5"),
        ]));

        assert_eq!(passwords.store, Store::Database);
        assert_eq!(passwords.cache_store.as_deref(), Some("tokens"));
        assert_eq!(passwords.connection.as_deref(), Some("auth"));
        assert_eq!(passwords.table, "app.reset_tokens");
        assert_eq!(passwords.expire.as_secs(), 15 * 60);
        assert_eq!(passwords.throttle.as_secs(), 5);
    }

    #[test]
    fn an_unknown_store_is_an_invalid_variable() {
        let env = Env::from_iter([("PASSWORD_RESET_STORE", "redis"), ("PASSWORD_RESET_EXPIRE", "soon")]);
        let passwords = Passwords::from_env(&env);

        assert_eq!(passwords.store, Store::Cache);
        assert_eq!(passwords.expire.as_secs(), 3600);
        let error = env.validate().unwrap_err().to_string();
        assert!(
            error.contains("PASSWORD_RESET_STORE") && error.contains("PASSWORD_RESET_EXPIRE"),
            "{error}"
        );
    }
}
