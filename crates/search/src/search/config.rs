//! The `search` configuration section, which chooses the search engine and how the index syncs.

use std::fmt;
use std::time::Duration;

use crate::config::{__Builtin, Config, DriverSettings, Env};
use crate::context::Internals as _;
use crate::time::ExactDuration;

/// The search engine, the prefix of its index names, and how model writes reach the index.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `engine` | `SEARCH_ENGINE` and the engine's own variables | `database` |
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
    /// The engine that holds the index, read from `SEARCH_ENGINE` and the engine's own variables.
    pub engine: EngineConfig,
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
            engine: EngineConfig::Database,
            prefix: String::new(),
            queue: false,
            debounce_for: Duration::from_secs(5).into(),
            max_wait: Duration::from_secs(60).into(),
        }
    }
}

impl Search {
    /// Read the section from `SEARCH_ENGINE`, `SEARCH_PREFIX`, `SEARCH_QUEUE`, and the chosen
    /// engine's variables, starting from its defaults.
    #[must_use]
    pub fn from_env(env: &Env) -> Self {
        let defaults = Self::default();
        Self {
            engine: EngineConfig::from_env(env),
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

/// The engine that holds a search index, and its settings.
///
/// `SEARCH_ENGINE` chooses the variant by name. Any other name chooses a [custom
/// engine](CustomEngine) of that name, which a package registers with `app.search().extend(..)`.
///
/// ```
/// use laravel::config::Env;
/// use laravel::config::search::EngineConfig;
///
/// let env = Env::from_iter([("SEARCH_ENGINE", "meilisearch"), ("MEILISEARCH_HOST", "http://search:7700")]);
/// let EngineConfig::Meilisearch(meilisearch) = EngineConfig::from_env(&env) else {
///     unreachable!()
/// };
/// assert_eq!(meilisearch.host, "http://search:7700");
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum EngineConfig {
    /// Searches the model's table with SQL, so it needs no other service and no index to sync.
    #[default]
    Database,
    /// A [Meilisearch](https://www.meilisearch.com) server.
    Meilisearch(MeilisearchEngine),
    /// A [Typesense](https://typesense.org) server.
    Typesense(TypesenseEngine),
    /// [Turbopuffer](https://turbopuffer.com).
    Turbopuffer(TurbopufferEngine),
    /// Keeps nothing and finds nothing, for environments that shouldn't reach a search service.
    Discard,
    /// An engine that the application or a package registers by name.
    Custom(CustomEngine),
}

impl EngineConfig {
    /// Read the engine named by `SEARCH_ENGINE`, case-insensitively, with its own variables.
    #[must_use]
    pub fn from_env(env: &Env) -> Self {
        let name = env
            .get::<String>("SEARCH_ENGINE")
            .unwrap_or_else(|| "database".to_owned());
        match name.to_ascii_lowercase().as_str() {
            "database" => Self::Database,
            "meilisearch" => Self::Meilisearch(MeilisearchEngine::from_env(env)),
            "typesense" => Self::Typesense(TypesenseEngine::from_env(env)),
            "turbopuffer" => Self::Turbopuffer(TurbopufferEngine::from_env(env)),
            "discard" => Self::Discard,
            _ => Self::Custom(CustomEngine::new(name)),
        }
    }

    /// A custom engine whose driver is registered under `driver`.
    #[must_use]
    pub fn custom(driver: impl Into<String>) -> CustomEngine {
        CustomEngine::new(driver)
    }

    /// The engine's driver name, such as `meilisearch`.
    #[must_use]
    pub fn driver(&self) -> &str {
        match self {
            Self::Database => "database",
            Self::Meilisearch(_) => "meilisearch",
            Self::Typesense(_) => "typesense",
            Self::Turbopuffer(_) => "turbopuffer",
            Self::Discard => "discard",
            Self::Custom(engine) => &engine.driver,
        }
    }
}

/// A Meilisearch server, read from `MEILISEARCH_HOST`, `MEILISEARCH_KEY`, and
/// `MEILISEARCH_EMBEDDER`.
#[derive(Clone, PartialEq, Eq)]
pub struct MeilisearchEngine {
    /// The server's URL, such as `http://127.0.0.1:7700`. The default is `http://localhost:7700`.
    pub host: String,
    /// The API key, sent as a bearer token, or `None` for a server without a master key.
    pub key: Option<String>,
    /// The name of an embedder in each index's settings that embeds the documents and the terms
    /// of semantic and hybrid searches, for models without an embedding field. The application
    /// sets the embedder up in the index's settings.
    pub embedder: Option<String>,
}

impl MeilisearchEngine {
    /// Read `MEILISEARCH_HOST`, `MEILISEARCH_KEY`, and `MEILISEARCH_EMBEDDER`.
    #[must_use]
    pub fn from_env(env: &Env) -> Self {
        Self {
            host: env
                .get("MEILISEARCH_HOST")
                .unwrap_or_else(|| "http://localhost:7700".to_owned()),
            key: env.get::<String>("MEILISEARCH_KEY").filter(|key| !key.is_empty()),
            embedder: env
                .get::<String>("MEILISEARCH_EMBEDDER")
                .filter(|name| !name.is_empty()),
        }
    }
}

impl fmt::Debug for MeilisearchEngine {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MeilisearchEngine")
            .field("host", &self.host)
            .field("key", &self.key.as_ref().map(|_| "[redacted]"))
            .field("embedder", &self.embedder)
            .finish()
    }
}

/// A Typesense server, read from `TYPESENSE_HOST`, `TYPESENSE_PORT`, `TYPESENSE_PROTOCOL`,
/// `TYPESENSE_API_KEY`, and `TYPESENSE_EMBEDDING_MODEL`.
#[derive(Clone, PartialEq, Eq)]
pub struct TypesenseEngine {
    /// The server's host. The default is `localhost`.
    pub host: String,
    /// The server's port. The default is `8108`.
    pub port: u16,
    /// `http` or `https`. The default is `http`.
    pub protocol: String,
    /// The API key, which Typesense requires.
    pub api_key: Option<String>,
    /// A model that Typesense embeds the text fields and the terms of semantic and hybrid
    /// searches with, such as `ts/all-MiniLM-L12-v2`, for models without an embedding field. The
    /// collection then has an `embedding` field that Typesense fills.
    pub embedding_model: Option<String>,
}

impl TypesenseEngine {
    /// Read `TYPESENSE_HOST`, `TYPESENSE_PORT`, `TYPESENSE_PROTOCOL`, `TYPESENSE_API_KEY`, and
    /// `TYPESENSE_EMBEDDING_MODEL`.
    #[must_use]
    pub fn from_env(env: &Env) -> Self {
        Self {
            host: env.get("TYPESENSE_HOST").unwrap_or_else(|| "localhost".to_owned()),
            port: env.get("TYPESENSE_PORT").unwrap_or(8108),
            protocol: env.get("TYPESENSE_PROTOCOL").unwrap_or_else(|| "http".to_owned()),
            api_key: env.get::<String>("TYPESENSE_API_KEY").filter(|key| !key.is_empty()),
            embedding_model: env
                .get::<String>("TYPESENSE_EMBEDDING_MODEL")
                .filter(|model| !model.is_empty()),
        }
    }

    /// The server's URL, such as `http://localhost:8108`.
    #[must_use]
    pub fn url(&self) -> String {
        format!("{}://{}:{}", self.protocol, self.host, self.port)
    }
}

impl fmt::Debug for TypesenseEngine {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TypesenseEngine")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("protocol", &self.protocol)
            .field("api_key", &self.api_key.as_ref().map(|_| "[redacted]"))
            .field("embedding_model", &self.embedding_model)
            .finish()
    }
}

/// Turbopuffer, read from `TURBOPUFFER_API_KEY`, `TURBOPUFFER_REGION`, `TURBOPUFFER_BASE_URL`, and
/// `TURBOPUFFER_EMBEDDING_MODEL`.
#[derive(Clone, PartialEq, Eq)]
pub struct TurbopufferEngine {
    /// The API key, which Turbopuffer requires.
    pub api_key: Option<String>,
    /// The region, such as `gcp-us-central1`, the default.
    pub region: String,
    /// The API's URL, or `None` for the region's, `https://{region}.turbopuffer.com`.
    pub base_url: Option<String>,
    /// A model that Turbopuffer embeds the text fields and the terms of semantic and hybrid
    /// searches with, for models without an embedding field. The namespace then has an
    /// `embedding_input` attribute that Turbopuffer embeds.
    pub embedding_model: Option<String>,
}

impl TurbopufferEngine {
    /// Read `TURBOPUFFER_API_KEY`, `TURBOPUFFER_REGION`, `TURBOPUFFER_BASE_URL`, and
    /// `TURBOPUFFER_EMBEDDING_MODEL`.
    #[must_use]
    pub fn from_env(env: &Env) -> Self {
        Self {
            api_key: env.get::<String>("TURBOPUFFER_API_KEY").filter(|key| !key.is_empty()),
            region: env
                .get("TURBOPUFFER_REGION")
                .unwrap_or_else(|| "gcp-us-central1".to_owned()),
            base_url: env.get::<String>("TURBOPUFFER_BASE_URL").filter(|url| !url.is_empty()),
            embedding_model: env
                .get::<String>("TURBOPUFFER_EMBEDDING_MODEL")
                .filter(|model| !model.is_empty()),
        }
    }

    /// The API's URL.
    #[must_use]
    pub fn url(&self) -> String {
        self.base_url
            .clone()
            .unwrap_or_else(|| format!("https://{}.turbopuffer.com", self.region))
    }
}

impl fmt::Debug for TurbopufferEngine {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TurbopufferEngine")
            .field("api_key", &self.api_key.as_ref().map(|_| "[redacted]"))
            .field("region", &self.region)
            .field("base_url", &self.base_url)
            .field("embedding_model", &self.embedding_model)
            .finish()
    }
}

/// An engine that a driver registered by name creates.
///
/// [`EngineConfig::custom`] returns one, and `SEARCH_ENGINE` set to the driver's name chooses
/// one without settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomEngine {
    /// The driver's name, matched case-insensitively.
    pub driver: String,
    /// The engine's own settings, which the driver's factory reads with
    /// [`EngineDefinition::settings`](crate::search::EngineDefinition::settings).
    pub settings: Option<DriverSettings>,
}

impl CustomEngine {
    fn new(driver: impl Into<String>) -> Self {
        Self {
            driver: driver.into(),
            settings: None,
        }
    }

    /// Gives the engine settings of a type that the driver defines.
    ///
    /// ```
    /// use laravel::config::search::{EngineConfig, Search};
    ///
    /// #[derive(Debug)]
    /// struct AlgoliaSettings {
    ///     app_id: String,
    /// }
    ///
    /// let search = Search {
    ///     engine: EngineConfig::custom("algolia")
    ///         .settings(AlgoliaSettings { app_id: "ABC123".into() })
    ///         .into(),
    ///     ..Search::default()
    /// };
    /// ```
    #[must_use]
    pub fn settings<T: fmt::Debug + Send + Sync + 'static>(mut self, settings: T) -> Self {
        self.settings = Some(crate::config::driver_settings(settings));
        self
    }
}

impl From<CustomEngine> for EngineConfig {
    fn from(engine: CustomEngine) -> Self {
        Self::Custom(engine)
    }
}
