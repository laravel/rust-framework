//! The `redis` configuration section.

use std::collections::BTreeMap;
use std::fmt;

use ::redis::IntoConnectionInfo;

use super::Env;

/// Redis connections.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `connections.default.database` | `REDIS_DB` | `0` |
/// | `connections.cache.database` | `REDIS_CACHE_DB` | `1` |
/// | `url` | `REDIS_URL` | none |
/// | `host` | `REDIS_HOST` | `127.0.0.1` |
/// | `port` | `REDIS_PORT` | `6379` |
/// | `username` | `REDIS_USERNAME` | none |
/// | `password` | `REDIS_PASSWORD` | none |
///
/// `url`, `host`, `port`, `username` and `password` are shared by every
/// connection. A database in a TCP URL's path, such as `redis://127.0.0.1/2`,
/// wins over `database`. A Unix socket URL takes its database from the `db`
/// query, not from the socket path. `rediss://` connects with TLS.
/// `REDIS_CLIENT` is ignored. An invalid `REDIS_URL` is reported at startup
/// without the value, which may contain a password.
///
/// ```
/// use laravel::config::Env;
/// use laravel::config::redis::Redis;
///
/// let redis = Redis::from_env(&Env::from_iter([("REDIS_CACHE_DB", "2")]));
///
/// assert_eq!(redis.connections["cache"].database, 2);
/// assert_eq!(redis.connections["default"].database, 0);
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct Redis {
    /// Named connections. `default` and `cache` are always present.
    pub connections: BTreeMap<String, Connection>,
}

/// One Redis connection.
#[derive(Clone, PartialEq, Eq)]
pub struct Connection {
    /// A `redis://` or `rediss://` URL. When set, it supplies the address
    /// and any user or password it includes.
    pub url: Option<String>,
    /// The host, when `url` is unset.
    pub host: String,
    /// The port, when `url` is unset.
    pub port: u16,
    /// The ACL username, when the URL doesn't include one.
    pub username: Option<String>,
    /// The password, when the URL doesn't include one.
    pub password: Option<String>,
    /// The database number, unless the URL has a database path.
    pub database: i64,
}

impl Default for Redis {
    fn default() -> Self {
        let mut connections = BTreeMap::new();
        connections.insert("default".to_owned(), Connection::new(0));
        connections.insert("cache".to_owned(), Connection::new(1));
        Self { connections }
    }
}

impl Redis {
    /// Read the section from the environment, over its defaults.
    pub fn from_env(env: &Env) -> Self {
        let url = configured_url(env);

        Self {
            connections: [("default", "REDIS_DB", 0_i64), ("cache", "REDIS_CACHE_DB", 1)]
                .into_iter()
                .map(|(name, database_key, default_database)| {
                    (
                        name.to_owned(),
                        Connection {
                            url: url.clone(),
                            host: env.get("REDIS_HOST").unwrap_or_else(|| "127.0.0.1".to_owned()),
                            port: env.get("REDIS_PORT").unwrap_or(6379),
                            username: env.get("REDIS_USERNAME"),
                            password: env.get("REDIS_PASSWORD"),
                            database: env.get(database_key).unwrap_or(default_database),
                        },
                    )
                })
                .collect(),
        }
    }
}

/// `REDIS_URL` when [`IntoConnectionInfo`] accepts it.
///
/// A value `parse_redis_url` allows can still be rejected here, such as a
/// database path that isn't a number. The recorded error names the variable
/// and not the value.
fn configured_url(env: &Env) -> Option<String> {
    let value = env.get::<String>("REDIS_URL")?;

    match value.as_str().into_connection_info() {
        Ok(_) => Some(value),
        Err(error) => {
            env.invalid("REDIS_URL", error);
            None
        }
    }
}

impl Connection {
    fn new(database: i64) -> Self {
        Self {
            url: None,
            host: "127.0.0.1".to_owned(),
            port: 6379,
            username: None,
            password: None,
            database,
        }
    }
}

impl fmt::Debug for Redis {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Redis")
            .field("connections", &self.connections)
            .finish()
    }
}

impl fmt::Debug for Connection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let url = self.url.as_deref().map(redact_url);

        formatter
            .debug_struct("Connection")
            .field("url", &url)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "[redacted]"))
            .field("database", &self.database)
            .finish()
    }
}

/// Hide `password()` and a `pass` query value. Anything else is unchanged.
fn redact_url(url: &str) -> String {
    let Some(mut parsed) = ::redis::parse_redis_url(url) else {
        return url.to_owned();
    };

    if parsed.password().is_some() {
        let _ = parsed.set_password(Some("********"));
    }

    let pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .map(|(key, value)| {
            let value = if key == "pass" { "********" } else { value.as_ref() };
            (key.into_owned(), value.to_owned())
        })
        .collect();

    if pairs.iter().any(|(key, _)| key == "pass") {
        parsed.set_query(None);
        let mut query = parsed.query_pairs_mut();
        for (key, value) in &pairs {
            query.append_pair(key, value);
        }
    }

    parsed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn databases_come_from_the_environment() {
        let env = Env::from_iter([
            ("REDIS_CLIENT", "predis"),
            ("REDIS_DB", "3"),
            ("REDIS_CACHE_DB", "4"),
            ("REDIS_HOST", "redis.internal"),
            ("REDIS_PORT", "6390"),
        ]);
        let redis = Redis::from_env(&env);

        assert!(env.validate().is_ok());
        assert_eq!(redis.connections["default"].database, 3);
        assert_eq!(redis.connections["cache"].database, 4);
        assert_eq!(redis.connections["cache"].host, "redis.internal");
        assert_eq!(redis.connections["cache"].port, 6390);
        assert!(redis.connections["default"].url.is_none());
    }

    #[test]
    fn debug_redacts_passwords() {
        let redis = Redis::from_env(&Env::from_iter([
            ("REDIS_URL", "redis://ada:s3cret@127.0.0.1:6390/1"),
            ("REDIS_PASSWORD", "s3cret"),
        ]));
        let debug = format!("{redis:?}");

        assert!(!debug.contains("s3cret"), "{debug}");
        assert!(debug.contains("********"), "{debug}");
        assert!(debug.contains("[redacted]"), "{debug}");
        assert!(debug.contains("127.0.0.1"), "{debug}");
    }

    #[test]
    fn debug_redacts_a_unix_socket_password() {
        let redis = Redis::from_env(&Env::from_iter([("REDIS_URL", "unix:///run/redis.sock?pass=s3cret")]));
        let debug = format!("{redis:?}");

        assert!(!debug.contains("s3cret"), "{debug}");
        assert!(debug.contains("********"), "{debug}");
    }

    #[test]
    fn a_malformed_url_is_invalid_at_startup() {
        let password_url = "redis://:abc/def+ghi=@cache.internal:6379";

        for url in [password_url, "redis://host/abc"] {
            let env = Env::from_iter([("REDIS_URL", url)]);
            let redis = Redis::from_env(&env);
            let message = env.validate().unwrap_err().to_string();

            assert!(redis.connections["cache"].url.is_none(), "{url}");
            assert!(message.contains("`REDIS_URL`"), "{message}");
            assert!(!message.contains("abc/def+ghi="), "{message}");
            assert!(!message.contains(url), "{message}");
        }
    }
}
