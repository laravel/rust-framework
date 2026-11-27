//! The `search` configuration section, which chooses the search engine and how the index syncs.

use std::str::FromStr;
use std::time::Duration;

use crate::config::{__Builtin, Config, Env};
use crate::context::Internals as _;
use crate::time::ExactDuration;

/// The search engine, the prefix of its index names, and how model writes reach the index.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `engine` | `SEARCH_ENGINE` | `database` |
/// | `prefix` | `SEARCH_PREFIX` | No prefix |
/// | `queue` | `SEARCH_QUEUE` | `false` |
/// | `debounce_for` | | 5 seconds |
/// | `max_wait` | | 1 minute |
///
/// Read it as `laravel::config().section::<Search>()`. To change it in code, write a config file
/// that returns it:
///
/// ```
/// use laravel::config::search::Search;
/// use laravel::config::{self, Env};
/// use laravel::time::ToSpan;
///
/// #[config::section]
/// fn search(env: &Env) -> Search {
///     Search {
///         debounce_for: 10.seconds().into(),
///         ..Search::from_env(env)
///     }
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Search {
    /// The engine that holds the index, read from `SEARCH_ENGINE`.
    pub engine: Engine,
    /// The text before each index's name, such as `staging_`, read from `SEARCH_PREFIX`. A row's
    /// sync lock and debounce ID use the prefixed name too, so applications with different prefixes
    /// can share a cache.
    pub prefix: String,
    /// Whether a model write syncs the index from a queued job instead of during the write, read
    /// from `SEARCH_QUEUE`.
    pub queue: bool,
    /// How long a queued sync of a row waits for more writes of the row before it runs.
    pub debounce_for: ExactDuration,
    /// How long a queued sync of a row may wait while the row keeps changing.
    pub max_wait: ExactDuration,
}

impl Default for Search {
    fn default() -> Self {
        Self {
            engine: Engine::Database,
            prefix: String::new(),
            queue: false,
            debounce_for: Duration::from_secs(5).into(),
            max_wait: Duration::from_secs(60).into(),
        }
    }
}

impl Search {
    /// Read the section from `SEARCH_ENGINE`, `SEARCH_PREFIX`, and `SEARCH_QUEUE`, starting from
    /// its defaults.
    #[must_use]
    pub fn from_env(env: &Env) -> Self {
        let defaults = Self::default();
        Self {
            engine: env.get("SEARCH_ENGINE").unwrap_or(defaults.engine),
            prefix: env.get("SEARCH_PREFIX").unwrap_or(defaults.prefix),
            queue: env.get("SEARCH_QUEUE").unwrap_or(defaults.queue),
            ..defaults
        }
    }

    /// The section of the current application, or its defaults outside one.
    pub(crate) fn current() -> Self {
        crate::context::Context::current()
            .and_then(|context| context.config().get::<Self>().cloned())
            .unwrap_or_default()
    }
}

impl __Builtin for Search {
    fn __assign(self, config: &mut Config) {
        config.set(self);
    }
}

/// The engine that holds a search index.
///
/// ```
/// use laravel::config::search::Engine;
///
/// assert_eq!("Database".parse::<Engine>(), Ok(Engine::Database));
/// assert!("algolia".parse::<Engine>().is_err());
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Engine {
    /// Searches the model's table with SQL, so it needs no other service and no index to sync.
    #[default]
    Database,
}

impl FromStr for Engine {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "database" => Ok(Self::Database),
            _ => Err(format!("`{value}` isn't one of: database")),
        }
    }
}
