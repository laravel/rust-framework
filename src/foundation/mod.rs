//! The application: configuring, building, and running it.
//!
//! Every Laravel application starts in `src/app.rs` with
//! [`Application::configure`]. The [`ApplicationBuilder`] it returns collects your providers,
//! routes, middleware, and other settings, then [`run`](ApplicationBuilder::run) serves the
//! application or runs a console command, and [`create`](ApplicationBuilder::create) builds it
//! for tests. [`ServiceProvider`] lets a package register services and routes of its own.
//!
//! See [Request lifecycle](https://github.com/laravel/rust-framework/blob/1.x/docs/lifecycle.md)
//! and [Package development](https://github.com/laravel/rust-framework/blob/1.x/docs/packages.md).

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
use crate::container::{CallbackResult, Container, Inject, Registrar, Services};
use crate::context::{App, Context};
use crate::crypt::{Cipher, Encrypter, KeyError};
use crate::error::Result;
use crate::event::Dispatcher;
use crate::exceptions::{ExceptionHandler, Exceptions, ResponseBoundary};
use crate::head::HeadConfig;
use crate::http::MiddlewareConfig;
use crate::routing::assets::Assets;
use crate::routing::{RouteTable, Routing, table};
use crate::schedule::Schedule;
use crate::task::Ticks;
use crate::view::ViewConfig;

/// A built application: its configuration, services, routes, and providers. Clones share them.
///
/// ```no_run
/// use std::process::ExitCode;
///
/// use laravel::Application;
/// use laravel::routing::Router;
///
/// fn web(route: &mut Router) {
///     route.get("/", || async { "Hello from Laravel for Rust" });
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
    shared: Arc<App>,
    providers: Providers,
    log_layers: Arc<logging::PendingLayers>,
    dotenv: DotEnv,
}

impl Application {
    /// Start configuring an application. The application reads its
    /// configuration from the environment and `.env` when it's created.
    pub fn configure() -> ApplicationBuilder {
        ApplicationBuilder {
            env: None,
            env_vars: Vec::new(),
            config_files: Vec::new(),
            registrations: Vec::new(),
            booted: Vec::new(),
            providers: Providers::default(),
            framework_providers: provider::framework(),
            crates: vec!["app"],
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
    /// build, or when the default cache store isn't defined after every
    /// provider and `booted` callback has run.
    pub async fn boot(&self) -> Result<()> {
        self.shared.boot.run().await
    }

    /// Run work inside the application, the way it runs a request.
    /// Helpers such as [`resolve`](crate::resolve), [`url::route`](crate::url::route)
    /// and [`once`](crate::once()) work inside the async closure or function, and `once` keeps
    /// its results until it returns. There's no request, so URLs start with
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
    /// let team = app.scope(current_team).await;
    /// # }
    /// ```
    ///
    /// Boots the application first, if it hasn't yet.
    ///
    /// # Panics
    ///
    /// Panics when the application fails to boot. Call [`Application::boot`]
    /// first to handle the error instead.
    pub async fn scope<T>(&self, callback: impl AsyncFnOnce() -> T) -> T {
        self.boot_or_panic().await;

        Context::new(Arc::clone(&self.shared), None).scope(callback()).await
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
        self.boot_or_panic().await;

        match self.shared.services.resolve().await.map(Inject::from) {
            Ok(service) => service,
            Err(error) => panic!("{error:#}"),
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
        self.boot_or_panic().await;

        match crate::task::ticks::run_named(&self.shared, name).await {
            Some(result) => result,
            None => panic!("no tick is named `{name}`"),
        }
    }

    async fn boot_or_panic(&self) {
        if let Err(error) = self.boot().await {
            panic!("the application failed to boot: {error:#}");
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

    #[cfg(feature = "inertia")]
    pub(crate) fn head(&self) -> &HeadConfig {
        &self.shared.head
    }

    #[cfg(test)]
    pub(crate) fn begin_shutdown(&self) {
        self.shared.shutdown.begin();
    }

    #[cfg(test)]
    pub(crate) fn cut_off_requests(&self) {
        self.shared.shutdown.cut_off();
    }

    /// The application's encrypter, built from `APP_KEY`, `APP_CIPHER`, and `APP_PREVIOUS_KEYS`.
    ///
    /// # Errors
    ///
    /// Fails when the application has no encryption key, or a key isn't valid for the cipher.
    pub fn encrypter(&self) -> Result<&Encrypter, KeyError> {
        self.shared.encrypter.as_ref().map_err(Clone::clone)
    }

    /// The underlying Axum router, to serve the application yourself. Call
    /// [`boot`](Self::boot) before serving it.
    pub fn into_router(self) -> axum::Router {
        self.router
    }

    pub(crate) const fn router(&self) -> &axum::Router {
        &self.router
    }

    /// The problems with the `#[laravel::auth::page(..)]` handlers, which stop the application from serving
    /// requests. Console commands run without checking them, so `migrate` works before the pages
    /// exist.
    pub(crate) fn check_auth_pages(&self) -> Result<(), StartupError> {
        match self.shared.auth_problems.as_slice() {
            [] => Ok(()),
            problems => Err(StartupError::Auth(problems.to_vec())),
        }
    }
}

/// The `.env` file's variables, which [`Application::run`] exports to the process.
type DotEnv = Arc<[(String, String)]>;
type ConfigFile = Box<dyn FnOnce(&mut Config, &Env)>;
type Registration = Box<dyn FnOnce(&mut Registrar, &Config)>;

/// The crates that [`ApplicationBuilder::with_crates`] makes part of the application. Build it
/// with [`crates!`].
#[derive(Debug)]
pub struct Crates(Vec<&'static str>);

impl Crates {
    #[doc(hidden)]
    pub fn __new(names: Vec<&'static str>) -> Self {
        Self(names)
    }
}

/// Name the crates for [`ApplicationBuilder::with_crates`], by the names that `use` statements
/// start with.
///
/// The macro refers to each crate in code. A misspelled name doesn't compile, and Rust links
/// every crate named here into the application, including a crate that the application calls
/// nothing in, such as one that holds only listeners.
///
/// ```
/// # extern crate self as billing;
/// # extern crate self as blog;
/// use laravel::foundation::crates;
///
/// laravel::Application::configure().with_crates(crates![billing, blog]);
/// ```
#[macro_export]
#[doc(hidden)]
macro_rules! __crates {
    ($($name:ident),* $(,)?) => {
        $crate::foundation::Crates::__new(::std::vec![$({
            #[expect(unused_imports, reason = "the import links a crate that the application names nowhere else")]
            use ::$name as _;
            ::core::stringify!($name)
        }),*])
    };
}

#[doc(inline)]
pub use crate::__crates as crates;

/// Configures an [`Application`].
#[must_use = "an application builder does nothing until `.create()` is called"]
pub struct ApplicationBuilder {
    env: Option<Env>,
    env_vars: Vec<(String, String)>,
    config_files: Vec<ConfigFile>,
    /// The application's own registrations, in the order they were added, which run after every
    /// provider's `register` and the `app` crate's discovery.
    registrations: Vec<Registration>,
    booted: Vec<boot::Booted>,
    providers: Providers,
    framework_providers: Providers,
    /// The library names of the application's crates, which end with `app`.
    crates: Vec<&'static str>,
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
    /// | `FEATURE_STORE` | `memory` |
    /// | `BCRYPT_ROUNDS` | `4` |
    /// | `QUEUE_CONNECTION` | `sync` |
    /// | `WORKFLOW_STORE` | `memory` |
    ///
    /// The `testing` environment also sends every queued job to the default connection, even a
    /// job that names its own, so queued work runs during the test.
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
            ("FEATURE_STORE", "memory"),
            ("BCRYPT_ROUNDS", "4"),
            ("QUEUE_CONNECTION", "sync"),
            ("WORKFLOW_STORE", "memory"),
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

    /// Adjust the configuration read from the environment. The callbacks run after every service
    /// provider has set its config defaults and after the application's
    /// [`#[config::section]`](macro@crate::config::section) functions, so they can replace both.
    /// They run before providers register services.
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

    /// Make other crates part of the application, such as the crates of the workspace that a large
    /// application is split into. Laravel discovers in each crate what it discovers in the `app`
    /// crate: [config sections](crate::config::Section), [`#[singleton]`](macro@crate::container::singleton)
    /// and [`#[bind]`](macro@crate::container::bind) services, [`#[listener]`](crate::event::listener)
    /// functions, [`#[laravel::auth::page(..)]`](macro@crate::auth::page) handlers,
    /// [command functions](macro@crate::console::command), [`#[schedule::tasks]`](macro@crate::schedule::tasks)
    /// functions, and [`#[seeder]`](macro@crate::db::seeder) functions.
    ///
    /// Name the crates with [`crates!`]. Laravel discovers them in the order given, and the `app`
    /// crate after them. The crates need no service provider.
    ///
    /// ```
    /// # extern crate self as billing;
    /// # extern crate self as blog;
    /// use laravel::foundation::crates;
    ///
    /// laravel::Application::configure().with_crates(crates![billing, blog]);
    /// ```
    pub fn with_crates(mut self, crates: Crates) -> Self {
        let app = self.crates.len() - 1;
        self.crates.splice(app..app, crates.0);
        self
    }

    /// Register the application's services, as a provider's `register`
    /// does. The callback runs after every service provider has registered its own, and
    /// after the `app` crate's [`#[singleton]`](crate::container::singleton) and
    /// [`#[bind]`](crate::container::bind) services are discovered, so registering a type again
    /// replaces them. Register drivers here too,
    /// such as [cache drivers](crate::cache::Drivers) with `app.cache().extend(..)`.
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
    pub fn with_services(self, register: impl FnOnce(&mut Registrar) + 'static) -> Self {
        self.registration(|app, _| register(app))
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
    pub fn with_events(self, configure: impl FnOnce(&mut Dispatcher, &Config) + 'static) -> Self {
        self.registration(|app, config| configure(&mut app.events, config))
    }

    /// Register the application's [session guard](crate::auth::AuthConfig), which logs users in
    /// and out.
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
    /// laravel::Application::configure().with_auth(|auth, _| {
    ///     auth.session::<Users>();
    /// });
    /// ```
    pub fn with_auth(self, configure: impl FnOnce(&mut crate::auth::AuthConfig, &Config) + 'static) -> Self {
        self.registration(|app, config| configure(&mut app.auth, config))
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
    /// # pub struct Search;
    /// # impl Search { fn validate(&self) -> laravel::Result<()> { Ok(()) } }
    ///
    /// Application::configure()
    ///     .booted(|app| async move {
    ///         app.resolve::<Search>().await?.validate()?;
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
    pub fn with_routing(self, configure: impl FnOnce(&mut Routing, &Config) + 'static) -> Self {
        self.registration(|app, config| configure(&mut app.routing, config))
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
    pub fn with_middleware(self, configure: impl FnOnce(&mut MiddlewareConfig, &Config) + 'static) -> Self {
        self.registration(|app, config| configure(&mut app.middleware, config))
    }

    /// Send log events to any `tracing` layer, such as Sentry's, alongside the
    /// configured channels. The callback runs after every service provider has
    /// added its own layers, and it receives the final config.
    pub fn with_logging(self, configure: impl FnOnce(&mut LogLayers, &Config) + 'static) -> Self {
        self.registration(|app, config| configure(&mut app.logging, config))
    }

    /// Configure views: template engines, namespaces, and data shared with
    /// every view. The callback runs after every service provider's registrations.
    pub fn with_views(self, configure: impl FnOnce(&mut ViewConfig, &Config) + 'static) -> Self {
        self.registration(|app, config| configure(&mut app.views, config))
    }

    /// Configure how errors are reported and rendered. The callback runs after
    /// every service provider's registrations and receives the final config.
    /// Its statuses and renderers replace a package's.
    pub fn with_exceptions(self, configure: impl FnOnce(&mut Exceptions, &Config) + 'static) -> Self {
        self.registration(|app, config| configure(&mut app.exceptions, config))
    }

    /// Configure the document head: defaults for every page and metadata for error pages. The
    /// callback runs after every service provider's registrations and receives the final config,
    /// so its settings win over a package's.
    ///
    /// ```
    /// use laravel::Application;
    /// use laravel::head::{Head, Robots};
    ///
    /// Application::configure()
    ///     .with_head(|head, config| {
    ///         let name = &config.app.name;
    ///
    ///         head.defaults(Head::new().title(name).title_template(format!("%s · {name}")).canonical());
    ///         head.errors(Head::new().robots([Robots::NoIndex, Robots::Follow]));
    ///         head.error(404, Head::new().description("The page you are looking for could not be found."));
    ///     })
    ///     # ;
    /// ```
    pub fn with_head(self, configure: impl FnOnce(&mut HeadConfig, &Config) + 'static) -> Self {
        self.registration(|app, config| configure(&mut app.head, config))
    }

    /// Register console commands with the final configuration. The callback runs after every
    /// service provider's [`register`](ServiceProvider::register) hook, so the
    /// application's commands replace package commands with the same name.
    pub fn with_commands(self, configure: impl FnOnce(&mut Commands, &Config) + 'static) -> Self {
        self.registration(|app, config| configure(&mut app.commands, config))
    }

    /// Add seeders that `db:seed` can run by name, with the final configuration. Applications
    /// discover the seeders in their `app` crate. Package providers can't add seeders.
    ///
    /// ```
    /// laravel::Application::configure().with_seeders(|seeders, _| {
    ///     seeders.discover(env!("CARGO_CRATE_NAME"));
    /// });
    /// ```
    #[cfg(feature = "database")]
    pub fn with_seeders(self, configure: impl FnOnce(&mut crate::db::Seeders, &Config) + 'static) -> Self {
        self.registration(|app, config| configure(&mut app.seeders, config))
    }

    /// Append scheduled tasks after every provider's and the application's
    /// [`#[schedule::tasks]`](macro@crate::schedule::tasks) function's, with final configuration.
    /// The application's `schedule:run` command runs due tasks concurrently, unless they're
    /// marked [`sequential`](crate::schedule::Task::sequential).
    ///
    /// ```
    /// laravel::Application::configure().with_schedule(|schedule, _| {
    ///     schedule.call(|| async {}).name("prune").daily();
    /// });
    /// ```
    pub fn with_schedule(self, configure: impl FnOnce(&mut Schedule, &Config) + 'static) -> Self {
        self.registration(|app, config| configure(&mut app.schedule, config))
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
    pub fn with_ticks(self, configure: impl FnOnce(&mut Ticks, &Config) + 'static) -> Self {
        self.registration(|app, config| configure(&mut app.ticks, config))
    }

    /// Register the application's migrations. The `migrate` commands run them, and every
    /// package's, in name order.
    ///
    /// ```ignore
    /// laravel::Application::configure().with_migrations(laravel::db::migrations!("database/migrations"));
    /// ```
    #[cfg(feature = "database")]
    pub fn with_migrations(self, migrations: crate::db::Migrations) -> Self {
        self.registration(|app, _| {
            app.migrations.add(migrations);
        })
    }

    /// Give each test a database of its own, built by the migrations, and roll back what the test
    /// changed. Use it in a test application, which runs with `APP_ENV=testing`:
    ///
    /// ```no_run
    /// use laravel::foundation::ApplicationBuilder;
    ///
    /// pub fn configure() -> ApplicationBuilder {
    ///     laravel::Application::configure()
    ///         .for_testing(env!("CARGO_MANIFEST_DIR"))
    ///         .with_env("DATABASE_URL", "postgres://postgres@127.0.0.1/laravel_test")
    ///         .refresh_database()
    /// }
    /// ```
    ///
    /// When the application boots, it borrows a numbered copy of the default connection's
    /// database, such as `laravel_test_1`, that no other running test uses. Laravel creates
    /// the copy if it doesn't exist. It rebuilds the copy as `migrate:fresh` does when the
    /// application has recompiled since the copy was built, or a previous test committed to it.
    /// Each connection runs the test on one
    /// physical connection, inside a transaction that's never committed. The application's own
    /// transactions are savepoints in it, and `db::after_commit` callbacks run when they commit.
    /// An in-memory SQLite database starts empty, so each test migrates its own.
    ///
    /// Lock files in the temporary directory mark the copies in use, so tests in other threads and
    /// processes, under `cargo test` or `cargo nextest`, borrow other copies. Each
    /// [`migrations!`](crate::db::migrations!) call records a number that's new each time its crate
    /// compiles, so any change to the application's code, or to a dependency, rebuilds the copies
    /// on the next run. Editing only the tests doesn't. To rebuild them anyway, such as after
    /// changing a file that a migration reads, touch a source file such as `src/app.rs`.
    ///
    /// Inside the transaction:
    ///
    /// - A query waits for the connection while another query or a transaction holds it, such as
    ///   in a spawned task, and fails after 5 seconds.
    /// - Other processes, such as a queue worker started separately, don't see the test's rows.
    /// - Only the default connection gets a copy of its own. Other connections run in a
    ///   transaction on the database they're configured with, which isn't migrated, and tests
    ///   running at the same time share it.
    /// - A handle from `outside_transaction()` runs apart from the test's transaction. On
    ///   PostgreSQL and MySQL it uses a second connection to the test's database, which doesn't
    ///   see the test's rows. On SQLite it uses the test's connection, so its writes roll back
    ///   with the test.
    /// - Auto-increment IDs keep counting between tests on PostgreSQL and MySQL.
    /// - A query canceled before the database answers, such as by a timeout, discards the
    ///   connection and what the test wrote, and later queries start a new transaction.
    /// - On MySQL, a DDL statement such as `CREATE TABLE` commits the transaction, so later
    ///   statements commit as they run and the application's transactions fail. The copy is
    ///   rebuilt before the next test uses it.
    #[cfg(feature = "database")]
    pub fn refresh_database(self) -> Self {
        self.registration(|app, _| {
            app.instance(crate::db::migrations::refresh::RefreshDatabase);
        })
    }

    /// Run a seeder in each test's transaction, when the application boots. Use it with
    /// [`refresh_database`](Self::refresh_database), in a test application:
    ///
    /// ```no_run
    /// # use laravel::Application;
    /// # #[laravel::db::seeder] async fn roles() -> laravel::Result<()> { Ok(()) }
    /// # fn configure() -> laravel::foundation::ApplicationBuilder {
    /// #     Application::configure().for_testing(env!("CARGO_MANIFEST_DIR")).refresh_database()
    /// # }
    /// fn app_with_roles() -> Application {
    ///     configure().seed(roles).create()
    /// }
    /// ```
    ///
    /// The seeder's rows roll back with the rest of the test. Any `async fn` that returns
    /// [`laravel::Result<()>`](crate::Result) works, and a [`#[seeder]`](macro@crate::db::seeder)
    /// that the database's [`seed_once`](Self::seed_once) seeder already ran doesn't run again.
    /// Without `refresh_database`, the application fails to boot instead of seeding a database that
    /// isn't a test's.
    #[cfg(feature = "database")]
    pub fn seed<S, F>(self, seeder: S) -> Self
    where
        S: FnOnce() -> F + Send + 'static,
        F: Future<Output = Result<()>> + Send + 'static,
    {
        self.booted(move |app| async move {
            let manager = app.resolve::<crate::db::DatabaseManager>().await?;
            crate::db::seeders::seed_test(&manager, Box::pin(seeder())).await
        })
    }

    /// Seed each test database once, when [`refresh_database`](Self::refresh_database) builds it,
    /// so every test starts with the seeder's rows in place:
    ///
    /// ```no_run
    /// # use laravel::Application;
    /// use laravel::foundation::ApplicationBuilder;
    /// # #[laravel::db::seeder] async fn database() -> laravel::Result<()> { Ok(()) }
    ///
    /// pub fn configure() -> ApplicationBuilder {
    ///     Application::configure()
    ///         .for_testing(env!("CARGO_MANIFEST_DIR"))
    ///         .refresh_database()
    ///         .seed_once(database)
    /// }
    /// ```
    ///
    /// The seeder runs after the migrations and commits, and each test rolls back only its own
    /// changes. A test database is rebuilt and seeded again when the application has recompiled,
    /// as `refresh_database` describes. Each seeder seeds test databases of its own, named after
    /// it, such as `laravel_test_database_1`, so tests seeded with different seeders run at the
    /// same time without rebuilding each other's. A later `seed_once` replaces an earlier one.
    ///
    /// Without `refresh_database`, the application doesn't start.
    ///
    /// # Panics
    ///
    /// Panics when `seeder` isn't a function marked [`#[seeder]`](macro@crate::db::seeder), which
    /// names the test databases.
    #[cfg(feature = "database")]
    #[track_caller]
    pub fn seed_once<S, F>(self, seeder: S) -> Self
    where
        S: Fn() -> F,
        F: Future<Output = Result<()>>,
    {
        let Some(seeder) = crate::db::seeders::registered(&seeder) else {
            panic!(
                "`seed_once` takes a function marked `#[seeder]`, not `{}`",
                std::any::type_name::<S>()
            );
        };
        self.registration(move |app, _| {
            app.instance(crate::db::seeders::SeedOnce(seeder));
        })
    }

    fn registration(mut self, register: impl FnOnce(&mut Registrar, &Config) + 'static) -> Self {
        self.registrations.push(Box::new(register));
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
                crate::console::Console::terminal().error(error.to_string());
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
    /// its kind. Building also checks console commands, scheduled tasks, ticks,
    /// log channels, drivers, queue and mail settings, and more. Each
    /// [`StartupError`] variant names one check.
    pub fn try_create(self) -> Result<Application, StartupError> {
        crate::exceptions::panic::capture_locations();
        crate::tls::install_crypto_provider();

        let Self {
            env,
            env_vars,
            config_files,
            registrations,
            booted,
            providers: application_providers,
            framework_providers: mut providers,
            crates,
        } = self;
        providers.extend(application_providers.clone());

        let mut env = env.unwrap_or_else(Env::from_process);
        env.set(env_vars);
        let (config, dotenv) = read_config(env, config_files, &providers, &crates)?;
        let registered = register(registrations, &providers, &crates, &config)?;

        assemble(registered, providers, application_providers, booted, config, dotenv)
    }
}

fn read_config(
    mut env: Env,
    config_files: Vec<ConfigFile>,
    providers: &Providers,
    crates: &[&str],
) -> Result<(Arc<Config>, DotEnv), StartupError> {
    let mut config = Config::from_env(&env);
    for provider in providers.iter() {
        provider.provider.config(&mut config, &env);
    }
    for name in crates {
        config.discover(name, &env);
    }
    for configure in config_files {
        configure(&mut config, &env);
    }

    config.validate_env(&env)?;
    if let Some(destination) = config.logging.duplicate_destination() {
        return Err(StartupError::DuplicateLogChannel(destination.name()));
    }

    Ok((Arc::new(config), env.take_dotenv().into()))
}

fn register(
    registrations: Vec<Registration>,
    providers: &Providers,
    crates: &[&str],
    config: &Arc<Config>,
) -> Result<Registered, StartupError> {
    let mut registrar = Registrar::new(Arc::clone(config));
    for provider in providers.iter() {
        registrar.provider(Some(provider.name));
        provider.provider.register(&mut registrar);
    }
    registrar.provider(None);
    for name in crates {
        registrar.discover(name);
        registrar.auth.discover(name);
        #[cfg(feature = "database")]
        registrar.seeders.discover(name);
    }
    for register in registrations {
        register(&mut registrar, config);
    }
    if !registrar.conflicts.is_empty() {
        return Err(StartupError::Services(std::mem::take(&mut registrar.conflicts)));
    }

    let (auth, auth_problems) = std::mem::take(&mut registrar.auth)
        .finish()
        .map_err(StartupError::Auth)?;
    let auth_pages = auth.pages;
    registrar.instance(auth);

    std::mem::take(&mut registrar.sessions)
        .register(&mut registrar)
        .map_err(|error| StartupError::Session(error.to_string()))?;
    std::mem::take(&mut registrar.features)
        .register(&mut registrar)
        .map_err(|error| StartupError::Features(error.to_string()))?;
    let cache_drivers = std::mem::take(&mut registrar.cache)
        .register(&registrar)
        .map_err(|error| StartupError::Cache(error.to_string()))?;
    let queue_drivers = std::mem::take(&mut registrar.queue)
        .register(&registrar)
        .map_err(StartupError::Queue)?;
    crate::queue::validate(&config.queue).map_err(StartupError::Queue)?;
    let workflow_drivers = std::mem::take(&mut registrar.workflow)
        .register(config)
        .map_err(StartupError::Workflow)?;
    crate::broadcast::validate(config).map_err(StartupError::Broadcast)?;
    let mail_drivers = std::mem::take(&mut registrar.mail)
        .register(config)
        .map_err(StartupError::Mail)?;
    crate::sms::validate(config).map_err(StartupError::Sms)?;
    crate::hash::valid_rounds(config.hashing.rounds).map_err(StartupError::Hashing)?;

    registrar.commands.validate().map_err(StartupError::Commands)?;
    let schedule = std::mem::take(&mut registrar.schedule);
    registrar.instance(schedule);
    registrar.ticks.validate().map_err(StartupError::Ticks)?;
    let ticks = std::mem::take(&mut registrar.ticks);
    registrar.instance(ticks);
    #[cfg(feature = "database")]
    {
        let migrations = std::mem::take(&mut registrar.migrations);
        migrations.validate().map_err(StartupError::Migrations)?;
        registrar.instance(migrations);
        let refreshes = registrar.is_bound::<crate::db::migrations::refresh::RefreshDatabase>();
        if refreshes && config.app.env != crate::config::app::Environment::Testing {
            return Err(StartupError::RefreshDatabase(config.app.env.as_str().to_owned()));
        }
        if !refreshes && registrar.is_bound::<crate::db::seeders::SeedOnce>() {
            return Err(StartupError::SeedOnce);
        }
        let seeders = std::mem::take(&mut registrar.seeders);
        seeders.validate().map_err(StartupError::Seeders)?;
        registrar.instance(seeders);
    }
    registrar.register_events();

    Ok(Registered {
        registrar,
        auth_pages,
        auth_problems,
        cache: cache_drivers,
        mail: mail_drivers,
        queue: queue_drivers,
        workflow: workflow_drivers,
    })
}

fn assemble(
    registered: Registered,
    providers: Providers,
    application_providers: Providers,
    booted: Vec<boot::Booted>,
    config: Arc<Config>,
    dotenv: DotEnv,
) -> Result<Application, StartupError> {
    let Registered {
        registrar,
        auth_pages,
        mut auth_problems,
        cache,
        mail,
        queue,
        workflow,
    } = registered;
    let queue_bound = registrar.is_bound::<crate::queue::QueueManager>();
    let Registrar {
        bindings,
        middleware,
        mut routing,
        views,
        logging: log_layers,
        exceptions,
        head,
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
    routing.routes(crate::workflow::routes);
    let files = routing.collect();
    let (router, table) = table::compile(
        files,
        health_path.as_deref(),
        &middleware,
        &boundary,
        &config.app.public_path(""),
        &assets,
    )
    .map_err(StartupError::Routes)?;
    auth_problems.extend(auth_pages.check_routes(&table));

    let shared = Arc::new_cyclic(|shared| App {
        commands,
        routes: Arc::new(table),
        services: Services::new(Weak::clone(shared), Arc::clone(&config), bindings),
        boot: Arc::new(Boot::new(Weak::clone(shared), providers, booted)),
        encrypter,
        config,
        views,
        assets,
        exceptions: handler,
        head,
        shutdown: Shutdown::new(),
        clock: Clock::default(),
        process_fakes: Arc::default(),
        http_client_fakes: Arc::default(),
        broadcast_fakes: Arc::default(),
        feature_fakes: Arc::default(),
        lottery_draws: crate::lottery::Draws::default(),
        #[cfg(feature = "database")]
        factories: crate::model::Factories::default(),
        auth_problems,
    });
    if let Some(factories) = cache {
        let manager = CacheManager::new(&shared.config.cache, factories, shared.services.container());
        shared.services.insert(Arc::new(manager));
    }
    let mail = crate::mail::MailManager::new(&shared.config.mail, &mail, &shared.services.container());
    shared.services.insert(Arc::new(mail));
    shared.services.insert(Arc::new(crate::sms::Fakes::default()));
    shared.services.insert(Arc::new(crate::auth::social::Fakes::default()));
    shared.services.insert(Arc::new(crate::notification::Fakes::default()));
    if !queue_bound {
        let manager = crate::queue::QueueManager::new(
            &shared.config.queue,
            queue,
            shared.services.container(),
            shared.config.app.env == crate::config::app::Environment::Testing,
        );
        shared.services.insert(Arc::new(manager));
    }
    let workflows = crate::workflow::Manager::new(&shared.config.workflow, workflow, shared.services.container());
    shared.services.insert(Arc::new(workflows));
    shared.services.insert(Arc::new(crate::workflow::Fakes::default()));
    crate::task::ticks::check_dependencies(&shared).map_err(StartupError::Ticks)?;
    shared
        .services
        .built::<Schedule>()
        .expect("the application registers its schedule")
        .check(&shared)
        .map_err(StartupError::Schedule)?;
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

/// What the providers and the application registered, checked and ready to assemble.
struct Registered {
    registrar: Registrar,
    auth_pages: crate::auth::Pages,
    auth_problems: Vec<String>,
    cache: Option<crate::cache::Factories>,
    mail: crate::mail::Factories,
    queue: crate::queue::Factories,
    workflow: crate::workflow::Factories,
}

/// Why an application couldn't be created.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StartupError {
    /// Console command definitions conflict or contain invalid argument declarations.
    #[error("the application's console commands are invalid: {0}")]
    Commands(String),
    /// A scheduled task contains invalid frequencies, options or an unknown command,
    /// or one of its callbacks injects a service that isn't registered.
    #[error("the application's schedule is invalid: {0}")]
    Schedule(String),
    /// A tick's name, interval or jitter is invalid, two ticks have the same name,
    /// or a tick injects a service that isn't registered.
    #[error("the application's ticks are invalid: {0}")]
    Ticks(String),
    /// The selected session driver is not registered.
    #[error("the application's session driver is invalid: {0}")]
    Session(String),
    /// The selected feature store is not registered.
    #[error("the application's feature store is invalid: {0}")]
    Features(String),
    /// A cache store uses a driver that is not registered.
    #[error("the application's cache stores are invalid: {0}")]
    Cache(String),
    /// The default queue connection isn't defined, a connection is invalid, or two jobs share a name.
    #[error("the application's queue is invalid: {0}")]
    Queue(String),
    /// The default workflow store isn't defined, a store uses a driver that isn't registered, or
    /// two workflows share a name.
    #[error("the application's workflows are invalid: {0}")]
    Workflow(String),
    /// Two migrations have the same name.
    #[error("the application's migrations are invalid: {0}")]
    Migrations(String),
    /// The application refreshes the database outside the `testing` environment, where it could
    /// drop the tables of a database that isn't a test's.
    #[error("`refresh_database` drops tables, so it only runs when `APP_ENV` is `testing`, not `{0}`")]
    RefreshDatabase(String),
    /// Two seeders have the same name, or more than one is the default.
    #[error("the application's seeders are invalid: {0}")]
    Seeders(String),
    /// The application calls `seed_once` without `refresh_database`.
    #[error("`seed_once` seeds the databases that `refresh_database` builds, so it needs `refresh_database` too")]
    SeedOnce,
    /// Broadcasting selects an undefined connection or invalid Reverb settings.
    #[error("the application's broadcasting is invalid: {0}")]
    Broadcast(String),
    /// The default mailer isn't defined, a mailer uses a driver that isn't registered, a failover
    /// mailer's list is invalid, or the mail queue connection isn't defined.
    #[error("the application's mailers are invalid: {0}")]
    Mail(String),
    /// The default SMS sender isn't defined, or the SMS queue connection isn't defined.
    #[error("the application's SMS senders are invalid: {0}")]
    Sms(String),
    /// Bcrypt's rounds are out of the range it accepts.
    #[error("the application's password hashing is invalid: {0}")]
    Hashing(String),
    /// Environment variables are set to values that are invalid for their settings.
    #[error(transparent)]
    Env(#[from] InvalidEnv),
    /// Two handlers are marked as the same `#[laravel::auth::page(..)]`. Serving requests also fails when no
    /// route uses a marked handler, a page's route lacks a parameter its links fill, or the
    /// verification pages and `MustVerifyEmail` don't come together.
    #[error("the application's authentication pages are invalid:\n  - {}", .0.join("\n  - "))]
    Auth(Vec<String>),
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
