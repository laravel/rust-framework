//! The `cache` configuration section: named stores and their key prefix.

use std::collections::BTreeMap;

use super::{App, Env};

/// The cache: any number of named stores, each using one of the built-in drivers.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `default` | `CACHE_STORE` | `array` |
/// | `prefix` | `CACHE_PREFIX` | the app's name, as `my_app_cache_` |
/// | `stores` | | `array`, `database` and `null` |
///
/// The `database` store reads `DB_CACHE_CONNECTION` and `DB_CACHE_TABLE`.
/// No store is opened while reading configuration.
///
/// ```
/// use laravel::config::Env;
/// use laravel::config::cache::{Cache, StoreConfig};
///
/// pub fn config(env: &Env) -> Cache {
///     let mut cache = Cache::from_env(env);
///     cache.stores.insert(
///         "reports".into(),
///         StoreConfig::Database {
///             connection: Some("reporting".into()),
///             table: "report_cache".into(),
///         },
///     );
///
///     cache
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cache {
    /// The name of the store the `laravel::cache` helpers use.
    pub default: String,
    /// Prepended to every key, so applications sharing a store don't collide.
    pub prefix: String,
    /// Store definitions, keyed by arbitrary application-defined names.
    pub stores: BTreeMap<String, StoreConfig>,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            default: "array".into(),
            prefix: prefix(&App::default().name),
            stores: BTreeMap::from([
                ("array".into(), StoreConfig::Array),
                ("database".into(), StoreConfig::database()),
                ("null".into(), StoreConfig::Null),
            ]),
        }
    }
}

impl Cache {
    /// Read the section from the environment, over its defaults.
    pub fn from_env(env: &Env) -> Self {
        let mut cache = Self::default();
        cache.default = env.get("CACHE_STORE").unwrap_or(cache.default);
        cache.prefix = env
            .get("CACHE_PREFIX")
            .or_else(|| env.get::<String>("APP_NAME").map(|name| prefix(&name)))
            .unwrap_or(cache.prefix);
        cache.stores.insert(
            "database".into(),
            StoreConfig::Database {
                connection: env.get("DB_CACHE_CONNECTION"),
                table: env.get("DB_CACHE_TABLE").unwrap_or_else(|| "cache".into()),
            },
        );

        cache
    }
}

/// How a named store keeps its values.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum StoreConfig {
    /// In the application's memory, for as long as the application runs. Each
    /// application has its own, so tests never share cached values.
    Array,
    /// In a database table, which the application creates with the cache table schema.
    Database {
        /// The database connection's name, or `None` for the default connection.
        connection: Option<String>,
        /// The table, optionally qualified by its schema, as `cache.entries`.
        table: String,
    },
    /// Nowhere: every read misses. Useful for turning caching off.
    Null,
}

impl StoreConfig {
    /// A database store using the default connection and the `cache` table.
    pub fn database() -> Self {
        Self::Database {
            connection: None,
            table: "cache".into(),
        }
    }
}

/// The key prefix named after the application: `My App` uses `my_app_cache_`.
fn prefix(app_name: &str) -> String {
    format!("{}_cache_", super::session::snake(app_name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_define_every_built_in_store() {
        let cache = Cache::default();

        assert_eq!(cache.default, "array");
        assert_eq!(cache.prefix, "laravel_cache_");
        assert_eq!(cache.stores.keys().collect::<Vec<_>>(), ["array", "database", "null"]);
        assert_eq!(cache.stores["database"], StoreConfig::database());
    }

    #[test]
    fn the_environment_selects_the_store_and_its_table() {
        let env = Env::from_iter([
            ("CACHE_STORE", "database"),
            ("DB_CACHE_CONNECTION", "cache"),
            ("DB_CACHE_TABLE", "cache_entries"),
        ]);
        let cache = Cache::from_env(&env);

        assert_eq!(cache.default, "database");
        assert_eq!(
            cache.stores["database"],
            StoreConfig::Database {
                connection: Some("cache".into()),
                table: "cache_entries".into(),
            }
        );
    }

    #[test]
    fn the_prefix_follows_the_app_name_unless_set() {
        let named = Cache::from_env(&Env::from_iter([("APP_NAME", "My App")]));
        let prefixed = Cache::from_env(&Env::from_iter([("APP_NAME", "My App"), ("CACHE_PREFIX", "shared:")]));

        assert_eq!(named.prefix, "my_app_cache_");
        assert_eq!(prefixed.prefix, "shared:");
    }
}
