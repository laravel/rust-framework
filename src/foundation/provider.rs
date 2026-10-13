//! Service providers: how packages, and the application itself, add
//! services, config, routes and middleware.

use std::any::{TypeId, type_name};
use std::fmt;
use std::sync::Arc;

use crate::config::{Config, Env};
use crate::container::{Container, Registrar};
use crate::error::Result;

/// Adds services, config, routes and middleware to an application: a
/// package's entry point. An application needs none of its own: its
/// builder has callbacks for the same registrations, such as
/// [`with_services`](super::ApplicationBuilder::with_services) and
/// [`booted`](super::ApplicationBuilder::booted), which run after every
/// provider's.
///
/// Every method is optional, and each runs for every provider in the
/// order of internal, discovered, then explicit providers. Each provider type
/// runs once per application; its first instance wins.
/// When the application is created:
///
/// 1. `config` sets the provider's config defaults;
/// 2. the application's config files replace what they need;
/// 3. `register` declares services, routes, views and other definitions with
///    the final config, before the application's registration callbacks.
///
/// When the application boots, services are built, then `boot` runs.
///
/// ```
/// use laravel::config::{Config, Env};
/// use laravel::container::{Container, Inject, Registrar};
/// use laravel::foundation::ServiceProvider;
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
///
///         if app.config().section::<StripeConfig>().webhooks {
///             app.routing().web(|route| {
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

    /// Declare services and configure the application's subsystem builders
    /// through [`Registrar`]. Configuration is final; services aren't built
    /// yet, so factories resolve dependencies rather than this hook.
    /// Application callbacks run after every provider and can override registrations.
    fn register(&self, app: &mut Registrar) {
        let _ = app;
    }

    /// Validate services and initialize integrations once every provider
    /// has registered and every service is built. Services are shared;
    /// configure them in their factories, not by mutating them here.
    /// The application's `booted` callbacks run after every provider's.
    ///
    /// # Errors
    ///
    /// An error stops the application from booting.
    fn boot(&self, app: &Container) -> Result<()> {
        let _ = app;
        Ok(())
    }
}

/// A provider, with its name for error messages.
#[derive(Clone)]
pub(crate) struct Provider {
    id: TypeId,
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
    providers.add(crate::view::ViewServiceProvider);
    #[cfg(feature = "database")]
    providers.add(crate::db::DatabaseServiceProvider);
    providers.add(crate::cache::CacheServiceProvider);
    providers
}

impl Providers {
    /// Add a provider after those already added. The first instance of each type wins.
    pub fn add<P: ServiceProvider>(&mut self, provider: P) -> &mut Self {
        if self.0.iter().any(|entry| entry.id == TypeId::of::<P>()) {
            return self;
        }

        self.0.push(Provider {
            id: TypeId::of::<P>(),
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
        for provider in providers.0 {
            if !self.0.iter().any(|entry| entry.id == provider.id) {
                self.0.push(provider);
            }
        }
    }

    pub(super) fn without(&mut self, providers: &Self) {
        self.0
            .retain(|provider| !providers.0.iter().any(|entry| entry.id == provider.id));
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

    struct Origin(Mutex<Vec<&'static str>>);

    struct RecordingProvider<const ID: usize> {
        name: &'static str,
        events: Arc<Mutex<Vec<String>>>,
    }

    impl<const ID: usize> RecordingProvider<ID> {
        fn record(&self, phase: &str) {
            self.events.lock().unwrap().push(format!("{}:{phase}", self.name));
        }

        fn configured(&self, phase: &str, config: &Config) {
            assert_eq!(config.app.name, "final");
            self.record(phase);
        }
    }

    impl<const ID: usize> ServiceProvider for RecordingProvider<ID> {
        fn config(&self, config: &mut Config, _: &Env) {
            self.record("config");
            config.app.name = self.name.to_owned();
        }

        fn register(&self, services: &mut Registrar) {
            self.configured("register", services.config());
            services.instance(Origin(Mutex::new(vec![self.name])));
            let name = self.name;
            services.routing().api(move |route| {
                route.get(&format!("/{name}"), || async { "hello" });
            });
            services.commands().add::<Inspect>();
        }

        fn boot(&self, services: &Container) -> Result<()> {
            self.configured("boot", services.config());
            services.resolve::<Origin>().0.lock().unwrap().push(self.name);
            Ok(())
        }
    }

    #[derive(clap::Parser)]
    #[command(name = "inspect")]
    struct Inspect;

    #[crate::console::command]
    impl Inspect {
        async fn handle(self, app: &Application, origin: Inject<Origin>, console: &mut Console) -> Result<()> {
            assert_eq!(
                *origin.0.lock().unwrap(),
                ["application", "first", "second", "package", "booted"]
            );
            assert_eq!(app.routes().len(), 3);
            console.line("booted")?;
            Ok(())
        }
    }

    #[tokio::test]
    async fn multiple_framework_providers_share_every_phase_and_boot_before_application_callbacks() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let mut builder = Application::configure().with_env(Env::default());
        builder.framework_providers.add(RecordingProvider::<0> {
            name: "first",
            events: Arc::clone(&events),
        });
        builder.framework_providers.add(RecordingProvider::<1> {
            name: "second",
            events: Arc::clone(&events),
        });
        let configuring = Arc::clone(&events);
        let registering_listeners = Arc::clone(&events);
        let registering = Arc::clone(&events);
        let booting = Arc::clone(&events);
        let app = builder
            .with_discovered_providers(|providers| {
                providers.add(RecordingProvider::<2> {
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
                services.instance(Origin(Mutex::new(vec!["application"])));
            })
            .booted(move |services| {
                booting.lock().unwrap().push("application:boot".to_owned());
                services.resolve::<Origin>().0.lock().unwrap().push("booted");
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
        let expected = ["config", "register", "events", "boot"]
            .into_iter()
            .flat_map(|phase| {
                ["first", "second", "package"]
                    .into_iter()
                    .filter(move |_| phase != "events")
                    .chain(std::iter::once("application"))
                    .map(move |provider| format!("{provider}:{phase}"))
            })
            .collect::<Vec<_>>();
        assert_eq!(*events.lock().unwrap(), expected);
    }

    #[tokio::test]
    async fn discovered_providers_run_before_explicit_providers_and_types_run_once_per_application() {
        struct Recorded<const ID: usize> {
            name: &'static str,
            events: Arc<Mutex<Vec<String>>>,
            boots: Mutex<usize>,
        }

        impl<const ID: usize> ServiceProvider for Recorded<ID> {
            fn config(&self, _: &mut Config, _: &Env) {
                self.events.lock().unwrap().push(format!("{}:config", self.name));
            }

            fn register(&self, _: &mut Registrar) {
                self.events.lock().unwrap().push(format!("{}:register", self.name));
            }

            fn boot(&self, _: &Container) -> Result<()> {
                let mut boots = self.boots.lock().unwrap();
                *boots += 1;
                assert_eq!(*boots, 1);
                self.events.lock().unwrap().push(format!("{}:boot", self.name));
                Ok(())
            }
        }

        let events = Arc::new(Mutex::new(Vec::new()));
        for _ in 0..2 {
            let app = Application::configure()
                .with_env(Env::default())
                .with_providers(|providers| {
                    providers.add(Recorded::<0> {
                        name: "duplicate",
                        events: Arc::clone(&events),
                        boots: Mutex::new(0),
                    });
                    providers.add(Recorded::<1> {
                        name: "explicit",
                        events: Arc::clone(&events),
                        boots: Mutex::new(0),
                    });
                })
                .with_discovered_providers(|providers| {
                    providers.add(Recorded::<0> {
                        name: "discovered",
                        events: Arc::clone(&events),
                        boots: Mutex::new(0),
                    });
                    providers.add(Recorded::<0> {
                        name: "duplicate",
                        events: Arc::clone(&events),
                        boots: Mutex::new(0),
                    });
                })
                .create();

            assert_eq!(app.providers().names().count(), 2);
            app.boot().await.unwrap();
            app.boot().await.unwrap();
        }

        let expected: Vec<_> = (0..2)
            .flat_map(|_| {
                ["config", "register", "boot"]
                    .into_iter()
                    .flat_map(|phase| ["discovered", "explicit"].map(|name| format!("{name}:{phase}")))
            })
            .collect();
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
            fn boot(&self, _: &Container) -> Result<()> {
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
