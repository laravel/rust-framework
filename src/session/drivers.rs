//! Named session stores supplied by applications and packages.

use std::collections::HashMap;
use std::future::Future;

use super::store::ErasedStore;
use super::{FileStore, MemoryStore, SessionStore};
use crate::config::session::Driver;
use crate::container::{Registrar, Resolver};
use crate::error::Result;
use futures_util::future::BoxFuture;

type Factory = Box<dyn FnOnce(Resolver) -> BoxFuture<'static, Result<Backend>> + Send>;

pub(crate) struct Backend {
    pub(super) store: Option<Box<dyn ErasedStore>>,
}

/// Session driver factories, configured before the application's middleware.
///
/// Only the selected factory runs, once during asynchronous application boot. Later
/// registrations replace earlier ones, including the built-in drivers.
///
/// ```
/// use laravel::{Application, session::MemoryStore};
///
/// Application::configure().with_services(|app| {
///     app.singleton(|_| async { Ok(MemoryStore::default()) });
/// }).with_sessions(|sessions, _| {
///     sessions.extend("shared", |app| async move { app.resolve::<MemoryStore>().await });
/// });
/// ```
#[derive(Default)]
pub struct Drivers {
    factories: HashMap<String, Factory>,
}

impl Drivers {
    /// Register a store factory under a case-insensitive driver name.
    /// The factory receives the container resolver, with final configuration
    /// and asynchronous service resolution. A failure stops application boot.
    pub fn extend<S, F, Fut>(&mut self, name: &str, factory: F) -> &mut Self
    where
        S: SessionStore,
        F: FnOnce(Resolver) -> Fut + Send + 'static,
        Fut: Future<Output = Result<S>> + Send + 'static,
    {
        self.factories.insert(
            name.to_ascii_lowercase(),
            Box::new(|app| {
                Box::pin(async move {
                    Ok(Backend {
                        store: Some(Box::new(factory(app).await?)),
                    })
                })
            }),
        );
        self
    }

    pub(crate) fn register(mut self, app: &mut Registrar) -> Result<()> {
        let config = app.config();
        let name = match &config.session.driver {
            Driver::File => "file",
            Driver::Cookie => "cookie",
            Driver::Memory => "memory",
            Driver::Custom(name) => name,
        };

        if let Some(factory) = self.factories.remove(&name.to_ascii_lowercase()) {
            app.singleton(factory);
            return Ok(());
        }

        let store: Option<Box<dyn ErasedStore>> = match &config.session.driver {
            Driver::File => Some(Box::new(FileStore::new(
                config.app.base_path.join(&config.session.files),
            ))),
            Driver::Memory => Some(Box::new(MemoryStore::default())),
            Driver::Cookie => None,
            Driver::Custom(name) if name == "array" => {
                return Err(anyhow::anyhow!(
                    "The session driver `array` is not registered: the in-memory driver is `memory`"
                )
                .into());
            }
            Driver::Custom(name) => return Err(anyhow::anyhow!("The session driver `{name}` is not registered").into()),
        };
        app.instance(Backend { store });

        Ok(())
    }
}
