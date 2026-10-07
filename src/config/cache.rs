//! The `cache` configuration section.

use std::path::PathBuf;
use std::str::FromStr;

use super::Env;
use super::UnknownValue;

/// The cache.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `store` | `CACHE_STORE` | `file` |
/// | `path` | | `storage/framework/cache/data` |
/// | `prefix` | `CACHE_PREFIX` | the slug of the app name, plus `-cache-` |
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cache {
    /// The store the [`laravel::cache`](crate::cache) helpers use.
    pub store: Driver,
    /// Where the `file` driver keeps values, in the application's
    /// [base path](super::App::base_path) unless absolute.
    pub path: PathBuf,
    /// The prefix on every key in the `redis` store.
    pub prefix: String,
    /// Which Redis connections the `redis` store uses.
    #[cfg(feature = "redis")]
    pub redis: RedisCache,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            store: Driver::default(),
            path: PathBuf::from("storage/framework/cache/data"),
            prefix: cache_prefix(&super::App::default().name),
            #[cfg(feature = "redis")]
            redis: RedisCache::default(),
        }
    }
}

impl Cache {
    /// Read the section from the environment, over its defaults.
    pub fn from_env(env: &Env) -> Self {
        let default = Self::default();
        let name = env.get("APP_NAME").unwrap_or_else(|| super::App::default().name);

        Self {
            store: env.get("CACHE_STORE").unwrap_or(default.store),
            path: default.path,
            prefix: env.get("CACHE_PREFIX").unwrap_or_else(|| cache_prefix(&name)),
            #[cfg(feature = "redis")]
            redis: RedisCache {
                connection: env.get("REDIS_CACHE_CONNECTION").unwrap_or(default.redis.connection),
                lock_connection: env
                    .get("REDIS_CACHE_LOCK_CONNECTION")
                    .unwrap_or(default.redis.lock_connection),
            },
        }
    }
}

/// The Redis connections the cache uses. Locks use a different connection
/// from values, so flushing the cache database leaves locks.
#[cfg(feature = "redis")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedisCache {
    /// The connection cached values use. `REDIS_CACHE_CONNECTION`, default `cache`.
    pub connection: String,
    /// The connection locks use. `REDIS_CACHE_LOCK_CONNECTION`, default `default`.
    pub lock_connection: String,
}

#[cfg(feature = "redis")]
impl Default for RedisCache {
    fn default() -> Self {
        Self {
            connection: "cache".to_owned(),
            lock_connection: "default".to_owned(),
        }
    }
}

/// `My App` becomes `my-app-cache-`: lowercase ASCII, with runs of
/// anything else collapsed to one `-` and trimmed.
fn cache_prefix(name: &str) -> String {
    format!("{}-cache-", slug(name))
}

pub(crate) fn slug(value: &str) -> String {
    let mut slug = String::new();
    let mut dash = false;

    for character in value.chars() {
        if character.is_ascii_alphanumeric() {
            if dash {
                slug.push('-');
                dash = false;
            }
            slug.push(character.to_ascii_lowercase());
        } else if !slug.is_empty() {
            dash = true;
        }
    }

    slug
}

/// Where cached values are kept.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Driver {
    /// In memory: lost when the process exits.
    Array,
    /// Files under [`Cache::path`].
    #[default]
    File,
    /// Nowhere: every read misses, for turning the cache off.
    Null,
    /// Redis or Valkey, on the connections in [`Cache::redis`](Cache::redis).
    #[cfg(feature = "redis")]
    Redis,
}

impl FromStr for Driver {
    type Err = UnknownValue;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "array" => Ok(Self::Array),
            "file" => Ok(Self::File),
            "null" => Ok(Self::Null),
            #[cfg(feature = "redis")]
            "redis" => Ok(Self::Redis),
            #[cfg(not(feature = "redis"))]
            "redis" => Err(UnknownValue::new(
                value,
                "array, file, null; the `redis` feature is required",
            )),
            _ => Err(UnknownValue::new(value, known_drivers())),
        }
    }
}

fn known_drivers() -> &'static str {
    #[cfg(feature = "redis")]
    {
        "array, file, null, redis"
    }
    #[cfg(not(feature = "redis"))]
    {
        "array, file, null"
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn unknown_stores_keep_the_default() {
        let env = Env::from_iter([("CACHE_STORE", "bogus")]);
        let cache = Cache::from_env(&env);

        assert_eq!(cache.store, Driver::File);
        assert_eq!(cache.path, PathBuf::from("storage/framework/cache/data"));
        assert_eq!("file".parse::<Driver>().unwrap(), Driver::File);
        assert!(env.validate().is_err());
    }

    #[test]
    fn unknown_stores_list_the_known_ones() {
        assert_eq!(
            "bogus".parse::<Driver>().unwrap_err().to_string(),
            format!("`bogus` isn't one of: {}", known_drivers())
        );
    }

    #[test]
    fn prefixes_slug_the_app_name() {
        assert_eq!(Cache::default().prefix, "laravel-cache-");

        let cache = Cache::from_env(&Env::from_iter([("APP_NAME", "My App")]));
        assert_eq!(cache.prefix, "my-app-cache-");

        let cache = Cache::from_env(&Env::from_iter([("CACHE_PREFIX", "custom-")]));
        assert_eq!(cache.prefix, "custom-");
        assert_eq!(slug("Hello, World!"), "hello-world");
        assert_eq!(slug("---"), "");
        assert_eq!(slug("Café"), "caf");
    }

    #[cfg(not(feature = "redis"))]
    #[test]
    fn the_redis_store_needs_the_feature() {
        let error = "redis".parse::<Driver>().unwrap_err().to_string();

        assert!(error.contains("`redis` feature"), "{error}");
    }

    #[cfg(feature = "redis")]
    #[test]
    fn redis_is_a_store() {
        assert_eq!("REDIS".parse::<Driver>().unwrap(), Driver::Redis);
        assert_eq!(RedisCache::default().connection, "cache");
        assert_eq!(RedisCache::default().lock_connection, "default");
    }
}
