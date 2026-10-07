//! Service providers: how packages, and the application itself, add
//! services, config, routes and middleware.

use std::any::type_name;
use std::fmt;
use std::sync::Arc;

use super::{LogLayers, Routing};
use crate::config::{Config, Env};
use crate::console::Commands;
use crate::container::{Container, Registrar};
use crate::error::Result;
use crate::exceptions::Exceptions;
use crate::http::MiddlewareConfig;
use crate::storage::Disks;
use crate::view::ViewConfig;

/// Adds services, config, routes and middleware to an application: a
/// package's entry point. An application needs none of its own: its
/// builder has a twin for every hook, such as
/// [`with_services`](super::ApplicationBuilder::with_services) and
/// [`booted`](super::ApplicationBuilder::booted), which run after every
/// provider's.
///
/// Every method is optional, and each runs for every provider in the
/// order the providers were added. When the application is created:
///
/// 1. `config` sets the provider's config defaults;
/// 2. the application's config files replace what they need;
/// 3. registration hooks, including `register`, `routes`, `middleware` and
///    `commands`, run with the final config.
///
/// When the application boots, services are built, then `boot` runs.
///
/// ```
/// use laravel::config::{Config, Env};
/// use laravel::container::{Container, Inject, Registrar};
/// use laravel::foundation::{Routing, ServiceProvider};
///
/// pub struct StripeConfig { key: String, webhooks: bool }
/// pub struct Stripe { key: String }
///
/// pub struct StripeServiceProvider;
///
/// impl ServiceProvider for StripeServiceProvider {
///     fn config(&self, config: &mut Config, env: &Env) {
///         config.set(StripeConfig {
///             key: env.get("STRIPE_KEY").unwrap_or_default(),
///             webhooks: env.get("STRIPE_WEBHOOKS").unwrap_or(true),
///         });
///     }
///
///     fn register(&self, app: &mut Registrar) {
///         app.singleton(|app| async move {
///             Ok(Stripe { key: app.config().section::<StripeConfig>().key.clone() })
///         });
///     }
///
///     fn routes(&self, routing: &mut Routing, config: &Config) {
///         if config.section::<StripeConfig>().webhooks {
///             routing.web(|route| {
///                 route.post("/stripe/webhook", webhook);
///             });
///         }
///     }
/// }
///
/// async fn webhook(stripe: Inject<Stripe>) -> &'static str {
///     "Received"
/// }
/// ```
pub trait ServiceProvider: Send + Sync + 'static {
    /// Set the defaults of the provider's config sections, usually read
    /// from the environment. The application's config files run after
    /// every provider's, so they can replace them.
    fn config(&self, config: &mut Config, env: &Env) {
        let _ = (config, env);
    }

    /// Declare services. The config is final, so it can decide which
    /// services to register. Nothing is built yet, so services can't be
    /// used here: factories resolve what they depend on. The application's
    /// own services are registered after every provider's, so it can
    /// replace them.
    fn register(&self, app: &mut Registrar) {
        let _ = app;
    }

    /// Wire built services together, once every provider has registered
    /// and every service is built. This is the only time services can be
    /// changed: afterwards, they're shared read-only with every request.
    /// The application's `booted` callbacks run after every provider's.
    ///
    /// # Errors
    ///
    /// An error stops the application from booting.
    fn boot(&self, app: &mut Container) -> Result<()> {
        let _ = app;
        Ok(())
    }

    /// Add routes, to the `web` or `api` group or neither, as the
    /// application's route files do. The config is final, so it can decide
    /// which routes to add.
    fn routes(&self, routing: &mut Routing, config: &Config) {
        let _ = (routing, config);
    }

    /// Add middleware: global, or to the `web` and `api` groups. The
    /// application's own middleware configuration runs after every
    /// provider's, so it can remove what a provider added. The config is
    /// final, so it can decide which middleware to add.
    fn middleware(&self, middleware: &mut MiddlewareConfig, config: &Config) {
        let _ = (middleware, config);
    }

    /// Report and render the package's errors: give its error types a
    /// status, render them, or report them somewhere. The application's own
    /// `with_exceptions` runs after every provider's, so its statuses and
    /// renderers replace the package's.
    ///
    /// ```
    /// use laravel::config::Config;
    /// use laravel::exceptions::Exceptions;
    /// use laravel::foundation::ServiceProvider;
    /// # #[derive(Debug)] pub struct CardDeclined;
    /// # impl std::fmt::Display for CardDeclined {
    /// #     fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("Your card was declined") }
    /// # }
    /// # impl std::error::Error for CardDeclined {}
    ///
    /// struct BillingServiceProvider;
    ///
    /// impl ServiceProvider for BillingServiceProvider {
    ///     fn exceptions(&self, exceptions: &mut Exceptions, config: &Config) {
    ///         exceptions.status::<CardDeclined>(402);
    ///     }
    /// }
    /// ```
    fn exceptions(&self, exceptions: &mut Exceptions, config: &Config) {
        let _ = (exceptions, config);
    }

    /// Register the package's console commands. Configuration is final, but
    /// services have not booted. The application's `with_commands` callbacks
    /// run after every provider's, so it can replace a package's command.
    fn commands(&self, commands: &mut Commands, config: &Config) {
        let _ = (commands, config);
    }

    /// Send log events to more places, such as an error tracker's `tracing`
    /// layer, alongside the configured channels.
    fn logging(&self, logging: &mut LogLayers, config: &Config) {
        let _ = (logging, config);
    }

    /// Configure views: add template engines, the package's own views
    /// under a namespace, and data shared with every view. Runs after the
    /// config is final.
    ///
    /// A deployed binary has no package sources, so packages embed their
    /// views with [`embed!`](crate::embed!):
    ///
    /// ```
    /// # // The directory must exist when the example is compiled.
    /// # mod laravel { pub use ::laravel::*; macro_rules! embed { ($path:literal) => { ::laravel::embed!("tests/fixtures/package/views") } } pub(crate) use embed; }
    /// use laravel::config::Config;
    /// use laravel::foundation::ServiceProvider;
    /// use laravel::view::ViewConfig;
    ///
    /// struct BillingServiceProvider;
    ///
    /// impl ServiceProvider for BillingServiceProvider {
    ///     fn views(&self, views: &mut ViewConfig, config: &Config) {
    ///         // `billing::invoice` is this package's `resources/views/invoice.html`.
    ///         views.namespace("billing", laravel::embed!("resources/views"));
    ///     }
    /// }
    /// ```
    fn views(&self, views: &mut ViewConfig, config: &Config) {
        let _ = (views, config);
    }

    /// Add disks to the application: a package's own, or those of a
    /// [`Filesystem`](crate::storage::Filesystem) it provides, such as SFTP,
    /// usually from its config section. The application's disks in
    /// [`config.filesystems`](crate::config::Filesystems) are added first,
    /// so a disk here replaces one by the same name.
    ///
    /// ```
    /// # use laravel::storage::{Entry, Filesystem, Metadata, Visibility};
    /// # use laravel::axum::body::Bytes;
    /// # struct Sftp;
    /// # impl Sftp { fn new(host: &str) -> Self { Sftp } }
    /// # impl Filesystem for Sftp {
    /// #     async fn read(&self, _: &str) -> laravel::Result<Option<Bytes>> { Ok(None) }
    /// #     async fn write(&self, _: &str, _: Bytes) -> laravel::Result<()> { Ok(()) }
    /// #     async fn metadata(&self, _: &str) -> laravel::Result<Option<Metadata>> { Ok(None) }
    /// #     async fn list(&self, _: &str, _: bool) -> laravel::Result<Vec<Entry>> { Ok(Vec::new()) }
    /// #     async fn copy(&self, _: &str, _: &str) -> laravel::Result<()> { Ok(()) }
    /// #     async fn delete(&self, _: &str) -> laravel::Result<()> { Ok(()) }
    /// #     async fn make_directory(&self, _: &str) -> laravel::Result<()> { Ok(()) }
    /// #     async fn delete_directory(&self, _: &str) -> laravel::Result<()> { Ok(()) }
    /// #     async fn visibility(&self, _: &str) -> laravel::Result<Visibility> { Ok(Visibility::Private) }
    /// #     async fn set_visibility(&self, _: &str, _: Visibility) -> laravel::Result<()> { Ok(()) }
    /// # }
    /// use laravel::config::Config;
    /// use laravel::foundation::ServiceProvider;
    /// use laravel::storage::Disks;
    ///
    /// struct SftpServiceProvider;
    ///
    /// impl ServiceProvider for SftpServiceProvider {
    ///     fn disks(&self, disks: &mut Disks, config: &Config) {
    ///         disks.add("sftp", Sftp::new("files.example.com"));
    ///     }
    /// }
    /// ```
    fn disks(&self, disks: &mut Disks, config: &Config) {
        let _ = (disks, config);
    }
}

/// A provider, with its name for error messages.
#[derive(Clone)]
pub(crate) struct Provider {
    pub(crate) name: &'static str,
    pub(crate) provider: Arc<dyn ServiceProvider>,
}

/// The application's service providers, in the order they run: usually
/// packages' first, then any of the application's own.
#[derive(Default, Clone)]
pub struct Providers(Vec<Provider>);

impl Providers {
    /// Add a provider, after those already added.
    pub fn add<P: ServiceProvider>(&mut self, provider: P) -> &mut Self {
        self.0.push(Provider {
            name: type_name::<P>(),
            provider: Arc::new(provider),
        });
        self
    }

    /// The providers' names, in order.
    pub fn names(&self) -> impl ExactSizeIterator<Item = &'static str> {
        self.0.iter().map(|provider| provider.name)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Provider> {
        self.0.iter()
    }
}

impl fmt::Debug for Providers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.names()).finish()
    }
}
