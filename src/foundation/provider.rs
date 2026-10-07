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
/// order the providers were added, after the framework's internal providers.
/// When the application is created:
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

    /// Register event listeners with the final configuration, before services build.
    /// Tagged listeners in `app` are discovered after every provider's hook,
    /// followed by the application's `with_events` hooks.
    ///
    /// ```
    /// use laravel::{prelude::*, event::{Dispatcher, Event}};
    /// struct OrderPlaced;
    /// async fn record(_: Event<OrderPlaced>) {}
    /// struct OrdersProvider;
    /// impl ServiceProvider for OrdersProvider {
    ///     fn events(&self, events: &mut Dispatcher, _: &Config) { events.listen(record); }
    /// }
    /// ```
    fn events(&self, events: &mut crate::event::Dispatcher, config: &Config) {
        let _ = (events, config);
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

/// Framework providers run before package and application providers in every phase.
pub(super) fn framework() -> Providers {
    let mut providers = Providers::default();
    providers.add(super::commands::ConsoleServiceProvider);
    providers
}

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

    pub(super) fn extend(&mut self, providers: Self) {
        self.0.extend(providers.0);
    }
}

impl fmt::Debug for Providers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.names()).finish()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::Application;
    use crate::console::{Console, clap};
    use crate::container::Inject;
    use crate::testing::MakesConsoleRequests;

    struct Origin(Vec<&'static str>);

    struct RecordingProvider {
        name: &'static str,
        events: Arc<Mutex<Vec<String>>>,
    }

    impl RecordingProvider {
        fn record(&self, phase: &str) {
            self.events.lock().unwrap().push(format!("{}:{phase}", self.name));
        }

        fn configured(&self, phase: &str, config: &Config) {
            assert_eq!(config.app.name, "final");
            self.record(phase);
        }
    }

    impl ServiceProvider for RecordingProvider {
        fn config(&self, config: &mut Config, _: &Env) {
            self.record("config");
            config.app.name = self.name.to_owned();
        }

        fn events(&self, _: &mut crate::event::Dispatcher, config: &Config) {
            self.configured("events", config);
        }

        fn register(&self, services: &mut Registrar) {
            self.configured("register", services.config());
            services.instance(Origin(vec![self.name]));
        }

        fn middleware(&self, _: &mut MiddlewareConfig, config: &Config) {
            self.configured("middleware", config);
        }

        fn routes(&self, routing: &mut Routing, config: &Config) {
            self.configured("routes", config);
            let name = self.name;
            routing.api(move |route| {
                route.get(&format!("/{name}"), || async { "hello" });
            });
        }

        fn views(&self, _: &mut ViewConfig, config: &Config) {
            self.configured("views", config);
        }

        fn logging(&self, _: &mut LogLayers, config: &Config) {
            self.configured("logging", config);
        }

        fn exceptions(&self, _: &mut Exceptions, config: &Config) {
            self.configured("exceptions", config);
        }

        fn commands(&self, commands: &mut Commands, config: &Config) {
            self.configured("commands", config);
            commands.add::<Inspect>();
        }

        fn boot(&self, services: &mut Container) -> Result<()> {
            self.configured("boot", services.config());
            services.resolve_mut::<Origin>().0.push(self.name);
            Ok(())
        }
    }

    #[derive(clap::Parser)]
    #[command(name = "inspect")]
    struct Inspect;

    #[crate::console::command]
    impl Inspect {
        async fn handle(self, app: &Application, origin: Inject<Origin>, console: &mut Console) -> Result<()> {
            assert_eq!(origin.0, ["application", "first", "second", "package", "booted"]);
            assert_eq!(app.routes().len(), 3);
            console.line("booted")?;
            Ok(())
        }
    }

    #[tokio::test]
    async fn multiple_framework_providers_share_every_phase_and_boot_before_application_callbacks() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let mut builder = Application::configure().with_env(Env::default());
        for name in ["first", "second"] {
            builder.framework_providers.add(RecordingProvider {
                name,
                events: Arc::clone(&events),
            });
        }
        let configuring = Arc::clone(&events);
        let registering_listeners = Arc::clone(&events);
        let registering = Arc::clone(&events);
        let booting = Arc::clone(&events);
        let app = builder
            .with_providers(|providers| {
                providers.add(RecordingProvider {
                    name: "package",
                    events: Arc::clone(&events),
                });
            })
            .with_config(move |config, _| {
                configuring.lock().unwrap().push("application:config".to_owned());
                config.app.name = "final".to_owned();
            })
            .with_events(move |_, config| {
                assert_eq!(config.app.name, "final");
                registering_listeners
                    .lock()
                    .unwrap()
                    .push("application:events".to_owned());
            })
            .with_services(move |services| {
                registering.lock().unwrap().push("application:register".to_owned());
                services.instance(Origin(vec!["application"]));
            })
            .booted(move |services| {
                booting.lock().unwrap().push("application:boot".to_owned());
                services.resolve_mut::<Origin>().0.push("booted");
            })
            .create();
        assert_eq!(app.providers().names().count(), 1);
        app.command("inspect")
            .await
            .assert_successful()
            .assert_output_contains("booted");
        app.command("list")
            .await
            .assert_successful()
            .assert_output_contains("route:list");
        let expected = [
            "config",
            "events",
            "register",
            "middleware",
            "routes",
            "views",
            "logging",
            "exceptions",
            "commands",
            "boot",
        ]
        .into_iter()
        .flat_map(|phase| {
            ["first", "second", "package"]
                .into_iter()
                .chain(matches!(phase, "config" | "events" | "register" | "boot").then_some("application"))
                .map(move |provider| format!("{provider}:{phase}"))
        })
        .collect::<Vec<_>>();
        assert_eq!(*events.lock().unwrap(), expected);
    }

    #[derive(clap::Parser)]
    #[command(name = "binary:name")]
    struct BinaryName;

    #[crate::console::command]
    impl BinaryName {
        async fn handle(self, console: &mut Console) -> Result<()> {
            tokio::task::yield_now().await;
            console.line(crate::console::commands().get_bin_name().unwrap())?;
            Ok(())
        }
    }

    #[tokio::test]
    async fn command_metadata_retains_the_executable_name_per_invocation() {
        let app = Application::configure()
            .with_env(Env::default())
            .with_commands(|commands, _| {
                commands.add::<BinaryName>();
            })
            .create();
        let first = async {
            let mut console = Console::captured();
            let code = app
                .run_command("first".into(), Ok(vec!["binary:name".into()]), &mut console)
                .await;
            assert_eq!(code, 0);
            assert_eq!(console.into_output().0.trim(), "first");
        };
        let second = async {
            let mut console = Console::captured();
            let code = app
                .run_command("second".into(), Ok(vec!["binary:name".into()]), &mut console)
                .await;
            assert_eq!(code, 0);
            assert_eq!(console.into_output().0.trim(), "second");
        };
        tokio::join!(first, second);
    }

    #[tokio::test]
    async fn framework_provider_boot_failures_prevent_command_execution_and_help() {
        struct FailingProvider;

        impl ServiceProvider for FailingProvider {
            fn boot(&self, _: &mut Container) -> Result<()> {
                Err(anyhow::anyhow!("internal boot failed").into())
            }
        }

        let mut builder = Application::configure().with_env(Env::default());
        builder.framework_providers.add(FailingProvider);
        let app = builder.create();
        for invocation in ["list", "serve --help"] {
            app.command(invocation)
                .await
                .assert_exit_code(1)
                .assert_error_output_contains("FailingProvider")
                .assert_error_output_contains("internal boot failed");
        }
    }
}
