//! The service container: how providers share services, such as clients
//! and connection pools, with the rest of the application.
//!
//! Services go through two phases, each with its own type:
//!
//! 1. **Register.** Providers declare services on a [`Registrar`]. Nothing
//!    is built yet.
//! 2. **Resolve.** A singleton is built once and shared from then on. A transient
//!    binding is built on every resolution. A factory resolves the services it needs from its
//!    [`Resolver`]. A missing service, a cycle or a failing factory fails that
//!    resolution, and the next resolution tries a failed build again.
//!
//! When the application boots, providers' boot hooks receive the [`Container`]
//! to validate services and initialize integrations. Handlers take an [`Inject`]
//! argument. Middleware and anything else running in the application call
//! [`resolve`].

mod callback;

pub(crate) use callback::{BoxedCall, boxed, describe};
pub use callback::{Callback, CallbackResult};
#[doc(hidden)]
pub use callback::{Dependency, Requirement};

use std::any::{TypeId, type_name};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::ops::Deref;
use std::panic::{AssertUnwindSafe, Location};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};

use axum::extract::FromRequestParts;
use futures_util::FutureExt;
use futures_util::future::{self, BoxFuture};
use http::StatusCode;
use http::request::Parts;

use crate::config::Config;
use crate::console::Commands;
use crate::context::{self, Context};
use crate::error::{Error, Result};
use crate::event::Dispatcher;
use crate::exceptions::{Exceptions, panic};
use crate::foundation::{LogLayers, Routing};
use crate::http::MiddlewareConfig;
use crate::schedule::Schedule;
use crate::session::Drivers;
use crate::task::Ticks;
use crate::type_map::Shared;
use crate::view::ViewConfig;

type Factory = Arc<dyn Fn(Resolver) -> BoxFuture<'static, Result<Shared>> + Send + Sync>;

/// How a service comes to be.
enum Source {
    Instance(Shared),
    Factory(Factory, Lifetime),
}

#[derive(Clone, Copy)]
enum Lifetime {
    Singleton,
    Transient,
}

/// A registered service.
pub(crate) struct Binding {
    type_id: TypeId,
    name: &'static str,
    /// The provider that registered it, or `None` for the application.
    provider: Option<&'static str>,
    source: Source,
}

/// Declares services and subsystem definitions, in
/// [`ServiceProvider::register`](crate::foundation::ServiceProvider::register).
///
/// The config is final by then, so a provider can decide which services to
/// register, or which implementation to build:
///
/// ```
/// use std::sync::Arc;
/// use laravel::container::Registrar;
/// # pub struct Database;
/// # impl Database { async fn connect(url: &str) -> laravel::Result<Self> { Ok(Database) } }
/// # pub struct Mailer;
/// # impl Mailer { fn new(database: Arc<Database>) -> Self { Mailer } }
/// # pub struct Telescope;
/// pub struct DatabaseConfig { url: String }
/// pub struct TelescopeConfig { enabled: bool }
///
/// fn register(app: &mut Registrar) {
///     if app.config().section::<TelescopeConfig>().enabled {
///         app.instance(Telescope);
///     }
///
///     app.singleton(|app| async move {
///         Database::connect(&app.config().section::<DatabaseConfig>().url).await
///     });
///
///     app.singleton(|app| async move {
///         let database = app.resolve::<Database>().await?;
///         Ok(Mailer::new(database))
///     });
/// }
/// ```
pub struct Registrar {
    config: Arc<Config>,
    pub(crate) bindings: Vec<Binding>,
    provider: Option<&'static str>,
    pub(crate) events: Dispatcher,
    pub(crate) sessions: Drivers,
    pub(crate) cache: crate::cache::Drivers,
    pub(crate) routing: Routing,
    pub(crate) middleware: MiddlewareConfig,
    pub(crate) views: ViewConfig,
    pub(crate) logging: LogLayers,
    pub(crate) exceptions: Exceptions,
    pub(crate) commands: Commands,
    pub(crate) schedule: Schedule,
    pub(crate) ticks: Ticks,
    /// The crates whose services have been discovered.
    discovered_crates: HashSet<String>,
    /// The discovered registration running now, to attribute its bindings to.
    discovering: Option<&'static __Registration>,
    /// Which discovered registration bound each key, per crate, to catch two registrations binding the same key.
    discovered: HashMap<(&'static str, TypeId), &'static str>,
    /// Keys bound by two discovered registrations in the same crate, as startup errors.
    pub(crate) conflicts: Vec<String>,
}

impl Registrar {
    pub(crate) fn new(config: Arc<Config>) -> Self {
        Self {
            views: ViewConfig::new(&config),
            config,
            bindings: Vec::new(),
            provider: None,
            events: Dispatcher::default(),
            sessions: Drivers::default(),
            cache: crate::cache::Drivers::default(),
            routing: Routing::default(),
            middleware: MiddlewareConfig::default(),
            logging: LogLayers::default(),
            exceptions: Exceptions::default(),
            commands: Commands::default(),
            schedule: Schedule::default(),
            ticks: Ticks::default(),
            discovered_crates: HashSet::new(),
            discovering: None,
            discovered: HashMap::new(),
            conflicts: Vec::new(),
        }
    }

    /// Attribute what's registered next to a provider, or to the
    /// application with `None`, for error messages.
    pub(crate) const fn provider(&mut self, provider: Option<&'static str>) {
        self.provider = provider;
    }

    /// Whether a service is registered under `T`.
    pub(crate) fn is_bound<T: ?Sized + 'static>(&self) -> bool {
        self.bindings.iter().any(|binding| binding.type_id == TypeId::of::<T>())
    }

    /// Register the configured listeners as the application's dispatcher.
    pub(crate) fn register_events(&mut self) {
        let events = std::mem::take(&mut self.events);
        self.instance(events);
    }

    /// The application's configuration, after every config file has run.
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Register event listeners before automatic application discovery and application callbacks.
    pub const fn events(&mut self) -> &mut Dispatcher {
        &mut self.events
    }

    /// Register named session factories. Only the selected factory runs, when a request first uses the session.
    pub const fn sessions(&mut self) -> &mut Drivers {
        &mut self.sessions
    }

    /// Register named cache drivers. A driver's factory creates each store that uses the driver
    /// when the store is first used.
    ///
    /// ```
    /// use laravel::{cache::MemoryStore, container::Registrar, foundation::ServiceProvider};
    /// struct Package;
    /// impl ServiceProvider for Package {
    ///     fn register(&self, app: &mut Registrar) {
    ///         app.cache().extend("package", |_app, _definition| async { Ok(MemoryStore::default()) });
    ///     }
    /// }
    /// ```
    pub const fn cache(&mut self) -> &mut crate::cache::Drivers {
        &mut self.cache
    }

    /// Register routes and package assets before application routing callbacks.
    pub const fn routing(&mut self) -> &mut Routing {
        &mut self.routing
    }

    /// Configure middleware before application middleware callbacks.
    pub const fn middleware(&mut self) -> &mut MiddlewareConfig {
        &mut self.middleware
    }

    /// Register view engines, namespaces and shared data before application view callbacks.
    pub const fn views(&mut self) -> &mut ViewConfig {
        &mut self.views
    }

    /// Register tracing layers before application logging callbacks.
    pub const fn logging(&mut self) -> &mut LogLayers {
        &mut self.logging
    }

    /// Register error reporting and rendering before application exception callbacks.
    pub const fn exceptions(&mut self) -> &mut Exceptions {
        &mut self.exceptions
    }

    /// Register commands before application command callbacks.
    ///
    /// ```
    /// use laravel::{container::Registrar, foundation::ServiceProvider, console::clap};
    /// #[derive(clap::Parser)]
    /// #[command(name = "package:run")]
    /// struct Run;
    /// #[laravel::console::command]
    /// impl Run { async fn handle(self) {} }
    /// struct Package;
    /// impl ServiceProvider for Package {
    ///     fn register(&self, app: &mut Registrar) {
    ///         app.commands().add::<Run>();
    ///         app.routing().web(|route| { route.get("/package", || async { "hello" }); });
    ///     }
    /// }
    /// ```
    pub const fn commands(&mut self) -> &mut Commands {
        &mut self.commands
    }

    /// Append scheduled tasks before application schedule callbacks.
    ///
    /// ```
    /// use laravel::{container::Registrar, foundation::ServiceProvider};
    /// struct Package;
    /// impl ServiceProvider for Package {
    ///     fn register(&self, app: &mut Registrar) {
    ///         app.schedule().call(|| async {}).name("package:prune").daily();
    ///     }
    /// }
    /// ```
    pub const fn schedule(&mut self) -> &mut Schedule {
        &mut self.schedule
    }

    /// Add ticks, which repeat while the application serves, before the application's.
    ///
    /// ```
    /// use laravel::time::ToSpan;
    /// use laravel::{container::Registrar, foundation::ServiceProvider};
    /// struct Package;
    /// impl ServiceProvider for Package {
    ///     fn register(&self, app: &mut Registrar) {
    ///         app.ticks().every(30.seconds(), || async {}).name("package:refresh");
    ///     }
    /// }
    /// ```
    pub const fn ticks(&mut self) -> &mut Ticks {
        &mut self.ticks
    }

    /// Register a service that's already built.
    pub fn instance<T: Send + Sync + 'static>(&mut self, service: T) -> &mut Self {
        self.instance_as(Arc::new(service))
    }

    /// Register an existing shared service under `T`, including a trait object.
    ///
    /// The key is `T`, not `Arc<T>`. Consumers resolve `T` or take `Inject<T>`.
    /// Later registrations under the same key replace this one.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use laravel::{Application, config::Env};
    /// trait Greeting: Send + Sync { fn text(&self) -> &str; }
    /// struct Hello;
    /// impl Greeting for Hello { fn text(&self) -> &str { "Hello" } }
    /// let app = Application::configure().replace_env(Env::default())
    ///     .with_services(|app| {
    ///         app.instance_as(Arc::new(Hello) as Arc<dyn Greeting>);
    ///     }).create();
    /// laravel::testing::__run(async {
    ///     assert_eq!(app.resolve::<dyn Greeting>().await.text(), "Hello");
    /// });
    /// ```
    pub fn instance_as<T: ?Sized + Send + Sync + 'static>(&mut self, service: Arc<T>) -> &mut Self {
        self.register::<T>(Source::Instance(Arc::new(service)))
    }

    /// Register a service built anew by an async factory on every resolution.
    ///
    /// Concurrent resolutions run independent factories. Cloning the returned handle
    /// shares that particular instance. A transient binding has no per-request lifetime. A singleton
    /// that stores the service keeps the instance it received when it was built.
    /// Later registrations under the same type replace this one.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use laravel::{Application, config::Env};
    /// struct Report;
    /// let app = Application::configure().replace_env(Env::default())
    ///     .with_services(|services| {
    ///         services.bind(|_| async { Ok(Report) });
    ///     }).create();
    /// laravel::testing::__run(async {
    ///     let first: Arc<Report> = app.resolve::<Report>().await.into();
    ///     let second: Arc<Report> = app.resolve::<Report>().await.into();
    ///     assert!(!Arc::ptr_eq(&first, &second));
    /// });
    /// ```
    pub fn bind<T, F, Fut>(&mut self, factory: F) -> &mut Self
    where
        T: Send + Sync + 'static,
        F: Fn(Resolver) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        self.bind_as(move |app| factory(app).map(|built| built.map(Arc::new)))
    }

    /// Register an uncached factory returning a handle, including a trait object.
    ///
    /// The factory runs on every resolution and returns `Arc<T>`, and the key is `T`.
    /// Returning an existing handle deliberately shares it instead of creating a new instance.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use laravel::container::Registrar;
    /// trait Reports: Send + Sync {}
    /// struct Report;
    /// impl Reports for Report {}
    /// fn register(app: &mut Registrar) {
    ///     app.bind_as(|_| async { Ok(Arc::new(Report) as Arc<dyn Reports>) });
    /// }
    /// ```
    pub fn bind_as<T, F, Fut>(&mut self, factory: F) -> &mut Self
    where
        T: ?Sized + Send + Sync + 'static,
        F: Fn(Resolver) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Arc<T>>> + Send + 'static,
    {
        self.factory(factory, Lifetime::Transient)
    }

    /// Register a service built by an async factory the first time it's
    /// resolved, then shared. The factory resolves the services it depends
    /// on from the [`Resolver`] it's given, whatever order they were
    /// registered in. When the factory fails, the next resolution calls it again.
    ///
    /// Registering the same type again replaces the registration, so a later provider,
    /// such as the application's own, can swap a package's service.
    pub fn singleton<T, F, Fut>(&mut self, factory: F) -> &mut Self
    where
        T: Send + Sync + 'static,
        F: Fn(Resolver) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        self.singleton_as(move |app| factory(app).map(|built| built.map(Arc::new)))
    }

    /// Register a shared service built on first resolution, including a trait object.
    ///
    /// The factory returns `Arc<T>` and the key is `T`. The factory may resolve a concrete
    /// singleton and return its handle as a trait object without rebuilding it.
    /// The trait must support dynamic dispatch and be `Send + Sync + 'static`.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use laravel::{Application, config::Env, container::Inject};
    /// trait Greeting: Send + Sync { fn text(&self) -> &str; }
    /// struct Hello;
    /// impl Greeting for Hello { fn text(&self) -> &str { "Hello" } }
    /// let app = Application::configure().replace_env(Env::default())
    ///     .with_services(|app| {
    ///         app.singleton(|_| async { Ok(Hello) });
    ///         app.singleton_as(|app| async move {
    ///             Ok(app.resolve::<Hello>().await? as Arc<dyn Greeting>)
    ///         });
    ///     }).with_routing(|routing, _| {
    ///         routing.routes(|route| {
    ///             route.get("/", |greeting: Inject<dyn Greeting>| async move {
    ///                 greeting.text().to_owned()
    ///             });
    ///         });
    ///     }).create();
    /// laravel::testing::__run(async {
    ///     use laravel::testing::MakesHttpRequests;
    ///     app.get("/").await.assert_see("Hello");
    /// });
    /// ```
    pub fn singleton_as<T, F, Fut>(&mut self, factory: F) -> &mut Self
    where
        T: ?Sized + Send + Sync + 'static,
        F: Fn(Resolver) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Arc<T>>> + Send + 'static,
    {
        self.factory(factory, Lifetime::Singleton)
    }

    fn factory<T, F, Fut>(&mut self, factory: F, lifetime: Lifetime) -> &mut Self
    where
        T: ?Sized + Send + Sync + 'static,
        F: Fn(Resolver) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Arc<T>>> + Send + 'static,
    {
        let factory: Factory = Arc::new(move |resolver| {
            let built = factory(resolver);
            Box::pin(async move { Ok(Arc::new(built.await?) as Shared) })
        });

        self.register::<T>(Source::Factory(factory, lifetime))
    }

    /// Register this crate's [`#[singleton]`](singleton) functions and [`#[derive(Service)]`](Service)
    /// types, its [`#[listener]`](crate::event::listener) functions, and its
    /// [command functions](macro@crate::console::command).
    ///
    /// Applications discover the `app` crate automatically. They register its services after
    /// providers register theirs and before `with_services` callbacks, and its listeners as
    /// [`Dispatcher::discover`] describes. To opt in, pass `env!("CARGO_CRATE_NAME")` from a
    /// package's provider, or from an application with a custom library name. Each crate is
    /// discovered once. If two of a crate's services register under the same type, the
    /// application doesn't start.
    ///
    /// ```
    /// use laravel::{container::Registrar, foundation::ServiceProvider};
    /// struct BillingServiceProvider;
    /// impl ServiceProvider for BillingServiceProvider {
    ///     fn register(&self, app: &mut Registrar) {
    ///         app.discover(env!("CARGO_CRATE_NAME"));
    ///     }
    /// }
    /// ```
    pub fn discover(&mut self, crate_name: &str) -> &mut Self {
        self.discover_services(crate_name);
        self.events.discover(crate_name);
        self.commands.discover(crate_name);

        self
    }

    /// Register this crate's discovered services, in Rust-path order, each attributed to its own path.
    pub(crate) fn discover_services(&mut self, crate_name: &str) {
        if !self.discovered_crates.insert(crate_name.to_owned()) {
            return;
        }

        let mut services: Vec<_> = inventory::iter::<__Registration>
            .into_iter()
            .filter(|service| service.crate_name == crate_name)
            .collect();
        services.sort_unstable_by_key(|service| (service.name)());

        let provider = self.provider;
        for service in services {
            self.discovering = Some(service);
            self.provider = Some((service.name)());
            (service.register)(self);
        }
        self.discovering = None;
        self.provider = provider;
    }

    /// Register a discovered service's factory, returning a handle to add its contracts.
    #[doc(hidden)]
    pub fn __service<T, F, Fut>(&mut self, factory: F, transient: bool) -> __Service<'_, T>
    where
        T: Send + Sync + 'static,
        F: Fn(Resolver) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        let lifetime = if transient {
            Lifetime::Transient
        } else {
            Lifetime::Singleton
        };
        self.factory(move |app| factory(app).map(|built| built.map(Arc::new)), lifetime);

        __Service {
            registrar: self,
            lifetime,
            service: PhantomData,
        }
    }

    fn register<T: ?Sized + 'static>(&mut self, source: Source) -> &mut Self {
        let binding = Binding {
            type_id: TypeId::of::<T>(),
            name: type_name::<T>(),
            provider: self.provider,
            source,
        };

        if let Some(service) = self.discovering {
            let registered_by = (service.name)();
            if let Some(previous) = self
                .discovered
                .insert((service.crate_name, binding.type_id), registered_by)
            {
                self.conflicts.push(format!(
                    "`{}` is registered by both `{previous}` and `{registered_by}`",
                    binding.name
                ));
            }
        }

        match self
            .bindings
            .iter_mut()
            .find(|existing| existing.type_id == binding.type_id)
        {
            Some(existing) => *existing = binding,
            None => self.bindings.push(binding),
        }

        self
    }
}

impl fmt::Debug for Registrar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Registrar")
            .field(
                "services",
                &self.bindings.iter().map(|binding| binding.name).collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

/// A discovered service's registration, for adding the trait contracts it's also registered under.
#[doc(hidden)]
pub struct __Service<'a, T> {
    registrar: &'a mut Registrar,
    lifetime: Lifetime,
    service: PhantomData<fn() -> T>,
}

impl<T: Send + Sync + 'static> __Service<'_, T> {
    /// Resolve `C` through the service, using the same lifetime.
    #[doc(hidden)]
    pub fn __contract<C: ?Sized + Send + Sync + 'static>(&mut self, coerce: fn(Arc<T>) -> Arc<C>) -> &mut Self {
        self.registrar.factory(
            move |app| async move { Ok(coerce(app.resolve::<T>().await?)) },
            self.lifetime,
        );

        self
    }
}

/// Register an async function as the factory of the service it returns.
///
/// The function's arguments are resolved as the service is built: [`Inject<T>`] and `Arc<T>`
/// for other services, [`Section<T>`](struct@crate::config::Section) for a config section, and a
/// [`Resolver`] for anything decided during the build. The function returns `laravel::Result<T>`,
/// where `T` is the service. It runs the first time `T` is resolved, as a factory given to
/// [`Registrar::singleton`] does.
///
/// Applications discover these functions in their `app` library crate, and packages opt in
/// with [`Registrar::discover`]. Discovered services register after providers' services and before the
/// application's `with_services` callbacks, so the application can still replace them.
///
/// `#[singleton(as = dyn Trait)]` also registers the service under a trait contract, as the
/// same instance. Repeat `as = ..` for several contracts.
///
/// ```
/// use laravel::config::Section;
/// use laravel::container::{Inject, singleton};
///
/// pub struct StripeConfig { key: String }
/// pub struct HttpClient;
/// pub struct Stripe { key: String }
///
/// pub trait Billing: Send + Sync {}
/// impl Billing for Stripe {}
///
/// #[singleton(as = dyn Billing)]
/// async fn stripe(config: Section<StripeConfig>, http: Inject<HttpClient>) -> laravel::Result<Stripe> {
///     Ok(Stripe { key: config.key.clone() })
/// }
/// ```
///
/// ```compile_fail
/// #[laravel::container::singleton]
/// async fn invalid(number: u32) -> laravel::Result<String> { Ok(number.to_string()) }
/// ```
pub use laravel_omega_macros::singleton;

/// Register a struct as a service, built from its resolved fields.
///
/// Each field is resolved the way a [`#[singleton]`](singleton) function's arguments are: `Arc<T>`
/// and [`Inject<T>`] for other services, [`Section<T>`](struct@crate::config::Section) for a config
/// section, or a [`Resolver`]. Mark a field `#[service(default)]` to start it from its type's
/// [`Default`] instead. Mark the struct `#[service(as = dyn Trait)]` to also register it under a
/// trait contract. The struct is discovered like `#[singleton]` functions.
///
/// Services are singletons by default. Add `#[service(transient)]` to build a fresh
/// instance on each resolution. Contracts inherit that lifetime:
/// `#[service(transient, as = dyn Trait)]` resolves the concrete service anew each time.
///
/// ```
/// use std::sync::Arc;
/// use std::sync::atomic::AtomicU64;
/// use laravel::container::Service;
///
/// pub struct Mailer;
/// pub struct Stripe;
///
/// #[derive(Service)]
/// pub struct Checkout {
///     mailer: Arc<Mailer>,
///     stripe: Arc<Stripe>,
///     #[service(default)]
///     orders: AtomicU64,
/// }
/// ```
///
/// ```
/// use laravel::container::Service;
/// #[derive(Service)]
/// #[service(transient)]
/// pub struct Report;
/// ```
pub use laravel_omega_macros::Service;

/// A value a [`#[singleton]`](singleton) function or [`#[derive(Service)]`](Service) struct
/// receives as its service is built.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be given to a service as it's built",
    label = "expected `Inject<T>`, `Arc<T>`, `Section<T>` or `Resolver`",
    note = "services receive other services as `Inject<T>` or `Arc<T>`, config sections as `Section<T>`, \
            and a `Resolver` for anything else; mark a struct's field `#[service(default)]` to use its default"
)]
pub trait __Dependency: Sized + Send + 'static {
    fn resolve(resolver: &Resolver) -> impl Future<Output = Result<Self>> + Send;
}

impl<T: ?Sized + Send + Sync + 'static> __Dependency for Inject<T> {
    async fn resolve(resolver: &Resolver) -> Result<Self> {
        resolver.resolve().await.map(Inject)
    }
}

impl<T: ?Sized + Send + Sync + 'static> __Dependency for Arc<T> {
    async fn resolve(resolver: &Resolver) -> Result<Self> {
        resolver.resolve().await
    }
}

impl __Dependency for Resolver {
    async fn resolve(resolver: &Resolver) -> Result<Self> {
        Ok(resolver.clone())
    }
}

#[doc(hidden)]
pub use inventory as __inventory;

/// A discovered service: what [`Registrar::discover`] registers for its crate.
#[doc(hidden)]
pub struct __Registration {
    pub crate_name: &'static str,
    pub name: fn() -> &'static str,
    pub register: fn(&mut Registrar),
}
inventory::collect!(__Registration);

/// A registered service: how it's built, and how building it went.
struct Slot {
    type_id: TypeId,
    name: &'static str,
    provider: Option<&'static str>,
    source: Source,
    state: Mutex<State>,
}

enum State {
    Idle,
    /// Every caller awaits the same build. The slot keeps the build instead of the first
    /// caller owning it, so a caller that stops waiting doesn't cancel it for the others.
    Building(Build),
    Built(Shared),
}

type Build = future::Shared<BoxFuture<'static, Result<Shared>>>;

impl Slot {
    fn new(binding: Binding) -> Self {
        let state = match &binding.source {
            Source::Instance(service) => State::Built(Arc::clone(service)),
            Source::Factory(_, _) => State::Idle,
        };

        Self {
            type_id: binding.type_id,
            name: binding.name,
            provider: binding.provider,
            source: binding.source,
            state: Mutex::new(state),
        }
    }

    fn built(&self) -> Option<Shared> {
        match &*self.state.lock().unwrap_or_else(PoisonError::into_inner) {
            State::Built(service) => Some(Arc::clone(service)),
            State::Idle | State::Building(_) => None,
        }
    }

    fn registered_by(&self) -> String {
        match self.provider {
            Some(provider) => format!("`{provider}`"),
            None => "the application".to_owned(),
        }
    }
}

/// The application's services, each built when it's first resolved.
#[derive(Clone)]
pub(crate) struct Services(Arc<Inner>);

struct Inner {
    config: Arc<Config>,
    /// The application, held weakly since it holds its services. Factories run in its context.
    app: Weak<context::Shared>,
    slots: RwLock<HashMap<TypeId, Arc<Slot>>>,
    /// Which factories are waiting for which others, as `(dependent, dependency)`. A cycle
    /// here is a service that depends on itself, whether through one chain of factories or
    /// factories resolving services concurrently.
    waiting: Mutex<Vec<(Product, Product)>>,
}

/// What a factory builds, as the wait graph tracks it: a service, or framework work with a
/// factory of its own, such as a cache store a driver creates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Product {
    Service(TypeId),
    /// The work as errors name it, such as "the cache store `redis`".
    Work(Arc<str>),
}

/// One factory invocation. Transient ancestry is local, and only shared builds enter the wait graph.
#[derive(Clone)]
pub(crate) struct BuildScope(Arc<BuildFrame>);

struct BuildFrame {
    product: Product,
    lifetime: Lifetime,
    parent: Option<BuildScope>,
    done: AtomicBool,
}

impl BuildScope {
    fn new(product: Product, lifetime: Lifetime, parent: Option<Self>) -> Self {
        Self(Arc::new(BuildFrame {
            product,
            lifetime,
            parent,
            done: AtomicBool::new(false),
        }))
    }

    pub(crate) fn active(&self) -> bool {
        !self.0.done.load(Ordering::Acquire)
    }

    fn product(&self) -> &Product {
        &self.0.product
    }

    fn shared_owner(&self) -> Option<&Product> {
        if !self.active() {
            return None;
        }

        match self.0.lifetime {
            Lifetime::Singleton => Some(self.product()),
            Lifetime::Transient => self.0.parent.as_ref()?.shared_owner(),
        }
    }

    fn transient_cycle(&self, product: &Product) -> Option<Vec<Product>> {
        let mut chain = Vec::new();
        let mut current = Some(self);
        while let Some(scope) = current {
            if !scope.active() || matches!(scope.0.lifetime, Lifetime::Singleton) {
                break;
            }

            chain.push(scope.product().clone());
            if scope.product() == product {
                chain.reverse();
                return Some(chain);
            }
            current = scope.0.parent.as_ref();
        }

        None
    }
}

/// Retire a factory's tracking even when its future is cancelled.
struct FinishBuild {
    scope: BuildScope,
}

impl Drop for FinishBuild {
    fn drop(&mut self) {
        self.scope.0.done.store(true, Ordering::Release);
    }
}

impl Services {
    pub(crate) fn new(app: Weak<context::Shared>, config: Arc<Config>, bindings: Vec<Binding>) -> Self {
        let slots = bindings
            .into_iter()
            .map(|binding| (binding.type_id, Arc::new(Slot::new(binding))))
            .collect();

        Self(Arc::new(Inner {
            config,
            app,
            slots: RwLock::new(slots),
            waiting: Mutex::new(Vec::new()),
        }))
    }

    fn slot(&self, type_id: TypeId) -> Option<Arc<Slot>> {
        self.0
            .slots
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&type_id)
            .cloned()
    }

    /// Whether a service is registered, built or not.
    pub(crate) fn is_registered(&self, type_id: TypeId) -> bool {
        self.slot(type_id).is_some()
    }

    /// A service, built first if it isn't yet.
    pub(crate) async fn resolve<T: ?Sized + Send + Sync + 'static>(&self) -> Result<Arc<T>> {
        self.resolve_for(None).await
    }

    /// A service, built first if it isn't yet, for the service whose factory needs it, if any.
    async fn resolve_for<T: ?Sized + Send + Sync + 'static>(&self, scope: Option<&BuildScope>) -> Result<Arc<T>> {
        let scope = scope.filter(|scope| scope.active());
        let dependent = scope.map(BuildScope::product);
        let Some(slot) = self.slot(TypeId::of::<T>()) else {
            return Err(self.missing(type_name::<T>(), dependent));
        };

        // Work spawned by a factory keeps its context after the build finishes, and a built service can't be part of a cycle...
        if let Some(service) = slot.built() {
            return service
                .downcast_ref::<Arc<T>>()
                .cloned()
                .ok_or_else(|| self.missing(type_name::<T>(), dependent));
        }

        let product = Product::Service(slot.type_id);
        if matches!(slot.source, Source::Factory(_, Lifetime::Transient)) {
            if let Some(cycle) = scope.and_then(|scope| scope.transient_cycle(&product)) {
                return Err(self.depends_on_itself(cycle));
            }

            let scope = BuildScope::new(product, Lifetime::Transient, scope.cloned());
            return self
                .construct(&slot, scope)
                .await?
                .downcast_ref::<Arc<T>>()
                .cloned()
                .ok_or_else(|| self.missing(type_name::<T>(), dependent));
        }

        let _waiting = match scope.and_then(BuildScope::shared_owner) {
            Some(dependent) => Some(self.wait_for(dependent.clone(), product)?),
            None => None,
        };

        self.build(&slot)
            .await?
            .downcast_ref::<Arc<T>>()
            .cloned()
            .ok_or_else(|| self.missing(type_name::<T>(), dependent))
    }

    /// A service that's already built, for code that can't wait for one to be built.
    pub(crate) fn built<T: ?Sized + Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.slot(TypeId::of::<T>())?.built()?.downcast_ref::<Arc<T>>().cloned()
    }

    /// A resolver for code the framework builds outside a factory, such as cache stores.
    pub(crate) fn resolver(&self) -> Resolver {
        Resolver {
            config: Arc::clone(&self.0.config),
            services: Arc::downgrade(&self.0),
            dependent: None,
        }
    }

    /// Register a service in place of what's registered under `T`. What's built already
    /// keeps the service it was given.
    pub(crate) fn insert<T: ?Sized + Send + Sync + 'static>(&self, service: Arc<T>) {
        let slot = Slot::new(Binding {
            type_id: TypeId::of::<T>(),
            name: type_name::<T>(),
            provider: None,
            source: Source::Instance(Arc::new(service)),
        });

        let replaced = self
            .0
            .slots
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(slot.type_id, Arc::new(slot));

        // Drop the replaced service after the lock, since its `Drop` can reenter the container...
        drop(replaced);
    }

    /// Build a service, or wait for the build already under way, then share how it went.
    async fn build(&self, slot: &Arc<Slot>) -> Result<Shared> {
        let build = {
            let mut state = slot.state.lock().unwrap_or_else(PoisonError::into_inner);

            match &*state {
                State::Built(service) => return Ok(Arc::clone(service)),
                State::Building(build) => build.clone(),
                State::Idle => {
                    // Shared builds own their ancestry, independently of the first caller's transient chain...
                    let scope = BuildScope::new(Product::Service(slot.type_id), Lifetime::Singleton, None);
                    let build = self.construct(slot, scope).boxed().shared();
                    *state = State::Building(build.clone());

                    build
                }
            }
        };

        build.await
    }

    /// Record that a factory waits for another, unless the other is already waiting
    /// for it, since that wait would never end.
    fn wait_for(&self, dependent: Product, dependency: Product) -> Result<Waiting> {
        let mut waiting = self.0.waiting.lock().unwrap_or_else(PoisonError::into_inner);

        if let Some(cycle) = dependency_chain(&waiting, &dependency, &dependent) {
            return Err(self.depends_on_itself(cycle));
        }

        waiting.push((dependent.clone(), dependency.clone()));

        Ok(Waiting {
            services: self.clone(),
            edge: (dependent, dependency),
        })
    }

    /// The error for factories waiting for each other in a cycle. The message starts from a service
    /// when the cycle has one.
    fn depends_on_itself(&self, mut cycle: Vec<Product>) -> Error {
        let first_service = cycle
            .iter()
            .position(|product| matches!(product, Product::Service(_)))
            .unwrap_or(0);
        cycle.rotate_left(first_service);

        let names: Vec<String> = cycle
            .iter()
            .chain(cycle.first())
            .map(|product| self.name(product))
            .collect();

        boot_error(format!(
            "{} depends on itself: {}",
            self.describe(&cycle[0]),
            names.join(" → ")
        ))
    }

    fn construct(&self, slot: &Arc<Slot>, scope: BuildScope) -> impl Future<Output = Result<Shared>> + Send + 'static {
        let Source::Factory(factory, lifetime) = &slot.source else {
            unreachable!("instances are built when they're registered")
        };
        let factory = Arc::clone(factory);
        let lifetime = *lifetime;
        let resolver = Resolver {
            config: Arc::clone(&self.0.config),
            services: Arc::downgrade(&self.0),
            dependent: Some(scope.clone()),
        };
        let (name, registered_by) = (slot.name, slot.registered_by());
        let slot = Arc::downgrade(slot);
        let app = self.0.app.clone();

        async move {
            let built = run_factory(&app, scope, async move { factory(resolver).await })
                .await
                .map_err(|error| error.for_boot(format!("Building `{name}`, registered by {registered_by}, failed")));

            if let Some(slot) = slot.upgrade().filter(|_| matches!(lifetime, Lifetime::Singleton)) {
                *slot.state.lock().unwrap_or_else(PoisonError::into_inner) = match &built {
                    Ok(service) => State::Built(Arc::clone(service)),
                    Err(_) => State::Idle,
                };
            }

            built
        }
    }

    fn missing(&self, name: &str, dependent: Option<&Product>) -> Error {
        let needed_by = match dependent {
            Some(dependent) => format!(", which {} needs", self.describe(dependent)),
            None => String::new(),
        };

        unregistered(name, &needed_by)
    }

    fn name(&self, product: &Product) -> String {
        match product {
            Product::Service(type_id) => self.slot(*type_id).map_or("unknown", |slot| slot.name).to_owned(),
            Product::Work(work) => work.to_string(),
        }
    }

    /// What a factory builds, as a sentence names it: a service's type in backticks, or the work.
    fn describe(&self, product: &Product) -> String {
        match product {
            Product::Service(_) => format!("`{}`", self.name(product)),
            Product::Work(work) => work.to_string(),
        }
    }
}

/// Run a factory in a context of its own, so its waits are tracked and a
/// panic fails like an error.
async fn run_factory<T>(
    app: &Weak<context::Shared>,
    scope: BuildScope,
    factory: impl Future<Output = Result<T>>,
) -> Result<T> {
    let app = app
        .upgrade()
        .ok_or_else(|| boot_error("The application was dropped before its services were built"))?;

    let _finish = FinishBuild { scope: scope.clone() };
    let context = Context::building(app, scope);
    context
        .scope(AssertUnwindSafe(factory).catch_unwind())
        .await
        .unwrap_or_else(|panic| Err(panic::into_error(&*panic)))
}

/// Record that the factory `context` runs for, if any, waits for `work`'s factory, so a cycle
/// back to it fails rather than hangs. The wait lasts until the returned guard is dropped.
pub(crate) fn wait_for_work(context: &Context, work: &str) -> Result<Option<Waiting>> {
    let Some(dependent) = context.build_scope().and_then(BuildScope::shared_owner) else {
        return Ok(None);
    };

    context
        .services()
        .wait_for(dependent.clone(), Product::Work(work.into()))
        .map(Some)
}

impl fmt::Debug for Services {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let slots = self.0.slots.read().unwrap_or_else(PoisonError::into_inner);
        let mut names: Vec<_> = slots.values().map(|slot| slot.name).collect();
        names.sort_unstable();

        f.debug_list().entries(names).finish()
    }
}

/// A factory waiting for another, until it's done or the wait is cancelled.
pub(crate) struct Waiting {
    services: Services,
    edge: (Product, Product),
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let mut waiting = self.services.0.waiting.lock().unwrap_or_else(PoisonError::into_inner);

        if let Some(position) = waiting.iter().position(|edge| *edge == self.edge) {
            waiting.swap_remove(position);
        }
    }
}

/// The chain of products from `from` to `to`, both included, in which each product's
/// factory waits for the next one, if there's such a chain.
fn dependency_chain(waiting: &[(Product, Product)], from: &Product, to: &Product) -> Option<Vec<Product>> {
    if from == to {
        return Some(vec![from.clone()]);
    }

    waiting
        .iter()
        .filter(|(dependent, _)| dependent == from)
        .find_map(|(_, dependency)| {
            let mut rest = dependency_chain(waiting, dependency, to)?;
            rest.insert(0, from.clone());

            Some(rest)
        })
}

/// Resolves the services a factory depends on, using each binding's lifetime.
#[derive(Clone)]
pub struct Resolver {
    config: Arc<Config>,
    /// Held weakly, so a service that keeps its factory's resolver doesn't keep the services alive.
    services: Weak<Inner>,
    /// What the factory that received this resolver builds.
    dependent: Option<BuildScope>,
}

impl Resolver {
    /// The application's configuration, after every config file has run.
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Resolve a service using its binding's lifetime. The handle keeps the
    /// same instance alive when stored in another service, and `T` needn't be `Clone`.
    ///
    /// # Errors
    ///
    /// Fails when no provider registered the service, when building it
    /// fails, or when it depends on itself.
    pub async fn resolve<T: ?Sized + Send + Sync + 'static>(&self) -> Result<Arc<T>> {
        let services = self
            .services
            .upgrade()
            .ok_or_else(|| boot_error("The application was dropped before its services were built"))?;

        Services(services).resolve_for(self.dependent.as_ref()).await
    }

    /// Run framework work's factory, such as a cache driver's, the way a service's factory runs.
    /// The factory runs in a context of its own, with a resolver whose waits are the work's, and a
    /// panic fails like an error. `work` names the work in errors, such as "the cache store `redis`".
    pub(crate) fn build_work<T, F, Fut>(
        &self,
        work: &str,
        factory: F,
    ) -> impl Future<Output = Result<T>> + Send + 'static
    where
        F: FnOnce(Resolver) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
        T: Send + 'static,
    {
        let scope = BuildScope::new(Product::Work(work.into()), Lifetime::Singleton, None);
        let resolver = Self {
            dependent: Some(scope.clone()),
            ..self.clone()
        };

        async move {
            let services = resolver
                .services
                .upgrade()
                .ok_or_else(|| boot_error("The application was dropped before its services were built"))?;
            let app = services.app.clone();
            drop(services);

            run_factory(&app, scope, async move { factory(resolver).await }).await
        }
    }

    /// A service that's already built, for code that can't wait for one to be built.
    #[cfg(any(feature = "database", feature = "redis"))]
    pub(crate) fn built<T: ?Sized + Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        Services(self.services.upgrade()?).built()
    }
}

impl fmt::Debug for Resolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Resolver").finish_non_exhaustive()
    }
}

pub(crate) fn boot_error(message: impl Into<String>) -> Error {
    Error::msg(StatusCode::INTERNAL_SERVER_ERROR, message)
}

/// The application's services, as providers' [`boot`](crate::foundation::ServiceProvider::boot)
/// methods and the application's [`booted`](crate::foundation::ApplicationBuilder::booted)
/// callbacks receive them. Configure services in their factories. Boot hooks validate them
/// and initialize integrations through their public APIs.
///
/// ```
/// use laravel::container::Container;
/// # pub struct Mailer;
/// # impl Mailer { fn validate(&self) -> laravel::Result<()> { Ok(()) } }
///
/// async fn boot(app: &Container) -> laravel::Result<()> {
///     app.resolve::<Mailer>().await?.validate()
/// }
/// ```
///
/// Shared services can't be reconfigured by assigning their fields:
///
/// ```compile_fail
/// use laravel::container::Container;
/// struct Mailer { sender: String }
/// async fn boot(app: &Container) -> laravel::Result<()> {
///     app.resolve::<Mailer>().await?.sender = "receipts@example.com".into();
///     Ok(())
/// }
/// ```
#[derive(Clone)]
pub struct Container {
    services: Services,
}

impl Container {
    pub(crate) const fn new(services: Services) -> Self {
        Self { services }
    }

    /// The application's configuration.
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.services.0.config
    }

    /// Resolve a service using its binding's lifetime, as factories and requests do.
    ///
    /// # Errors
    ///
    /// Fails when no provider registered the service, or when building it fails.
    pub async fn resolve<T: ?Sized + Send + Sync + 'static>(&self) -> Result<Arc<T>> {
        self.services.resolve().await
    }
}

impl fmt::Debug for Container {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Container")
            .field("services", &self.services)
            .finish_non_exhaustive()
    }
}

/// A service from the container, from anywhere the application runs.
/// Handlers usually take an [`Inject`] argument instead. Middleware and helpers,
/// such as the closures given to [`once`](crate::once()), have no such argument.
///
/// ```no_run
/// # #[derive(Clone)] pub struct Plan;
/// pub struct Billing;
/// impl Billing { async fn plan(&self) -> Option<Plan> { None } }
///
/// pub async fn plan() -> laravel::Result<Option<Plan>> {
///     Ok(laravel::resolve::<Billing>().await?.plan().await)
/// }
/// ```
///
/// Singletons are built on first resolution, and transient bindings are built on every resolution.
///
/// # Errors
///
/// Fails when no provider registered the service, when building it fails, or when
/// the service depends on itself, such as when its own factory resolves it.
///
/// # Panics
///
/// Panics outside of the application. See [`Context`].
#[track_caller]
pub fn resolve<T: ?Sized + Send + Sync + 'static>() -> impl Future<Output = Result<Inject<T>>> + Send {
    // Look the context up on first poll so `app.scope(laravel::resolve())` works...
    let caller = Location::caller();
    async move {
        let context = Context::expect_for("laravel::resolve()", caller);
        inject_in(&context).await
    }
}

/// A service from the container, as a handler argument.
///
/// ```
/// use laravel::container::Inject;
///
/// pub struct Stripe { key: String }
/// impl Stripe { async fn charge(&self, cents: u64) {} }
///
/// async fn checkout(stripe: Inject<Stripe>) -> &'static str {
///     stripe.charge(2_000).await;
///     "Paid"
/// }
/// ```
///
/// `T` may be a trait object, such as `Inject<dyn CacheStore>`, registered
/// with [`Registrar::instance_as`], [`Registrar::singleton_as`], or [`Registrar::bind_as`].
/// Cloning an injection shares the same service and does not require `T: Clone`.
///
/// The service is built using its binding's lifetime. When no provider registered the service,
/// or building it fails, `Inject` rejects the request with a server error, which is reported.
pub struct Inject<T: ?Sized>(Arc<T>);

impl<T: ?Sized> Inject<T> {
    pub(crate) const fn new(service: Arc<T>) -> Self {
        Self(service)
    }
}

impl<T: ?Sized> Deref for Inject<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: ?Sized> Clone for Inject<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

/// The shared handle, for storing the service in something that keeps it, such as another
/// value's `Arc<T>` field.
///
/// ```
/// use std::sync::Arc;
/// use laravel::container::Inject;
///
/// pub struct Mailer;
/// pub struct Receipt { mailer: Arc<Mailer> }
///
/// async fn send(mailer: Inject<Mailer>) {
///     let receipt = Receipt { mailer: mailer.into() };
/// }
/// ```
impl<T: ?Sized> From<Inject<T>> for Arc<T> {
    fn from(service: Inject<T>) -> Self {
        service.0
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for Inject<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<S, T> FromRequestParts<S> for Inject<T>
where
    S: Send + Sync,
    T: ?Sized + Send + Sync + 'static,
{
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self> {
        let Some(services) = parts.extensions.get::<Services>() else {
            return Err(unregistered(type_name::<T>(), ""));
        };

        services.resolve().await.map(Inject)
    }
}

/// A service, built first if it isn't yet, as [`Inject`] holds it.
pub(crate) async fn inject<T: ?Sized + Send + Sync + 'static>(services: &Services) -> Result<Inject<T>> {
    services.resolve().await.map(Inject)
}

/// A service for code running in `context`, such as an event listener.
pub(crate) async fn inject_in<T: ?Sized + Send + Sync + 'static>(context: &Context) -> Result<Inject<T>> {
    // Inside a factory, wait as the factory would, so a cycle back to its service fails rather than hangs...
    context.services().resolve_for(context.build_scope()).await.map(Inject)
}

/// A service the framework registers as an instance, for helpers that can't wait for one
/// to be built.
///
/// # Panics
///
/// Panics outside of the application, or when the service isn't built.
#[track_caller]
pub(crate) fn built<T: ?Sized + Send + Sync + 'static>(helper: &str) -> Inject<T> {
    let context = Context::expect(helper);
    let Some(service) = context.services().built() else {
        panic!(
            "`{helper}` needs `{}` registered with `app.instance(..)`, since it can't wait for a factory",
            type_name::<T>()
        )
    };

    Inject(service)
}

/// Why a service can't be found, and how to register it.
pub(crate) fn unregistered(name: &str, needed_by: &str) -> Error {
    boot_error(format!(
        "There's no `{name}` service{needed_by}: register it with a `#[singleton]` function, `app.singleton(..)` \
         or `app.instance(..)` (use `#[singleton(as = ..)]`, `app.singleton_as(..)` or `app.instance_as(..)` for \
         trait objects)"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::foundation::{ServiceProvider, StartupError};

    struct Discovered(&'static str);

    inventory::submit! {
        __Registration {
            crate_name: "app",
            name: || "app::discovered",
            register: |app| { app.__service(|_| async { Ok(Discovered("discovered")) }, false); },
        }
    }

    #[tokio::test]
    async fn app_services_are_discovered_after_providers_and_before_application_callbacks() {
        struct Package;
        impl ServiceProvider for Package {
            fn register(&self, app: &mut Registrar) {
                app.instance(Discovered("provider"));
            }
        }
        let discovered = crate::Application::configure()
            .replace_env(crate::config::Env::default())
            .with_providers(|providers| {
                providers.add(Package);
            })
            .create();
        assert_eq!(discovered.resolve::<Discovered>().await.0.0, "discovered");

        let replaced = crate::Application::configure()
            .replace_env(crate::config::Env::default())
            .with_services(|app| {
                app.instance(Discovered("application"));
            })
            .create();
        assert_eq!(replaced.resolve::<Discovered>().await.0.0, "application");
    }

    struct Contested;
    trait Contract: Send + Sync {}
    impl Contract for Contested {}

    inventory::submit! {
        __Registration {
            crate_name: "conflicting_package",
            name: || "conflicting_package::first",
            register: |app| { app.__service(|_| async { Ok(Contested) }, false).__contract::<dyn Contract>(|service| service); },
        }
    }
    inventory::submit! {
        __Registration {
            crate_name: "conflicting_package",
            name: || "conflicting_package::second",
            register: |app| { app.__service(|_| async { Ok(Contested) }, false); },
        }
    }
    inventory::submit! {
        __Registration {
            crate_name: "other_package",
            name: || "other_package::replacement",
            register: |app| { app.__service(|_| async { Ok(Contested) }, false); },
        }
    }

    #[test]
    fn two_discovered_services_of_one_type_in_a_crate_stop_the_application() {
        struct Conflicting;
        impl ServiceProvider for Conflicting {
            fn register(&self, app: &mut Registrar) {
                app.discover("conflicting_package").discover("conflicting_package");
            }
        }
        let error = crate::Application::configure()
            .replace_env(crate::config::Env::default())
            .with_providers(|providers| {
                providers.add(Conflicting);
            })
            .try_create()
            .unwrap_err();

        assert_eq!(
            error,
            StartupError::Services(vec![format!(
                "`{}` is registered by both `conflicting_package::first` and `conflicting_package::second`",
                type_name::<Contested>()
            )])
        );
    }

    #[test]
    fn a_crate_may_replace_another_crates_discovered_service() {
        let mut registrar = Registrar::new(Arc::new(Config::default()));
        registrar.discover("other_package");
        registrar.discover_services("conflicting_package");

        assert_eq!(registrar.conflicts.len(), 1, "{:?}", registrar.conflicts);
        assert!(registrar.conflicts[0].contains("`conflicting_package::first` and `conflicting_package::second`"));
    }
}
