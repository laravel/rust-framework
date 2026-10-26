//! The application: configuring, building and running it.

mod boot;
mod commands;
mod console;
mod inspiring;
pub(crate) use console::shutdown_signal;
mod kernel;
pub(crate) mod logging;
#[cfg(feature = "opentelemetry")]
pub(crate) mod opentelemetry;
mod provider;
pub(crate) mod reload;
mod shutdown;

use std::future::Future;
use std::path::Path;
use std::process::ExitCode;
use std::sync::{Arc, Weak};

use futures_util::FutureExt;

pub(crate) use self::boot::Boot;
pub use self::inspiring::Inspiring;
use self::kernel::Kernel;
pub(crate) use self::kernel::RecordRoot;
pub use self::logging::{LogGuard, LogLayers, LoggingError};
pub use self::provider::{Providers, ServiceProvider};
pub(crate) use self::shutdown::{Background, Shutdown};
use crate::cache::CacheManager;
use crate::clock::Clock;
use crate::config::{Config, Env, InvalidEnv};
use crate::console::Commands;
use crate::container::{self, CallbackResult, Container, Inject, Registrar, Services};
use crate::context::{Context, Shared};
use crate::crypt::{AppEncrypter, Cipher, Encrypter, KeyError};
use crate::embed::Embedded;
use crate::error::Result;
use crate::event::Dispatcher;
use crate::exceptions::{ExceptionHandler, Exceptions, ResponseBoundary};
use crate::http::MiddlewareConfig;
use crate::rate_limiter::Limiters;
use crate::routing::assets::Assets;
use crate::routing::{Group, RouteFiles, RouteTable, Router, join, table};
use crate::schedule::Schedule;
use crate::session::Drivers;
use crate::task::Ticks;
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
///         .run()
/// }
/// ```
///
/// [`Application::run`] serves it, or runs a console command such as
/// `route:list`. In tests, send requests to it directly with
/// [`MakesHttpRequests`](crate::testing::MakesHttpRequests)'s `get` and
/// other request methods.
#[derive(Debug, Clone)]
pub struct Application {
    router: axum::Router,
    shared: Arc<Shared>,
    providers: Providers,
    log_layers: Arc<logging::PendingLayers>,
    dotenv: Option<Arc<str>>,
}

impl Application {
    /// Start configuring an application. The application reads its
    /// configuration from the environment and `.env` when it's created.
    pub fn configure() -> ApplicationBuilder {
        ApplicationBuilder {
            env: None,
            env_vars: Vec::new(),
            config_files: Vec::new(),
            middleware: Vec::new(),
            logging: Vec::new(),
            views: Vec::new(),
            services: Vec::new(),
            booted: Vec::new(),
            providers: Providers::default(),
            framework_providers: provider::framework(),
            routing: Vec::new(),
            exceptions: Vec::new(),
            commands: Vec::new(),
            events: Vec::new(),
            auth: Vec::new(),
            sessions: Vec::new(),
            cache: Vec::new(),
            queue: Vec::new(),
            schedule: Vec::new(),
            ticks: Vec::new(),
            rate_limiters: Vec::new(),
        }
    }

    /// Boot the application: run every provider's `boot` hook, then the
    /// application's `booted` callbacks. Booting doesn't build services.
    /// Each service is built the first time it's resolved. Serving boots
    /// the application first, and so does the first test request. Call
    /// this to serve the application yourself from [`Application::into_router`].
    ///
    /// The application boots once, and later calls return the first result.
    ///
    /// # Errors
    ///
    /// Fails when a boot hook fails, when a service it resolves fails to
    /// build, or when the default cache store, or the rate limiter's store,
    /// isn't defined after every provider and `booted` callback has run.
    pub async fn boot(&self) -> Result<()> {
        self.shared.boot.run().await
    }

    /// Run work inside the application, the way it runs a request.
    /// Helpers such as [`resolve`](crate::resolve), [`url::route`](crate::url::route)
    /// and [`once`](crate::once()) work inside the future, and `once` keeps its
    /// results until the future ends. There's no request, so URLs start with
    /// `APP_URL`, and request helpers such as [`laravel::cookie`](crate::cookie)
    /// can't be used.
    ///
    /// ```no_run
    /// # pub struct Teams;
    /// # impl Teams { async fn current(&self) -> Option<String> { None } }
    /// pub async fn current_team() -> laravel::Result<Option<String>> {
    ///     laravel::once(|| async { Ok(laravel::resolve::<Teams>().await?.current().await) }).await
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
            panic!("the application failed to boot: {error}");
        }

        Context::new(Arc::clone(&self.shared), None).scope(future).await
    }

    /// One of the application's services, resolved using its binding's lifetime,
    /// for code that holds the application rather than handling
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
    /// Boots the application first, if it hasn't yet. Singletons are built once,
    /// and transient bindings are built on every resolution. Resolving needs no
    /// scope. If a service's methods use helpers such as [`url::route`](crate::url::route),
    /// [`once`](crate::once()) or cache stores, call those methods inside
    /// [`scope`](Self::scope). Tests with an `Application` argument already
    /// run in a scope.
    ///
    /// # Panics
    ///
    /// Panics when the application fails to boot, when no service provider
    /// registered the service, or when building it fails.
    pub async fn resolve<T: ?Sized + Send + Sync + 'static>(&self) -> Inject<T> {
        if let Err(error) = self.boot().await {
            panic!("the application failed to boot: {error}");
        }

        match container::inject(&self.shared.services).await {
            Ok(service) => service,
            Err(error) => panic!("{error}"),
        }
    }

    /// Run the [tick](crate::task::Ticks) named `name` once, in a context of
    /// its own, the way the server runs it, and return its result.
    /// Ticks don't run on their own in tests.
    ///
    /// # Errors
    ///
    /// Returns the tick's error, a panic in the tick as an error, or an
    /// error resolving a service it injects.
    ///
    /// # Panics
    ///
    /// Panics if the application fails to boot, or if no tick has this name.
    ///
    /// ```
    /// use laravel::time::ToSpan;
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> laravel::Result<()> {
    /// let app = laravel::Application::configure()
    ///     .with_ticks(|ticks, _| {
    ///         ticks.every(1.minute(), || async {}).name("prune-cache");
    ///     })
    ///     .create();
    ///
    /// app.tick("prune-cache").await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn tick(&self, name: &str) -> crate::Result<()> {
        if let Err(error) = self.boot().await {
            panic!("the application failed to boot: {error}");
        }

        match crate::task::ticks::run_named(&self.shared, name).await {
            Some(result) => result,
            None => panic!("no tick is named `{name}`"),
        }
    }

    /// The explicitly registered service providers, in order, excluding internal providers.
    #[must_use]
    pub const fn providers(&self) -> &Providers {
        &self.providers
    }

    /// The application's routes.
    #[must_use]
    pub fn routes(&self) -> &RouteTable {
        &self.shared.routes
    }

    /// The application's configuration.
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.shared.config
    }

    pub(crate) fn services(&self) -> &Services {
        &self.shared.services
    }

    pub(crate) fn clock(&self) -> &Clock {
        &self.shared.clock
    }

    #[cfg(test)]
    pub(crate) fn begin_shutdown(&self) {
        self.shared.shutdown.begin();
    }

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

    pub(crate) const fn router(&self) -> &axum::Router {
        &self.router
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
type AuthFile = Box<dyn FnOnce(&mut crate::auth::Guards, &Config)>;
type SessionsFile = Box<dyn FnOnce(&mut Drivers, &Config)>;
type CacheFile = Box<dyn FnOnce(&mut crate::cache::Drivers, &Config)>;
type QueueFile = Box<dyn FnOnce(&mut crate::queue::Drivers, &Config)>;
type CommandsFile = Box<dyn FnOnce(&mut Commands, &Config)>;
type ScheduleFile = Box<dyn FnOnce(&mut Schedule, &Config)>;
type TicksFile = Box<dyn FnOnce(&mut Ticks, &Config)>;
type RateLimitersFile = Box<dyn FnOnce(&mut Limiters, &Config)>;

/// Configures an [`Application`].
#[must_use = "an application builder does nothing until `.create()` is called"]
pub struct ApplicationBuilder {
    env: Option<Env>,
    env_vars: Vec<(String, String)>,
    config_files: Vec<ConfigFile>,
    middleware: Vec<MiddlewareFile>,
    logging: Vec<LoggingFile>,
    views: Vec<ViewsFile>,
    services: Vec<ServicesFile>,
    booted: Vec<boot::Booted>,
    providers: Providers,
    framework_providers: Providers,
    routing: Vec<RoutingFile>,
    exceptions: Vec<ExceptionsFile>,
    commands: Vec<CommandsFile>,
    events: Vec<EventsFile>,
    auth: Vec<AuthFile>,
    sessions: Vec<SessionsFile>,
    cache: Vec<CacheFile>,
    queue: Vec<QueueFile>,
    schedule: Vec<ScheduleFile>,
    ticks: Vec<TicksFile>,
    rate_limiters: Vec<RateLimitersFile>,
}

impl ApplicationBuilder {
    /// Read configuration from this environment alone, instead of the
    /// process's environment and `.env`. Use it in tests that need full control
    /// over the variables. To add variables instead, use [`with_env`](Self::with_env)
    /// or [`with_envs`](Self::with_envs).
    pub fn replace_env(mut self, env: Env) -> Self {
        self.env = Some(env);
        self
    }

    /// Configure the application for tests. It reads a fixed environment
    /// instead of the process's and `.env`, with a fresh `APP_KEY`, debug
    /// mode, sessions and cache in memory, and fast password hashing.
    /// `base_path` is usually the crate's directory, so views and other files
    /// resolve from it:
    ///
    /// ```
    /// use laravel::config::app::Environment;
    ///
    /// let app = laravel::Application::configure()
    ///     .for_testing(env!("CARGO_MANIFEST_DIR"))
    ///     .with_envs([("APP_NAME", "Bookings")])
    ///     .create();
    ///
    /// assert!(matches!(app.config().app.env, Environment::Testing));
    /// assert_eq!(app.config().app.name, "Bookings");
    /// ```
    ///
    /// | Variable | Value |
    /// | --- | --- |
    /// | `APP_ENV` | `testing` |
    /// | `APP_DEBUG` | `true` |
    /// | `APP_KEY` | A new key for each application |
    /// | `APP_BASE_PATH` | `base_path` |
    /// | `SESSION_DRIVER` | `memory` |
    /// | `CACHE_STORE` | `memory` |
    /// | `BCRYPT_ROUNDS` | `4` |
    /// | `QUEUE_CONNECTION` | `sync` |
    ///
    /// To set other variables, or replace these, use
    /// [`with_env`](Self::with_env) or [`with_envs`](Self::with_envs).
    pub fn for_testing(self, base_path: impl AsRef<Path>) -> Self {
        let key = Encrypter::generate_key(Cipher::Aes256Cbc);

        self.replace_env(Env::from_iter([
            ("APP_ENV", "testing"),
            ("APP_DEBUG", "true"),
            ("APP_KEY", key.as_str()),
            ("APP_BASE_PATH", &base_path.as_ref().to_string_lossy()),
            ("SESSION_DRIVER", "memory"),
            ("CACHE_STORE", "memory"),
            ("BCRYPT_ROUNDS", "4"),
            ("QUEUE_CONNECTION", "sync"),
        ]))
    }

    /// Set an environment variable on top of the ones the application reads,
    /// replacing any with the same name, as [`with_envs`](Self::with_envs) does:
    ///
    /// ```
    /// let app = laravel::Application::configure()
    ///     .for_testing(env!("CARGO_MANIFEST_DIR"))
    ///     .with_env("APP_NAME", "Bookings")
    ///     .create();
    ///
    /// assert_eq!(app.config().app.name, "Bookings");
    /// ```
    pub fn with_env(self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.with_envs([(key, value)])
    }

    /// Set environment variables on top of the ones the application reads,
    /// replacing any with the same name. They apply to whichever environment
    /// the application reads: [`for_testing`](Self::for_testing)'s,
    /// [`replace_env`](Self::replace_env)'s, or the process's and `.env`.
    /// The order of the calls doesn't matter:
    ///
    /// ```
    /// use laravel::config::Env;
    ///
    /// let app = laravel::Application::configure()
    ///     .with_envs([("APP_DEBUG", "true")])
    ///     .replace_env(Env::from_iter([("APP_DEBUG", "false")]))
    ///     .create();
    ///
    /// assert!(app.config().app.debug);
    /// ```
    pub fn with_envs<K: Into<String>, V: Into<String>>(mut self, vars: impl IntoIterator<Item = (K, V)>) -> Self {
        self.env_vars
            .extend(vars.into_iter().map(|(key, value)| (key.into(), value.into())));
        self
    }

    /// Adjust the configuration read from the environment. The callbacks
    /// run after every service provider has set its config defaults, so
    /// they can replace them. They run before providers register services.
    pub fn with_config(mut self, configure: impl FnOnce(&mut Config, &Env) + 'static) -> Self {
        self.config_files.push(Box::new(configure));
        self
    }

    /// Add service providers, from packages or the application itself. They
    /// run in the order they're added, after the framework's internal providers.
    pub fn with_providers(mut self, configure: impl FnOnce(&mut Providers)) -> Self {
        configure(&mut self.providers);
        self
    }

    /// Register the application's services, as a provider's `register`
    /// does. The callback runs after every service provider has registered its own, and
    /// after the `app` crate's [`#[singleton]`](crate::container::singleton)
    /// functions and [`#[derive(Service)]`](crate::container::Service) types are
    /// discovered, so registering a type again replaces either.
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

    /// Register the application's [guards](crate::auth::Guards), which log users in and out.
    /// The first guard is the default guard.
    ///
    /// ```
    /// # use laravel::auth::{Authenticatable, UserProvider};
    /// # use laravel::hash::PasswordHash;
    /// # #[derive(Clone)] struct User;
    /// # impl Authenticatable for User {
    /// #     type Id = u64;
    /// #     fn auth_id(&self) -> u64 { 1 }
    /// #     fn auth_password(&self) -> Option<&PasswordHash> { None }
    /// #     fn remember_token(&self) -> Option<&str> { None }
    /// # }
    /// # struct Users;
    /// # impl UserProvider for Users {
    /// #     type User = User;
    /// #     async fn find(&self, _: &u64) -> laravel::Result<Option<User>> { Ok(None) }
    /// #     async fn find_for_login(&self, _: &str) -> laravel::Result<Option<User>> { Ok(None) }
    /// #     async fn update_password(&self, _: &User, _: &PasswordHash) -> laravel::Result<()> { Ok(()) }
    /// #     async fn update_remember_token(&self, _: &User, _: &str) -> laravel::Result<()> { Ok(()) }
    /// # }
    /// # async fn login() {}
    /// laravel::Application::configure().with_auth(|guards, _| {
    ///     guards.session::<Users>("web").redirect_guests_to(login);
    /// });
    /// ```
    pub fn with_auth(mut self, configure: impl FnOnce(&mut crate::auth::Guards, &Config) + 'static) -> Self {
        self.auth.push(Box::new(configure));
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
    ///     cache.extend("shared", |_app, _definition| async { Ok(MemoryStore::default()) });
    /// });
    /// ```
    pub fn with_cache(mut self, configure: impl FnOnce(&mut crate::cache::Drivers, &Config) + 'static) -> Self {
        self.cache.push(Box::new(configure));
        self
    }

    /// Register queue drivers after every provider's registrations.
    /// Application registrations replace package defaults of the same name.
    ///
    /// ```
    /// use laravel::{Application, config::queue::ConnectionConfig};
    /// # use std::time::Duration;
    /// # struct Beanstalkd;
    /// # impl Beanstalkd { async fn connect() -> laravel::Result<Self> { Ok(Self) } }
    /// # struct Reserved;
    /// # impl laravel::queue::ReservedJob for Reserved {
    /// #     fn queue(&self) -> &str { "default" }
    /// #     fn payload(&self) -> &str { "{}" }
    /// #     fn attempts(&self) -> u32 { 1 }
    /// #     async fn renew(&self) -> laravel::Result<laravel::queue::Reservation> { Ok(laravel::queue::Reservation::Held) }
    /// #     async fn delete(&self) -> laravel::Result<laravel::queue::Reservation> { Ok(laravel::queue::Reservation::Held) }
    /// #     async fn release(&self, _: Duration) -> laravel::Result<laravel::queue::Reservation> { Ok(laravel::queue::Reservation::Held) }
    /// # }
    /// # impl laravel::queue::Driver for Beanstalkd {
    /// #     type Job = Reserved;
    /// #     async fn push(&self, _: &str, _: String, _: Duration) -> laravel::Result<()> { Ok(()) }
    /// #     async fn reserve(&self, _: &[String]) -> laravel::Result<Option<Reserved>> { Ok(None) }
    /// #     async fn clear(&self, _: &str) -> laravel::Result<u64> { Ok(0) }
    /// # }
    /// Application::configure().with_config(|config, _| {
    ///     config.queue.add_connection("beanstalkd", ConnectionConfig::custom("beanstalkd"));
    /// }).with_queue(|queue, _| {
    ///     queue.extend("beanstalkd", |_app, _definition| Beanstalkd::connect());
    /// });
    /// ```
    ///
    /// See [`Drivers`](crate::queue::Drivers) for writing a driver.
    pub fn with_queue(mut self, configure: impl FnOnce(&mut crate::queue::Drivers, &Config) + 'static) -> Self {
        self.queue.push(Box::new(configure));
        self
    }

    /// Validate shared services and initialize integrations when the
    /// application boots, after every provider's `boot`. Resolving a service
    /// builds it, if it isn't built yet. Configure services in their factories.
    /// Callbacks run once, in registration order.
    ///
    /// A callback's future returns nothing, or an [`laravel::Result`](crate::Result)
    /// when it can fail. An error stops the application from booting.
    ///
    /// ```
    /// use laravel::Application;
    /// # pub struct Mailer;
    /// # impl Mailer { fn validate(&self) -> laravel::Result<()> { Ok(()) } }
    ///
    /// Application::configure()
    ///     .booted(|app| async move {
    ///         app.resolve::<Mailer>().await?.validate()?;
    ///         Ok(())
    ///     })
    ///     # ;
    /// ```
    pub fn booted<F, Fut, R>(mut self, booted: F) -> Self
    where
        F: FnOnce(Container) -> Fut + Send + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: CallbackResult + 'static,
    {
        self.booted
            .push(Box::new(|app| Box::pin(booted(app).map(CallbackResult::into_result))));
        self
    }

    /// Register the route files, and the health check. The callback runs after
    /// every service provider has added its routes. It receives the final
    /// config, so it can decide which routes to add.
    pub fn with_routing(mut self, configure: impl FnOnce(&mut Routing, &Config) + 'static) -> Self {
        self.routing.push(Box::new(configure));
        self
    }

    /// Configure global middleware and the `web` and `api` groups. The callback
    /// runs after every service provider's middleware, so it can remove
    /// what a provider added. It receives the final config, so it can decide
    /// which middleware to add.
    ///
    /// ```
    /// use laravel::Application;
    /// # use laravel::http::{Middleware, Next, Response};
    /// # struct Debugbar;
    /// # impl Middleware for Debugbar {
    /// #     async fn handle(&self, request: laravel::http::Request, next: Next) -> laravel::Result<Response> {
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

    /// Send log events to any `tracing` layer, such as Sentry's, alongside the
    /// configured channels. The callback runs after every service provider has
    /// added its own layers, and it receives the final config.
    pub fn with_logging(mut self, configure: impl FnOnce(&mut LogLayers, &Config) + 'static) -> Self {
        self.logging.push(Box::new(configure));
        self
    }

    /// Configure views: template engines, namespaces, and data shared with
    /// every view. The callback runs after every service provider's registrations.
    pub fn with_views(mut self, configure: impl FnOnce(&mut ViewConfig, &Config) + 'static) -> Self {
        self.views.push(Box::new(configure));
        self
    }

    /// Configure how errors are reported and rendered. The callback runs after
    /// every service provider's registrations and receives the final config.
    /// Its statuses and renderers replace a package's.
    pub fn with_exceptions(mut self, configure: impl FnOnce(&mut Exceptions, &Config) + 'static) -> Self {
        self.exceptions.push(Box::new(configure));
        self
    }

    /// Register console commands with the final configuration. The callback runs after every
    /// service provider's [`register`](ServiceProvider::register) hook, so the
    /// application's commands replace package commands with the same name.
    pub fn with_commands(mut self, configure: impl FnOnce(&mut Commands, &Config) + 'static) -> Self {
        self.commands.push(Box::new(configure));
        self
    }

    /// Append scheduled tasks after every provider's registrations, with final configuration.
    /// The application's `schedule:run` command runs due tasks concurrently, unless they're
    /// marked [`sequential`](crate::schedule::Task::sequential).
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

    /// Add ticks, which repeat while the application serves. The callback runs after
    /// every provider has added its ticks, and it receives the final configuration.
    ///
    /// ```
    /// use laravel::time::ToSpan;
    ///
    /// laravel::Application::configure().with_ticks(|ticks, _| {
    ///     ticks.every(30.seconds(), || async {}).name("refresh-flags").immediately();
    /// });
    /// ```
    pub fn with_ticks(mut self, configure: impl FnOnce(&mut Ticks, &Config) + 'static) -> Self {
        self.ticks.push(Box::new(configure));
        self
    }

    /// Define named rate limiters, which the [`Throttle`](crate::http::middleware::Throttle)
    /// middleware uses by name. The callback runs after every provider has defined its limiters,
    /// so it can replace them, and it receives the final configuration.
    ///
    /// ```
    /// use laravel::rate_limiter::Limit;
    ///
    /// laravel::Application::configure().with_rate_limiters(|limiters, _| {
    ///     limiters.define("api", |_request| Limit::per_minute(60));
    /// });
    /// ```
    pub fn with_rate_limiters(mut self, configure: impl FnOnce(&mut Limiters, &Config) + 'static) -> Self {
        self.rate_limiters.push(Box::new(configure));
        self
    }

    /// Build the application, then run the console command given on the
    /// command line, serving the application by default, as
    /// [`Application::run`] does. Call it from a binary's `main`:
    ///
    /// ```no_run
    /// use std::process::ExitCode;
    ///
    /// fn main() -> ExitCode {
    ///     laravel::Application::configure().run()
    /// }
    /// ```
    ///
    /// When the application can't be built, `run` prints the [`StartupError`],
    /// and the process exits with status `1`.
    #[must_use = "return the exit code from `main`, or the process exits with status 0 when startup fails"]
    pub fn run(self) -> ExitCode {
        match self.try_create() {
            Ok(application) => application.run(),
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        }
    }

    /// Build the application, for tests and anywhere a startup failure
    /// may panic. A binary's `main` uses [`ApplicationBuilder::run`], which
    /// prints the failure instead.
    ///
    /// # Panics
    ///
    /// Panics with the [`StartupError`]. The panic happens on startup and
    /// in every test, never in the middle of a request.
    #[track_caller]
    pub fn create(self) -> Application {
        match self.try_create() {
            Ok(application) => application,
            Err(error) => panic!("{error}"),
        }
    }

    /// Build the application, or say why it can't be built, such as in a
    /// test that a mistake stops it from starting:
    ///
    /// ```
    /// use laravel::config::Env;
    /// use laravel::foundation::StartupError;
    ///
    /// let error = laravel::Application::configure()
    ///     .replace_env(Env::from_iter([("APP_DEBUG", "maybe")]))
    ///     .try_create()
    ///     .unwrap_err();
    ///
    /// assert!(matches!(error, StartupError::Env(_)));
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when environment variables are invalid for their settings,
    /// such as `APP_DEBUG=maybe`, or when routes are invalid, such as two
    /// routes for the same method and URI. Each error lists every problem of
    /// its kind. Building also checks console commands, scheduled tasks, log
    /// channels, the session driver, and cache stores. See [`StartupError`].
    pub fn try_create(mut self) -> Result<Application, StartupError> {
        crate::exceptions::panic::capture_locations();
        crate::tls::install_crypto_provider();

        let mut providers = std::mem::take(&mut self.framework_providers);
        providers.extend(self.providers.clone());

        let (config, dotenv) = self.read_config(&providers)?;
        let (registrar, drivers) = self.register(&providers, &config)?;

        self.assemble(registrar, drivers, providers, config, dotenv)
    }

    fn read_config(&mut self, providers: &Providers) -> Result<(Arc<Config>, Option<Arc<str>>), StartupError> {
        let mut env = self.env.take().unwrap_or_else(Env::from_process);
        env.set(std::mem::take(&mut self.env_vars));
        let mut config = Config::from_env(&env);
        for provider in providers.iter() {
            provider.provider.config(&mut config, &env);
        }
        config.discover("app", &env);
        for configure in std::mem::take(&mut self.config_files) {
            configure(&mut config, &env);
        }

        config.validate_env(&env)?;
        if let Some(destination) = config.logging.duplicate_destination() {
            return Err(StartupError::DuplicateLogChannel(destination.name()));
        }

        Ok((Arc::new(config), env.take_dotenv().map(Arc::from)))
    }

    fn register(
        &mut self,
        providers: &Providers,
        config: &Arc<Config>,
    ) -> Result<(Registrar, RegisteredDrivers), StartupError> {
        let mut registrar = Registrar::new(Arc::clone(config));
        for provider in providers.iter() {
            registrar.provider(Some(provider.name));
            provider.provider.register(&mut registrar);
        }
        registrar.provider(None);
        registrar.discover_services("app");
        for register in std::mem::take(&mut self.services) {
            register(&mut registrar);
        }
        if !registrar.conflicts.is_empty() {
            return Err(StartupError::Services(std::mem::take(&mut registrar.conflicts)));
        }

        registrar.events.discover("app");
        for configure in std::mem::take(&mut self.events) {
            configure(&mut registrar.events, config);
        }

        let mut guards = crate::auth::Guards::default();
        for configure in std::mem::take(&mut self.auth) {
            configure(&mut guards, config);
        }
        registrar.instance(guards.finish());

        for configure in std::mem::take(&mut self.sessions) {
            configure(&mut registrar.sessions, config);
        }
        std::mem::take(&mut registrar.sessions)
            .register(&mut registrar)
            .map_err(|error| StartupError::Session(error.to_string()))?;

        for configure in std::mem::take(&mut self.cache) {
            configure(&mut registrar.cache, config);
        }
        let cache_drivers = std::mem::take(&mut registrar.cache)
            .register(&registrar)
            .map_err(|error| StartupError::Cache(error.to_string()))?;
        for configure in std::mem::take(&mut self.queue) {
            configure(&mut registrar.queue, config);
        }
        let queue_drivers = std::mem::take(&mut registrar.queue)
            .register(&registrar)
            .map_err(StartupError::Queue)?;
        crate::queue::validate(&config.queue).map_err(StartupError::Queue)?;
        crate::broadcast::validate(config).map_err(StartupError::Broadcast)?;

        for configure in std::mem::take(&mut self.middleware) {
            configure(&mut registrar.middleware, config);
        }
        for configure in std::mem::take(&mut self.routing) {
            configure(&mut registrar.routing, config);
        }
        for configure in std::mem::take(&mut self.views) {
            configure(&mut registrar.views, config);
        }
        for configure in std::mem::take(&mut self.logging) {
            configure(&mut registrar.logging, config);
        }
        for configure in std::mem::take(&mut self.exceptions) {
            configure(&mut registrar.exceptions, config);
        }
        registrar.commands.discover("app");
        for configure in std::mem::take(&mut self.commands) {
            configure(&mut registrar.commands, config);
        }
        for configure in std::mem::take(&mut self.schedule) {
            configure(&mut registrar.schedule, config);
        }

        registrar.commands.validate().map_err(StartupError::Commands)?;
        registrar
            .schedule
            .validate(&registrar.commands)
            .map_err(StartupError::Schedule)?;
        let schedule = std::mem::take(&mut registrar.schedule);
        registrar.instance(schedule);
        for configure in std::mem::take(&mut self.ticks) {
            configure(&mut registrar.ticks, config);
        }
        registrar.ticks.validate().map_err(StartupError::Ticks)?;
        let ticks = std::mem::take(&mut registrar.ticks);
        registrar.instance(ticks);
        for configure in std::mem::take(&mut self.rate_limiters) {
            configure(&mut registrar.rate_limiters, config);
        }
        let rate_limiters = std::mem::take(&mut registrar.rate_limiters);
        registrar.instance(rate_limiters.clone());
        registrar.register_events();

        Ok((
            registrar,
            RegisteredDrivers {
                cache: cache_drivers,
                queue: queue_drivers,
                rate_limiters,
            },
        ))
    }

    fn assemble(
        self,
        registrar: Registrar,
        drivers: RegisteredDrivers,
        providers: Providers,
        config: Arc<Config>,
        dotenv: Option<Arc<str>>,
    ) -> Result<Application, StartupError> {
        let queue_bound = registrar.is_bound::<crate::queue::QueueManager>();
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

        let encrypter = Encrypter::from_config(&config.app);
        let handler = Arc::new(ExceptionHandler::new(exceptions, config.app.debug));
        let boundary = ResponseBoundary::new(Arc::clone(&handler));

        let health_path = routing.health.clone();
        let assets = Arc::new(Assets::new(std::mem::take(&mut routing.assets), config.app.debug));
        crate::storage::web::validate(&config.filesystems).map_err(StartupError::Routes)?;
        let files = routing.collect();
        let undefined_limiters = files.undefined_limiters(&middleware, &drivers.rate_limiters);
        if !undefined_limiters.is_empty() {
            return Err(StartupError::Routes(undefined_limiters));
        }
        let (router, table) = table::compile(files, &middleware, &boundary, &config.app.public_path(""), &assets)
            .map_err(StartupError::Routes)?;

        let shared = Arc::new_cyclic(|shared| Shared {
            commands,
            routes: Arc::new(table),
            services: Services::new(Weak::clone(shared), Arc::clone(&config), bindings),
            boot: Arc::new(Boot::new(Weak::clone(shared), providers, self.booted)),
            encrypter: AppEncrypter::new(encrypter),
            config,
            views,
            assets,
            exceptions: handler,
            shutdown: Shutdown::new(),
            clock: Clock::default(),
            process_fakes: Arc::default(),
            http_client_fakes: Arc::default(),
            broadcast_fakes: Arc::default(),
        });
        if let Some(factories) = drivers.cache {
            let manager = CacheManager::new(&shared.config.cache, factories, shared.services.resolver());
            shared.services.insert(Arc::new(manager));
        }
        if !queue_bound {
            let manager =
                crate::queue::QueueManager::new(&shared.config.queue, drivers.queue, shared.services.resolver());
            shared.services.insert(Arc::new(manager));
        }
        crate::task::ticks::check_dependencies(&shared).map_err(StartupError::Ticks)?;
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
            providers: self.providers,
            log_layers: Arc::new(logging::PendingLayers::new(log_layers)),
            dotenv,
        })
    }
}

struct RegisteredDrivers {
    cache: Option<crate::cache::Factories>,
    queue: crate::queue::Factories,
    rate_limiters: Limiters,
}

/// Why an application couldn't be created.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StartupError {
    /// Console command definitions conflict or contain invalid argument declarations.
    #[error("the application's console commands are invalid: {0}")]
    Commands(String),
    /// A scheduled task contains invalid frequencies, options or an unknown command.
    #[error("the application's schedule is invalid: {0}")]
    Schedule(String),
    /// A tick's name, interval or jitter is invalid, two ticks have the same name,
    /// or a tick injects a service that isn't registered.
    #[error("the application's ticks are invalid: {0}")]
    Ticks(String),
    /// The selected session driver is not registered.
    #[error("the application's session driver is invalid: {0}")]
    Session(String),
    /// A cache store uses a driver that is not registered.
    #[error("the application's cache stores are invalid: {0}")]
    Cache(String),
    /// The default queue connection isn't defined, a connection is invalid, or two jobs share a name.
    #[error("the application's queue is invalid: {0}")]
    Queue(String),
    /// Broadcasting selects an undefined connection or invalid Reverb settings.
    #[error("the application's broadcasting is invalid: {0}")]
    Broadcast(String),
    /// Environment variables are set to values that are invalid for their settings.
    #[error(transparent)]
    Env(#[from] InvalidEnv),
    /// Routes are invalid, such as two for the same method and URI.
    #[error("the application's routes are invalid:\n  - {}", .0.join("\n  - "))]
    Routes(Vec<String>),
    /// Two discovered services in one crate are registered under the same type.
    #[error("the application's services are invalid:\n  - {}", .0.join("\n  - "))]
    Services(Vec<String>),
    /// Two log channels write to the same destination, such as `stderr`.
    #[error("the `{0}` log channel is listed twice: each destination may have one channel")]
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
    /// Register channel authorization routes and `POST /broadcasting/auth` in the `web` group.
    /// The channel handlers own identity and access checks. An empty registry denies all channels.
    /// For a custom path, middleware, or connection, register [`crate::broadcast::Channels`]
    /// directly as an ordinary POST handler instead.
    pub fn channels(&mut self, register: impl FnOnce(&mut crate::broadcast::Channels) + 'static) -> &mut Self {
        self.web(move |routes| {
            let mut channels = crate::broadcast::Channels::default();
            register(&mut channels);
            routes.post("/broadcasting/auth", channels);
        })
    }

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
    /// Panics when the namespace isn't a plain name like `inspire`, such as
    /// when it contains a `/`.
    #[track_caller]
    pub fn assets(&mut self, namespace: &str, files: Embedded) -> &mut Self {
        assert!(
            crate::embed::is_plain_path(namespace) && !namespace.contains('/'),
            "`{namespace}` isn't an asset namespace: namespaces are plain names, like `inspire`"
        );
        self.assets.push((namespace.to_owned(), files));
        self
    }

    /// Answer health checks, such as a load balancer's, at this path. The
    /// response is `200 OK` once the application has booted, and `503 Service
    /// Unavailable` if it can't boot.
    ///
    /// The health check runs before any middleware, since load balancers often
    /// probe by IP address. The application logs it at the `debug` level, so
    /// frequent probes don't hide other requests in the log.
    pub fn health(&mut self, path: &str) -> &mut Self {
        self.health = Some(join("", path));
        self
    }

    /// Change the prefix of API routes. The default prefix is `/api`.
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
