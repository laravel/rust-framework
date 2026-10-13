//! The application: configuring, building and running it.

mod boot;
mod commands;
mod console;
pub(crate) use console::shutdown_signal;
mod kernel;
mod logging;
mod packages;
mod provider;
mod shutdown;

use std::sync::Arc;

pub(crate) use self::boot::Boot;
pub use self::boot::BootResult;
use self::kernel::Kernel;
pub use self::logging::{LogGuard, LogLayers, LoggingError};
pub use self::packages::{package, register_packages};
pub use self::provider::{Providers, ServiceProvider};
pub(crate) use self::shutdown::{Background, Shutdown};
use crate::clock::Clock;
use crate::config::{Config, Env, InvalidEnv};
use crate::console::Commands;
use crate::container::{self, Container, Inject, Registrar};
use crate::context::{Context, Shared};
use crate::crypt::{AppEncrypter, Encrypter, KeyError};
use crate::embed::Embedded;
use crate::error::Result;
use crate::event::Dispatcher;
use crate::exceptions::{ExceptionHandler, Exceptions, ResponseBoundary};
use crate::http::MiddlewareConfig;
use crate::routing::assets::Assets;
use crate::routing::{Group, RouteFiles, RouteTable, Router, join, table};
use crate::schedule::Schedule;
use crate::session::Drivers;
use crate::view::ViewConfig;

/// A Laravel Omega application.
///
/// ```no_run
/// use std::process::ExitCode;
///
/// use laravel::Application;
/// use laravel::routing::Router;
///
/// fn web(route: &mut Router) {
///     route.get("/", || async { "Hello from Laravel Omega" });
/// }
///
/// fn main() -> ExitCode {
///     Application::configure()
///         .with_routing(|routing, _| {
///             routing.web(web);
///         })
///         .create()
///         .run()
/// }
/// ```
///
/// [`Application::run`] serves it, or runs a console command such as
/// `route:list`. In tests, send requests to it directly with
/// [`MakesHttpRequests`](crate::testing::MakesHttpRequests)'s `get` and
/// friends.
#[derive(Debug, Clone)]
pub struct Application {
    router: axum::Router,
    shared: Arc<Shared>,
    providers: Providers,
    log_layers: Arc<logging::PendingLayers>,
    /// The `.env` file's contents, for [`run`](Self::run) to load into the
    /// process's environment.
    dotenv: Option<Arc<str>>,
}

impl Application {
    /// Start configuring an application. Its configuration is read from
    /// the environment and `.env` when it's created.
    pub fn configure() -> ApplicationBuilder {
        ApplicationBuilder {
            env: None,
            config_files: Vec::new(),
            middleware: Vec::new(),
            logging: Vec::new(),
            views: Vec::new(),
            services: Vec::new(),
            booted: Vec::new(),
            providers: Providers::default(),
            discovered_providers: Providers::default(),
            framework_providers: provider::framework(),
            routing: Vec::new(),
            exceptions: Vec::new(),
            commands: Vec::new(),
            events: Vec::new(),
            sessions: Vec::new(),
            cache: Vec::new(),
            schedule: Vec::new(),
        }
    }

    /// Boot the application: build every service, then boot every provider.
    /// Serving boots first, and so does the first test request; call this
    /// to serve the application yourself, from [`Application::into_router`].
    ///
    /// Booting happens once: later calls return the first result.
    ///
    /// # Errors
    ///
    /// Fails when a service is missing, depends on itself or fails to
    /// build, or a provider fails to boot.
    pub async fn boot(&self) -> Result<()> {
        self.shared.boot.services().await.map(|_| ())
    }

    /// Run work inside the application, the way it runs a request:
    /// helpers such as [`resolve`](crate::resolve), [`url::route`](crate::url::route)
    /// and [`once`](crate::once) work inside it, and `once` keeps its
    /// results until it ends. There's no request, so URLs start with
    /// `APP_URL`, and request helpers such as [`laravel::cookie`](crate::cookie)
    /// can't be used.
    ///
    /// ```no_run
    /// # pub struct Teams;
    /// # impl Teams { async fn current(&self) -> Option<String> { None } }
    /// pub async fn current_team() -> Option<String> {
    ///     laravel::once(|| async { laravel::resolve::<Teams>().current().await }).await
    /// }
    ///
    /// # async fn test(app: laravel::Application) {
    /// let team = app.scope(current_team()).await;
    /// # }
    /// ```
    ///
    /// Boots the application first, if it hasn't yet.
    ///
    /// # Panics
    ///
    /// Panics when the application fails to boot. Call [`Application::boot`]
    /// first to handle the error instead.
    pub async fn scope<F: Future>(&self, future: F) -> F::Output {
        if let Err(error) = self.boot().await {
            panic!("The application failed to boot: {error}");
        }

        Context::new(Arc::clone(&self.shared), None).scope(future).await
    }

    /// One of the application's services: the same instance handlers get
    /// with [`Inject`], for code that holds the application rather than handling
    /// a request, such as a test seeding data.
    ///
    /// ```no_run
    /// # pub struct Posts;
    /// # impl Posts { async fn create(&self, title: &str) {} }
    /// # async fn test(app: laravel::Application) {
    /// let posts = app.resolve::<Posts>().await;
    /// posts.create("Hello").await;
    /// # }
    /// ```
    ///
    /// Boots the application first, if it hasn't yet. Calling the service
    /// happens outside the application, so a service whose methods use
    /// helpers such as [`url::route`](crate::url::route) or [`once`](crate::once)
    /// should be called inside [`scope`](Self::scope) instead.
    ///
    /// # Panics
    ///
    /// Panics when the application fails to boot, or when no service provider
    /// registered the service.
    pub async fn resolve<T: ?Sized + Send + Sync + 'static>(&self) -> Inject<T> {
        let services = match self.shared.boot.services().await {
            Ok(services) => services,
            Err(error) => panic!("The application failed to boot: {error}"),
        };

        container::inject(&services).unwrap_or_else(|| panic!("{}", container::missing::<T>()))
    }

    /// The discovered and explicitly registered providers, in order, excluding internal providers.
    pub fn providers(&self) -> &Providers {
        &self.providers
    }

    /// The application's routes.
    pub fn routes(&self) -> &RouteTable {
        &self.shared.routes
    }

    /// The application's configuration.
    pub fn config(&self) -> &Config {
        &self.shared.config
    }

    /// The application's clock, which tests may stop.
    pub(crate) fn clock(&self) -> &Clock {
        &self.shared.clock
    }

    /// Begin to stop, as the server does on a signal.
    #[cfg(test)]
    pub(crate) fn begin_shutdown(&self) {
        self.shared.shutdown.begin();
    }

    /// Cut off the requests still running, as the server does at the end
    /// of its grace period.
    #[cfg(test)]
    pub(crate) fn cut_off_requests(&self) {
        self.shared.shutdown.cut_off();
    }

    /// The application's encrypter.
    ///
    /// # Errors
    ///
    /// Fails when the application has no encryption key.
    pub fn encrypter(&self) -> Result<&Encrypter, KeyError> {
        self.shared.encrypter.get()
    }

    /// The underlying Axum router, to serve the application yourself.
    pub fn into_router(self) -> axum::Router {
        self.router
    }

    pub(crate) fn router(&self) -> &axum::Router {
        &self.router
    }

    pub(crate) fn route_table(&self) -> Arc<RouteTable> {
        Arc::clone(&self.shared.routes)
    }
}

type ConfigFile = Box<dyn FnOnce(&mut Config, &Env)>;
type RoutingFile = Box<dyn FnOnce(&mut Routing, &Config)>;
type MiddlewareFile = Box<dyn FnOnce(&mut MiddlewareConfig, &Config)>;
type LoggingFile = Box<dyn FnOnce(&mut LogLayers, &Config)>;
type ServicesFile = Box<dyn FnOnce(&mut Registrar)>;
type ExceptionsFile = Box<dyn FnOnce(&mut Exceptions, &Config)>;
type ViewsFile = Box<dyn FnOnce(&mut ViewConfig, &Config)>;
type EventsFile = Box<dyn FnOnce(&mut Dispatcher, &Config)>;
type SessionsFile = Box<dyn FnOnce(&mut Drivers, &Config)>;
type CacheFile = Box<dyn FnOnce(&mut crate::cache::Drivers, &Config)>;
type CommandsFile = Box<dyn FnOnce(&mut Commands, &Config)>;
type ScheduleFile = Box<dyn FnOnce(&mut Schedule, &Config)>;

/// Configures an [`Application`].
#[must_use = "an application builder does nothing until `.create()` is called"]
pub struct ApplicationBuilder {
    env: Option<Env>,
    config_files: Vec<ConfigFile>,
    middleware: Vec<MiddlewareFile>,
    logging: Vec<LoggingFile>,
    views: Vec<ViewsFile>,
    services: Vec<ServicesFile>,
    booted: Vec<boot::Booted>,
    providers: Providers,
    discovered_providers: Providers,
    framework_providers: Providers,
    routing: Vec<RoutingFile>,
    exceptions: Vec<ExceptionsFile>,
    commands: Vec<CommandsFile>,
    events: Vec<EventsFile>,
    sessions: Vec<SessionsFile>,
    cache: Vec<CacheFile>,
    schedule: Vec<ScheduleFile>,
}

impl ApplicationBuilder {
    /// Read configuration from this environment, instead of the process's
    /// and `.env`: for tests that need specific variables.
    pub fn with_env(mut self, env: Env) -> Self {
        self.env = Some(env);
        self
    }

    /// Adjust the configuration read from the environment. Config files
    /// run after every service provider has set its config defaults, so
    /// they can replace them, and before providers register services.
    pub fn with_config(mut self, configure: impl FnOnce(&mut Config, &Env) + 'static) -> Self {
        self.config_files.push(Box::new(configure));
        self
    }

    /// Add service providers: packages' and the application's own, which
    /// run in the order they are added, after internal and discovered providers.
    /// The first instance of each provider type wins.
    pub fn with_providers(mut self, configure: impl FnOnce(&mut Providers)) -> Self {
        configure(&mut self.providers);
        self
    }

    /// Add discovered package providers before explicitly registered providers.
    ///
    /// Pass [`register_packages!`] here to use the code from the application's
    /// build script. The position of this method in the builder chain does not
    /// change the provider order. Each application gets its own provider instances.
    ///
    /// ```
    /// use laravel::{Application, foundation::ServiceProvider};
    /// struct PackageProvider;
    /// impl ServiceProvider for PackageProvider {}
    /// Application::configure().with_discovered_providers(|providers| {
    ///     providers.add(PackageProvider);
    /// });
    /// ```
    pub fn with_discovered_providers(mut self, configure: impl FnOnce(&mut Providers)) -> Self {
        configure(&mut self.discovered_providers);
        self
    }

    /// Register the application's services, as a provider's `register`
    /// does. Runs after every service provider has registered its own, so
    /// registering a type again replaces a package's service.
    ///
    /// ```
    /// use laravel::Application;
    /// # pub struct Clock;
    /// # impl Clock { fn system() -> Self { Clock } }
    ///
    /// Application::configure()
    ///     .with_services(|app| {
    ///         app.instance(Clock::system());
    ///     })
    ///     # ;
    /// ```
    pub fn with_services(mut self, register: impl FnOnce(&mut Registrar) + 'static) -> Self {
        self.services.push(Box::new(register));
        self
    }

    /// Register event listeners with the final configuration, after every provider's
    /// registrations and automatic discovery of tagged listeners in the `app` crate.
    /// Listeners run in the order they are registered.
    ///
    /// ```
    /// use laravel::{Application, event::Event};
    /// struct OrderPlaced;
    /// async fn record(_: Event<OrderPlaced>) {}
    /// Application::configure().with_events(|events, _| { events.listen(record); });
    /// ```
    pub fn with_events(mut self, configure: impl FnOnce(&mut Dispatcher, &Config) + 'static) -> Self {
        self.events.push(Box::new(configure));
        self
    }

    /// Register session drivers after every provider's registrations.
    /// Application registrations replace package defaults of the same name.
    ///
    /// ```
    /// use laravel::{Application, session::MemoryStore};
    /// Application::configure().with_services(|app| {
    ///     app.singleton(|_| async { Ok(MemoryStore::default()) });
    /// }).with_sessions(|sessions, _| {
    ///     sessions.extend("shared", |app| async move { app.resolve::<MemoryStore>().await });
    /// });
    /// ```
    pub fn with_sessions(mut self, configure: impl FnOnce(&mut Drivers, &Config) + 'static) -> Self {
        self.sessions.push(Box::new(configure));
        self
    }

    /// Register cache drivers after every provider's registrations.
    /// Application registrations replace package defaults of the same name.
    ///
    /// ```
    /// use laravel::{Application, cache::MemoryStore, config::cache::StoreConfig};
    /// Application::configure().with_config(|config, _| {
    ///     config.cache.add_store("shared", StoreConfig::custom("shared"));
    /// }).with_cache(|cache, _| {
    ///     cache.extend("shared", |_app, _store| async { Ok(MemoryStore::default()) });
    /// });
    /// ```
    pub fn with_cache(mut self, configure: impl FnOnce(&mut crate::cache::Drivers, &Config) + 'static) -> Self {
        self.cache.push(Box::new(configure));
        self
    }

    /// Validate shared services and initialize integrations after all
    /// services are built and providers have booted. Configure services in
    /// their factories. Callbacks run once, in registration order.
    ///
    /// A callback returns nothing, or an [`laravel::Result`](crate::Result)
    /// when it can fail. An error stops the application from booting.
    ///
    /// ```
    /// use laravel::Application;
    /// # pub struct Mailer;
    /// # impl Mailer { fn validate(&self) -> laravel::Result<()> { Ok(()) } }
    ///
    /// Application::configure()
    ///     .booted(|app| {
    ///         app.resolve::<Mailer>().validate()?;
    ///         Ok(())
    ///     })
    ///     # ;
    /// ```
    pub fn booted<R: BootResult>(mut self, booted: impl FnOnce(&Container) -> R + Send + 'static) -> Self {
        self.booted.push(Box::new(|app| booted(app).into_result()));
        self
    }

    /// Register the route files, and the health check. Runs after every
    /// service provider has added its routes, with the final config, so it
    /// can decide which routes to add.
    pub fn with_routing(mut self, configure: impl FnOnce(&mut Routing, &Config) + 'static) -> Self {
        self.routing.push(Box::new(configure));
        self
    }

    /// Configure global middleware and the `web` and `api` groups. This
    /// runs after every service provider's middleware, so it can remove
    /// what a provider added, with the final config, so it can decide which
    /// middleware to add.
    ///
    /// ```
    /// use laravel::Application;
    /// # use laravel::http::{Middleware, Next, Response};
    /// # struct Debugbar;
    /// # impl Middleware for Debugbar {
    /// #     async fn handle(&self, request: laravel::Request, next: Next) -> laravel::Result<Response> {
    /// #         Ok(next.run(request).await)
    /// #     }
    /// # }
    ///
    /// Application::configure()
    ///     .with_middleware(|middleware, config| {
    ///         if config.app.debug {
    ///             middleware.web(|web| {
    ///                 web.append(Debugbar);
    ///             });
    ///         }
    ///     })
    ///     # ;
    /// ```
    pub fn with_middleware(mut self, configure: impl FnOnce(&mut MiddlewareConfig, &Config) + 'static) -> Self {
        self.middleware.push(Box::new(configure));
        self
    }

    /// Send log events to more places, alongside the configured channels:
    /// any `tracing` layer, such as Sentry's. Runs after every service
    /// provider has added its own, with the final config.
    pub fn with_logging(mut self, configure: impl FnOnce(&mut LogLayers, &Config) + 'static) -> Self {
        self.logging.push(Box::new(configure));
        self
    }

    /// Configure views: template engines, namespaces, and data shared with
    /// every view. Runs after every service provider's registrations.
    pub fn with_views(mut self, configure: impl FnOnce(&mut ViewConfig, &Config) + 'static) -> Self {
        self.views.push(Box::new(configure));
        self
    }

    /// Configure how errors are reported and rendered. Runs after every
    /// service provider's registrations, with the final config, so its
    /// statuses and renderers replace a package's.
    pub fn with_exceptions(mut self, configure: impl FnOnce(&mut Exceptions, &Config) + 'static) -> Self {
        self.exceptions.push(Box::new(configure));
        self
    }

    /// Register console commands with the final configuration. Runs after every
    /// service provider's [`register`](ServiceProvider::register) hook, so the
    /// application's commands replace package commands with the same name.
    pub fn with_commands(mut self, configure: impl FnOnce(&mut Commands, &Config) + 'static) -> Self {
        self.commands.push(Box::new(configure));
        self
    }

    /// Append scheduled tasks after every provider's registrations, with final configuration.
    /// Tasks execute sequentially in the application's `schedule:run` command.
    ///
    /// ```
    /// laravel::Application::configure().with_schedule(|schedule, _| {
    ///     schedule.call(|| async {}).name("prune").daily();
    /// });
    /// ```
    pub fn with_schedule(mut self, configure: impl FnOnce(&mut Schedule, &Config) + 'static) -> Self {
        self.schedule.push(Box::new(configure));
        self
    }

    /// Build the application, for tests and anywhere a startup failure
    /// may panic. A binary's `main` uses [`ApplicationBuilder::try_create`],
    /// to print the failure instead.
    ///
    /// # Panics
    ///
    /// Panics with the [`StartupError`]. Like a compile error, it happens
    /// on startup and in every test, never in the middle of a request.
    #[track_caller]
    pub fn create(self) -> Application {
        match self.try_create() {
            Ok(application) => application,
            Err(error) => panic!("{error}"),
        }
    }

    /// Build the application.
    ///
    /// ```no_run
    /// use std::process::ExitCode;
    ///
    /// fn main() -> ExitCode {
    ///     match laravel::Application::configure().try_create() {
    ///         Ok(app) => app.run(),
    ///         Err(error) => {
    ///             eprintln!("{error}");
    ///             ExitCode::FAILURE
    ///         }
    ///     }
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when environment variables are invalid for their settings,
    /// such as `APP_DEBUG=maybe`, or when routes are invalid, such as two
    /// routes for the same method and URI. Each lists every problem of its kind.
    pub fn try_create(self) -> Result<Application, StartupError> {
        crate::exceptions::panic::capture_locations();

        let mut application_providers = self.discovered_providers;
        application_providers.extend(self.providers);
        application_providers.without(&self.framework_providers);
        let mut providers = self.framework_providers;
        providers.extend(application_providers.clone());

        // Apply provider defaults before application overrides; registration hooks receive the final config...
        let mut env = self.env.unwrap_or_else(Env::from_process);
        let mut config = Config::from_env(&env);
        for provider in providers.iter() {
            provider.provider.config(&mut config, &env);
        }
        for configure in self.config_files {
            configure(&mut config, &env);
        }

        // Validate after the framework, providers and config files have read their environment values...
        env.validate()?;
        let dotenv = env.take_dotenv().map(Arc::from);
        if let Some(destination) = config.logging.duplicate_destination() {
            return Err(StartupError::DuplicateLogChannel(destination.name()));
        }

        let config = Arc::new(config);
        let mut registrar = Registrar::new(Arc::clone(&config));
        for provider in providers.iter() {
            registrar.provider(Some(provider.name));
            provider.provider.register(&mut registrar);
        }
        registrar.provider(None);
        for register in self.services {
            register(&mut registrar);
        }

        registrar.events.discover("app");
        for configure in self.events {
            configure(&mut registrar.events, &config);
        }
        for configure in self.sessions {
            configure(&mut registrar.sessions, &config);
        }
        std::mem::take(&mut registrar.sessions)
            .register(&mut registrar)
            .map_err(|error| StartupError::Session(error.to_string()))?;
        for configure in self.cache {
            configure(&mut registrar.cache, &config);
        }
        std::mem::take(&mut registrar.cache)
            .register(&mut registrar)
            .map_err(|error| StartupError::Cache(error.to_string()))?;
        for configure in self.middleware {
            configure(&mut registrar.middleware, &config);
        }
        for configure in self.routing {
            configure(&mut registrar.routing, &config);
        }
        for configure in self.views {
            configure(&mut registrar.views, &config);
        }
        for configure in self.logging {
            configure(&mut registrar.logging, &config);
        }
        for configure in self.exceptions {
            configure(&mut registrar.exceptions, &config);
        }
        for configure in self.commands {
            configure(&mut registrar.commands, &config);
        }
        for configure in self.schedule {
            configure(&mut registrar.schedule, &config);
        }
        registrar.commands.validate().map_err(StartupError::Commands)?;
        registrar
            .schedule
            .validate(&registrar.commands)
            .map_err(StartupError::Schedule)?;
        let schedule = std::mem::take(&mut registrar.schedule);
        registrar.instance(schedule);

        registrar.register_events();
        let Registrar {
            bindings,
            middleware,
            mut routing,
            views,
            logging: log_layers,
            exceptions,
            commands,
            ..
        } = registrar;
        let views = views.build(&config);

        // Defer key errors until encryption is used so key:generate can repair invalid or missing keys...
        let encrypter = Encrypter::from_config(&config.app);
        let handler = Arc::new(ExceptionHandler::new(exceptions, config.app.debug));
        let boundary = ResponseBoundary::new(Arc::clone(&handler));

        let health_path = routing.health.clone();
        let assets = Arc::new(Assets::new(std::mem::take(&mut routing.assets), config.app.debug));
        let files = routing.collect();
        let (router, table) = table::compile(
            files,
            &middleware,
            &boundary,
            &config.app.public_path(""),
            Arc::clone(&assets),
        )
        .map_err(StartupError::Routes)?;

        let shared = Arc::new(Shared {
            commands,
            routes: Arc::new(table),
            boot: Arc::new(Boot::new(Arc::clone(&config), bindings, providers, self.booted)),
            encrypter: AppEncrypter::new(encrypter),
            config,
            views,
            assets,
            exceptions: handler,
            shutdown: Shutdown::new(),
            clock: Clock::default(),
        });
        let router = middleware.global.apply_to_router(router);
        let kernel = Kernel {
            app: Arc::clone(&shared),
            proxies: middleware.proxies.on_laravel_cloud(shared.config.app.laravel_cloud),
            health: health_path,
        };
        let router = kernel::wrap(router, kernel, boundary);

        Ok(Application {
            router,
            shared,
            providers: application_providers,
            log_layers: Arc::new(logging::PendingLayers::new(log_layers)),
            dotenv,
        })
    }
}

/// Why an application couldn't be created.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StartupError {
    /// Console command definitions conflict or contain invalid argument declarations.
    #[error("The application's console commands are invalid: {0}")]
    Commands(String),
    /// A scheduled task contains invalid frequencies, options or an unknown command.
    #[error("The application's schedule is invalid: {0}")]
    Schedule(String),
    /// The selected session driver is not registered.
    #[error("The application's session driver is invalid: {0}")]
    Session(String),
    /// A cache store uses a driver that is not registered.
    #[error("The application's cache stores are invalid: {0}")]
    Cache(String),
    /// Environment variables are set to values that are invalid for their settings.
    #[error(transparent)]
    Env(#[from] InvalidEnv),
    /// Routes are invalid, such as two for the same method and URI.
    #[error("The application's routes are invalid:\n  - {}", .0.join("\n  - "))]
    Routes(Vec<String>),
    /// Two log channels write to the same destination, such as `stderr`.
    #[error("The `{0}` log channel is listed twice: each destination may have one channel")]
    DuplicateLogChannel(&'static str),
}

impl std::fmt::Debug for ApplicationBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApplicationBuilder")
            .field("env", &self.env)
            .field("providers", &self.providers)
            .finish_non_exhaustive()
    }
}

type RouteFile = Box<dyn FnOnce(&mut Router)>;

/// The application's route files.
#[derive(Default)]
pub struct Routing {
    files: Vec<(Option<Group>, RouteFile)>,
    api_prefix: Option<String>,
    health: Option<String>,
    assets: Vec<(String, Embedded)>,
}

impl Routing {
    /// Register web routes: pages and forms, with the `web` middleware group.
    pub fn web(&mut self, routes: impl FnOnce(&mut Router) + 'static) -> &mut Self {
        self.files.push((Some(Group::Web), Box::new(routes)));
        self
    }

    /// Register API routes, prefixed with `/api`, with the `api` middleware group.
    pub fn api(&mut self, routes: impl FnOnce(&mut Router) + 'static) -> &mut Self {
        self.files.push((Some(Group::Api), Box::new(routes)));
        self
    }

    /// Register routes without a middleware group.
    pub fn routes(&mut self, routes: impl FnOnce(&mut Router) + 'static) -> &mut Self {
        self.files.push((None, Box::new(routes)));
        self
    }

    /// Serve a package's assets, embedded with [`embed!`](crate::embed!),
    /// at `/vendor/<namespace>/<path>`.
    /// Link to them with [`url::vendor_asset`](crate::url::vendor_asset).
    ///
    /// A file in the application's `public/vendor/<namespace>` takes the
    /// place of the package's, and registering a namespace again replaces
    /// its assets.
    ///
    /// # Panics
    ///
    /// Panics when the namespace isn't a plain name, such as `inspire`.
    #[track_caller]
    pub fn assets(&mut self, namespace: &str, files: Embedded) -> &mut Self {
        assert!(
            crate::embed::is_plain_path(namespace) && !namespace.contains('/'),
            "`{namespace}` isn't an asset namespace: namespaces are plain names, like `inspire`"
        );
        self.assets.push((namespace.to_owned(), files));
        self
    }

    /// Answer health checks, such as a load balancer's, at this path:
    /// `200 OK` once the application has booted, and `503 Service
    /// Unavailable` if it can't.
    ///
    /// It's answered before any middleware, since load balancers often
    /// probe by IP address, and logged at the `debug` level, so frequent
    /// probes don't drown out other requests.
    pub fn health(&mut self, path: &str) -> &mut Self {
        self.health = Some(join("", path));
        self
    }

    /// Change the prefix of API routes (`/api` by default).
    pub fn api_prefix(&mut self, prefix: &str) -> &mut Self {
        self.api_prefix = Some(prefix.to_owned());
        self
    }

    fn collect(self) -> RouteFiles {
        let api_prefix = self.api_prefix.unwrap_or_else(|| "/api".to_owned());
        let mut files = RouteFiles {
            routes: Vec::new(),
            fallbacks: Vec::new(),
        };

        for (group, register) in self.files {
            let mut router = Router::default();

            match group {
                Some(Group::Api) => router.prefix(&api_prefix).group(register),
                _ => register(&mut router),
            }

            let (routes, fallbacks) = router.into_parts();
            files.routes.extend(routes.into_iter().map(|route| (group, route)));
            files
                .fallbacks
                .extend(fallbacks.into_iter().map(|fallback| (group, fallback)));
        }

        files
    }
}

impl std::fmt::Debug for Routing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Routing")
            .field("files", &self.files.len())
            .finish_non_exhaustive()
    }
}
