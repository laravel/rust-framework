//! Named cache drivers supplied by applications and packages.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::store::ErasedStore;
use super::{CacheManager, Store};
use crate::config::cache::{Cache, CustomStore, StoreConfig};
use crate::container::{Registrar, Resolver};
use crate::error::{Error, Result};

type Factory = Arc<dyn Fn(Resolver, StoreDefinition) -> BoxFuture<'static, Result<Arc<dyn ErasedStore>>> + Send + Sync>;

/// Cache driver factories, configured before the application boots.
///
/// A store configured with [`StoreConfig::custom`] names its driver, and the driver's factory
/// creates the store during asynchronous application boot. Later registrations replace earlier
/// ones, including the built-in `memory`, `database`, `null` and `failover` drivers.
///
/// ```
/// use laravel::Application;
/// use laravel::cache::MemoryStore;
/// use laravel::config::cache::StoreConfig;
///
/// Application::configure()
///     .with_services(|app| {
///         app.singleton(|_| async { Ok(MemoryStore::default()) });
///     })
///     .with_config(|config, _| {
///         config.cache.add_store("shared", StoreConfig::custom("shared"));
///     })
///     .with_cache(|cache, _| {
///         cache.extend("shared", |app, _definition| async move { app.resolve::<MemoryStore>().await });
///     });
/// ```
///
/// Each store using a driver gets its own call, with its [`StoreDefinition`], so several stores
/// can use one driver differently: give each its own [settings](crate::config::cache::CustomStore::settings),
/// and read them in the factory with [`StoreDefinition::settings`].
#[derive(Default)]
pub struct Drivers {
    factories: HashMap<String, Factory>,
}

impl Drivers {
    /// Register a store factory under a case-insensitive driver name.
    ///
    /// The factory receives the container resolver, with final configuration and asynchronous
    /// service resolution, and the definition of the store it creates. A failure stops
    /// application boot. Factories run at boot, so they shouldn't connect to their backend:
    /// stores should connect when they're first used.
    pub fn extend<S, F, Fut>(&mut self, name: &str, factory: F) -> &mut Self
    where
        S: Store,
        F: Fn(Resolver, StoreDefinition) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<S>> + Send + 'static,
    {
        let factory = Arc::new(factory);
        self.factories.insert(
            name.to_ascii_lowercase(),
            Arc::new(move |app, definition| {
                let factory = Arc::clone(&factory);
                Box::pin(async move { Ok(Arc::new(factory(app, definition).await?) as Arc<dyn ErasedStore>) })
            }),
        );
        self
    }

    /// Check every configured store's driver, then register the cache manager unless a
    /// provider or the application registered their own.
    pub(crate) fn register(self, app: &mut Registrar) -> Result<()> {
        for (name, store) in &app.config().cache.stores {
            if let StoreConfig::Custom(store) = store
                && !self.factories.contains_key(&store.driver.to_ascii_lowercase())
            {
                return Err(Error::msg(
                    500,
                    format!(
                        "The cache store `{name}` uses the driver `{}`, which isn't registered",
                        store.driver
                    ),
                ));
            }
        }

        check_failovers(&app.config().cache.stores)?;
        check_default(&app.config().cache)?;

        if app.is_bound::<CacheManager>() {
            return Ok(());
        }

        let factories = self.factories;
        app.singleton(move |app| async move { CacheManager::boot(&app, &factories).await });

        Ok(())
    }
}

impl CacheManager {
    /// The manager, with every store whose driver has a factory created by it. The rest are
    /// created on first use.
    async fn boot(app: &Resolver, factories: &HashMap<String, Factory>) -> Result<Self> {
        let config = &app.config().cache;
        let mut manager = Self::new(config);
        #[cfg(any(
            feature = "database-sqlite",
            feature = "database-postgres",
            feature = "database-mysql"
        ))]
        {
            manager.database = Some(app.resolve().await?);
        }

        for (name, store) in &config.stores {
            let Some(factory) = factories.get(&store.driver().to_ascii_lowercase()) else {
                continue;
            };

            let definition = StoreDefinition {
                name: name.clone(),
                config: store.clone(),
            };
            let created = factory(app.clone(), definition)
                .await
                .map_err(|error| Error::msg(500, format!("Failed to create the cache store `{name}`: {error}")))?;
            manager.created(name.clone(), created);
        }

        Ok(manager)
    }
}

/// Check that every failover store's stores are configured, and none leads back to itself.
fn check_failovers(stores: &BTreeMap<String, StoreConfig>) -> Result<()> {
    fn visit<'a>(name: &'a str, stores: &'a BTreeMap<String, StoreConfig>, path: &mut Vec<&'a str>) -> Result<()> {
        let Some(StoreConfig::Failover(failover)) = stores.get(name) else {
            return Ok(());
        };
        if path.contains(&name) {
            return Err(Error::msg(
                500,
                format!("The cache store `{name}` fails over to itself"),
            ));
        }
        if failover.stores.is_empty() {
            return Err(Error::msg(
                500,
                format!("The failover cache store `{name}` has no stores"),
            ));
        }

        path.push(name);
        for store in &failover.stores {
            if !stores.contains_key(store) {
                return Err(Error::msg(
                    500,
                    format!("The failover cache store `{name}` uses the store `{store}`, which isn't defined"),
                ));
            }
            visit(store, stores, path)?;
        }
        path.pop();

        Ok(())
    }

    stores.keys().try_for_each(|name| visit(name, stores, &mut Vec::new()))
}

/// Check that the default store, which the `laravel::cache` helpers use, is a configured store.
fn check_default(cache: &Cache) -> Result<()> {
    if cache.stores.contains_key(&cache.default) {
        return Ok(());
    }

    let message = match cache.default.as_str() {
        "array" => "The default cache store `array` isn't defined: the in-memory store is `memory`".to_owned(),
        name => format!("The default cache store `{name}` isn't defined"),
    };

    Err(Error::msg(500, message))
}

/// The store a driver's factory creates: its name and configuration.
#[derive(Debug, Clone)]
pub struct StoreDefinition {
    name: String,
    config: StoreConfig,
}

impl StoreDefinition {
    /// The store's name, as configured.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The store's configuration, such as a built-in driver's settings when its factory
    /// was replaced.
    pub fn config(&self) -> &StoreConfig {
        &self.config
    }

    /// The store's own settings, given with [`CustomStore::settings`](crate::config::cache::CustomStore::settings),
    /// as the driver's own type.
    ///
    /// # Errors
    ///
    /// Fails when the store wasn't given settings, or they're of another type.
    pub fn settings<T: 'static>(&self) -> Result<&T> {
        let StoreConfig::Custom(CustomStore {
            settings: Some(settings),
            ..
        }) = &self.config
        else {
            return Err(Error::msg(
                500,
                format!(
                    "The cache store `{}` has no settings, but its driver expects `{}`",
                    self.name,
                    std::any::type_name::<T>(),
                ),
            ));
        };

        settings.get().ok_or_else(|| {
            Error::msg(
                500,
                format!(
                    "The cache store `{}` has settings of type `{}`, but its driver expects `{}`",
                    self.name,
                    settings.type_name(),
                    std::any::type_name::<T>(),
                ),
            )
        })
    }
}
