//! The `redis` configuration section.

use std::collections::BTreeMap;
use std::fmt;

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
/// connection. A database in the URL, such as `redis://127.0.0.1/2`, wins
/// over `database`. `rediss://` connects with TLS. `REDIS_CLIENT` is ignored.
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
        Self {
            connections: [("default", "REDIS_DB", 0_i64), ("cache", "REDIS_CACHE_DB", 1)]
                .into_iter()
                .map(|(name, database_key, default_database)| {
                    (
                        name.to_owned(),
                        Connection {
                            url: env.get("REDIS_URL"),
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

/// `redis://user:secret@host/1` becomes `redis://user:********@host/1`.
fn redact_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let Some((userinfo, host)) = rest.rsplit_once('@') else {
        return url.to_owned();
    };
    let Some((user, _)) = userinfo.split_once(':') else {
        return url.to_owned();
    };

    format!("{scheme}://{user}:********@{host}")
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
}
