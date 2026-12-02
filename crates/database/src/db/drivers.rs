//! Connection drivers that the application or a package registers by name, for databases the
//! framework doesn't support itself.

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::DatabaseManager;
use crate::Result;
use crate::config::DriverSettings;
use crate::config::database::{CustomConnection, Source};
use crate::container::{Bindings, Container, LazyDriver};

/// A custom connection's client, as its driver's factory created it.
pub(super) type Client = Arc<dyn Any + Send + Sync>;

/// A custom connection's client, which its driver's factory creates on first use.
pub(super) type LazyClient = LazyDriver<ConnectionDefinition, Client>;

pub(super) type Factory =
    Arc<dyn Fn(Container, ConnectionDefinition) -> BoxFuture<'static, Result<Client>> + Send + Sync>;

/// Database connection drivers, registered before the application boots.
///
/// A connection configured with [`ConnectionConfig::custom`](crate::config::database::ConnectionConfig::custom)
/// names its driver, and the driver's factory creates the connection's client when the
/// application first asks for it with [`db::custom`](super::custom).
///
/// ```
/// use std::sync::Arc;
///
/// use laravel::Application;
/// use laravel::config::database::ConnectionConfig;
///
/// struct DocumentClient;
///
/// Application::configure()
///     .with_config(|config, _| {
///         config
///             .database
///             .add_connection("documents", ConnectionConfig::custom("documents"));
///     })
///     .with_services(|app| {
///         app.database()
///             .extend("documents", |_app, _definition| async { Ok(DocumentClient) });
///     });
/// ```
///
/// The factory runs once for each connection that uses the driver, and receives that
/// connection's [`ConnectionDefinition`]. To use one driver differently in several connections,
/// give each connection its own
/// [settings](crate::config::database::CustomConnection::settings), and read them in the factory
/// with [`ConnectionDefinition::settings`].
#[derive(Default)]
pub struct Drivers {
    factories: HashMap<String, Factory>,
}

impl fmt::Debug for Drivers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut names: Vec<_> = self.factories.keys().collect();
        names.sort();
        f.debug_struct("Drivers").field("drivers", &names).finish()
    }
}

impl Drivers {
    /// Register a connection factory under a case-insensitive driver name.
    ///
    /// The factory receives the container, which has the final configuration and resolves
    /// services asynchronously. It also receives the definition of the connection whose client it
    /// creates. The client may be any type, and the application names it in
    /// [`db::custom`](super::custom). When the factory fails, that lookup fails, and the next
    /// lookup calls the factory again.
    pub fn extend<C, F, Fut>(&mut self, name: &str, factory: F) -> &mut Self
    where
        C: Send + Sync + 'static,
        F: Fn(Container, ConnectionDefinition) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<C>> + Send + 'static,
    {
        self.factories.insert(
            name.to_ascii_lowercase(),
            Arc::new(move |app, definition| {
                let client = factory(app, definition);
                Box::pin(async move { Ok(Arc::new(client.await?) as Client) })
            }),
        );
        self
    }
}

/// Methods that Laravel's own crates use to check the registered [`Drivers`].
///
/// The `laravel` crate doesn't export this trait, so applications can't call these methods.
pub trait DriversInternals {
    /// Check that every custom connection names a registered driver, and return the factories
    /// for the framework's manager, or `None` when the application binds a manager of its own.
    ///
    /// # Errors
    ///
    /// Fails when a custom connection names a driver that isn't registered.
    fn register(self, app: &Bindings) -> Result<Option<Factories>>;
}

impl DriversInternals for Drivers {
    fn register(self, app: &Bindings) -> Result<Option<Factories>> {
        for (name, connection) in &app.config().database.connections {
            if let Source::Custom(custom) = &connection.source
                && !self.factories.contains_key(&custom.driver.to_ascii_lowercase())
            {
                return Err(crate::error::fail(format!(
                    "database connection `{name}` uses driver `{}`, which isn't registered",
                    custom.driver
                )));
            }
        }

        if app.is_bound::<DatabaseManager>() {
            return Ok(None);
        }

        Ok(Some(Factories(self.factories)))
    }
}

/// The registered connection factories, which the framework hands to its manager.
#[doc(hidden)]
#[derive(Clone, Default)]
pub struct Factories(HashMap<String, Factory>);

impl fmt::Debug for Factories {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Factories").finish_non_exhaustive()
    }
}

impl Factories {
    pub(super) fn get(&self, driver: &str) -> Option<&Factory> {
        self.0.get(&driver.to_ascii_lowercase())
    }
}

/// The custom connection whose client a driver's factory creates.
#[derive(Debug, Clone)]
pub struct ConnectionDefinition {
    name: String,
    connection: CustomConnection,
}

impl ConnectionDefinition {
    pub(super) fn new(name: &str, connection: CustomConnection) -> Self {
        Self {
            name: name.to_owned(),
            connection,
        }
    }

    /// The connection's name, as configured.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The connection's own settings, given with
    /// [`CustomConnection::settings`](crate::config::database::CustomConnection::settings), as
    /// the driver's own type.
    ///
    /// # Errors
    ///
    /// Fails when the connection wasn't given settings, or when the settings have another type.
    pub fn settings<T: 'static>(&self) -> Result<&T> {
        DriverSettings::downcast(
            self.connection.settings.as_ref(),
            format_args!("database connection `{}`", self.name),
        )
    }
}
