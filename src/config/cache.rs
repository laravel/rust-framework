//! The `cache` configuration section.

use std::str::FromStr;

use super::Env;
use super::UnknownValue;

/// The cache.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `store` | `CACHE_STORE` | `array` |
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cache {
    /// The store the [`laravel::cache`](crate::cache) helpers use.
    pub store: Driver,
}

impl Cache {
    /// Read the section from the environment, over its defaults.
    pub fn from_env(env: &Env) -> Self {
        Self {
            store: env.get("CACHE_STORE").unwrap_or(Self::default().store),
        }
    }
}

/// Where cached values are kept.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Driver {
    /// In memory: lost when the process exits.
    #[default]
    Array,
    /// Nowhere: every read misses, for turning the cache off.
    Null,
}

impl FromStr for Driver {
    type Err = UnknownValue;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "array" => Ok(Self::Array),
            "null" => Ok(Self::Null),
            _ => Err(UnknownValue::new(value, "array, null")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_stores_keep_the_default() {
        let env = Env::from_iter([("CACHE_STORE", "bogus")]);

        assert_eq!(Cache::from_env(&env).store, Driver::Array);
        assert!(env.validate().is_err());
    }

    #[test]
    fn unknown_stores_list_the_known_ones() {
        assert_eq!(
            "bogus".parse::<Driver>().unwrap_err().to_string(),
            "`bogus` isn't one of: array, null"
        );
    }
}
