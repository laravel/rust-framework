//! Named session stores supplied by applications and packages.

use std::collections::HashMap;

use super::store::ErasedStore;
use super::{SessionStore, StartSession};
use crate::config::Config;
use crate::config::session::Driver;
use crate::error::Result;

type Factory = Box<dyn FnOnce(&Config) -> Result<Box<dyn ErasedStore>>>;

/// Session driver factories, configured before the application's middleware.
///
/// Only the selected factory runs, once during application creation. Later
/// registrations replace earlier ones, including the built-in drivers.
///
/// ```
/// use laravel::{Application, session::ArrayStore};
///
/// Application::configure().with_sessions(|sessions, _| {
///     sessions.extend("memory", |_| Ok(ArrayStore::default()));
/// });
/// ```
#[derive(Default)]
pub struct Drivers {
    factories: HashMap<String, Factory>,
}

impl Drivers {
    /// Register a store factory under a case-insensitive driver name.
    /// The factory receives final application configuration; a failure stops startup.
    pub fn extend<S: SessionStore>(
        &mut self,
        name: &str,
        factory: impl FnOnce(&Config) -> Result<S> + 'static,
    ) -> &mut Self {
        self.factories.insert(
            name.to_ascii_lowercase(),
            Box::new(|config| factory(config).map(|store| Box::new(store) as Box<dyn ErasedStore>)),
        );
        self
    }

    pub(crate) fn build(mut self, config: &Config) -> Result<StartSession> {
        let name = match &config.session.driver {
            Driver::File => "file",
            Driver::Cookie => "cookie",
            Driver::Array => "array",
            Driver::Custom(name) => name,
        };

        if let Some(factory) = self.factories.remove(&name.to_ascii_lowercase()) {
            return Ok(StartSession::from_store(Some(factory(config)?)));
        }

        StartSession::from_config(config)
    }
}
