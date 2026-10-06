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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cache {
    /// The store the [`laravel::cache`](crate::cache) helpers use.
    pub store: Driver,
    /// Where the `file` driver keeps values, in the application's
    /// [base path](super::App::base_path) unless absolute.
    pub path: PathBuf,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            store: Driver::default(),
            path: PathBuf::from("storage/framework/cache/data"),
        }
    }
}

impl Cache {
    /// Read the section from the environment, over its defaults.
    pub fn from_env(env: &Env) -> Self {
        let default = Self::default();

        Self {
            store: env.get("CACHE_STORE").unwrap_or(default.store),
            path: default.path,
        }
    }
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
}

impl FromStr for Driver {
    type Err = UnknownValue;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "array" => Ok(Self::Array),
            "file" => Ok(Self::File),
            "null" => Ok(Self::Null),
            _ => Err(UnknownValue::new(value, "array, file, null")),
        }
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
            "`bogus` isn't one of: array, file, null"
        );
    }
}
