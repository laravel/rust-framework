//! The service container: how providers share services, such as clients
//! and connection pools, with the rest of the application.
//!
//! Services go through three phases, each with its own type, so a step
//! that's wrong for a phase doesn't compile:
//!
//! 1. **Register.** Providers declare services on a [`Registrar`]. Nothing
//!    is built yet.
//! 2. **Build.** When the application boots, every service is built once,
//!    in dependency order: a factory resolves the services it needs from
//!    its [`Resolver`]. A missing service or a cycle fails the boot.
//! 3. **Boot.** Providers receive the [`Container`] of shared services to
//!    validate them and initialize integrations.
//!
//! Services are shared from construction onward, including with every request:
//! handlers take an [`Inject`] argument, and middleware, and anything else
//! running in the application, call [`resolve`].

use std::any::{TypeId, type_name};
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::ops::Deref;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use axum::extract::FromRequestParts;
use futures_util::FutureExt;
use http::StatusCode;
use http::request::Parts;
use tokio::sync::OnceCell;

use crate::config::Config;
use crate::console::Commands;
use crate::context::Context;
use crate::error::{Error, Result};
use crate::event::Dispatcher;
use crate::exceptions::{Exceptions, panic};
use crate::foundation::{LogLayers, Routing};
use crate::http::MiddlewareConfig;
use crate::schedule::Schedule;
use crate::session::Drivers;
use crate::type_map::{Shared, TypeMap};
use crate::view::ViewConfig;

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
type Factory = Box<dyn FnOnce(Resolver) -> BoxFuture<'static, Result<Shared>> + Send>;

/// How a service comes to be.
enum Source {
    Instance(Shared),
    Factory(Factory),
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
/// The config is final by then, so it can decide which services to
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
        }
    }

    /// Attribute what's registered next to a provider, or to the
    /// application with `None`, for error messages.
    pub(crate) fn provider(&mut self, provider: Option<&'static str>) {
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
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Register event listeners before automatic application discovery and application callbacks.
    pub fn events(&mut self) -> &mut Dispatcher {
        &mut self.events
    }

    /// Register named session factories; only the selected factory runs during boot.
    pub fn sessions(&mut self) -> &mut Drivers {
        &mut self.sessions
    }

    /// Register named cache drivers; each store using one is created by its factory during boot.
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
    pub fn cache(&mut self) -> &mut crate::cache::Drivers {
        &mut self.cache
    }

    /// Register routes and package assets before application routing callbacks.
    pub fn routing(&mut self) -> &mut Routing {
        &mut self.routing
    }

    /// Configure middleware before application middleware callbacks.
    pub fn middleware(&mut self) -> &mut MiddlewareConfig {
        &mut self.middleware
    }

    /// Register view engines, namespaces and shared data before application view callbacks.
    pub fn views(&mut self) -> &mut ViewConfig {
        &mut self.views
    }

    /// Register tracing layers before application logging callbacks.
    pub fn logging(&mut self) -> &mut LogLayers {
        &mut self.logging
    }

    /// Register error reporting and rendering before application exception callbacks.
    pub fn exceptions(&mut self) -> &mut Exceptions {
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
    pub fn commands(&mut self) -> &mut Commands {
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
    pub fn schedule(&mut self) -> &mut Schedule {
        &mut self.schedule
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
    /// let app = Application::configure().with_env(Env::default())
    ///     .with_services(|app| {
    ///         app.instance_as(Arc::new(Hello) as Arc<dyn Greeting>);
    ///     }).create();
    /// laravel::testing::__run(async {
    ///     assert_eq!(app.resolve::<dyn Greeting>().await.text(), "Hello");
    /// });
    /// ```
    pub fn instance_as<T: ?Sized + Send + Sync + 'static>(&mut self, service: Arc<T>) -> &mut Self {
        self.bind::<T>(Source::Instance(Arc::new(service)))
    }

    /// Register a service built once, when the application boots, by an
    /// async factory. The factory resolves the services it depends on from
    /// the [`Resolver`] it's given, whatever order they were registered in.
    ///
    /// Registering the same type again replaces it, so a later provider,
    /// such as the application's own, can swap a package's service.
    pub fn singleton<T, F, Fut>(&mut self, factory: F) -> &mut Self
    where
        T: Send + Sync + 'static,
        F: FnOnce(Resolver) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        self.singleton_as(move |app| async move { factory(app).await.map(Arc::new) })
    }

    /// Register a shared service built once during boot, including a trait object.
    ///
    /// The factory returns `Arc<T>` and the key is `T`. It may resolve a concrete
    /// singleton and return its handle as a trait object without rebuilding it.
    /// The trait must support dynamic dispatch and be `Send + Sync + 'static`.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use laravel::{Application, config::Env, container::Inject};
    /// trait Greeting: Send + Sync { fn text(&self) -> &str; }
    /// struct Hello;
    /// impl Greeting for Hello { fn text(&self) -> &str { "Hello" } }
    /// let app = Application::configure().with_env(Env::default())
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
        F: FnOnce(Resolver) -> Fut + Send + 'static,
        Fut: Future<Output = Result<Arc<T>>> + Send + 'static,
    {
        let factory: Factory =
            Box::new(move |resolver| Box::pin(async move { Ok(Arc::new(factory(resolver).await?) as Shared) }));

        self.bind::<T>(Source::Factory(factory))
    }

    fn bind<T: ?Sized + 'static>(&mut self, source: Source) -> &mut Self {
        let binding = Binding {
            type_id: TypeId::of::<T>(),
            name: type_name::<T>(),
            provider: self.provider,
            source,
        };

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

/// A service being built: how to build it, and then how building it went.
struct Slot {
    type_id: TypeId,
    name: &'static str,
    provider: Option<&'static str>,
    source: Mutex<Option<Source>>,
    /// Concurrent requests for the service wait for the one building it, and
    /// every request receives the same service, or the same failure.
    built: OnceCell<Result<Shared>>,
}

struct Building {
    config: Arc<Config>,
    slots: Vec<Slot>,
    index: HashMap<TypeId, usize>,
    /// Which services' factories are waiting for which others, as
    /// `(dependent, dependency)`: a cycle here is a service that depends
    /// on itself, whether through one chain of factories or factories
    /// resolving services concurrently.
    waiting: Mutex<Vec<(usize, usize)>>,
}

/// Resolves the services a factory depends on, while services are built.
///
/// Services are built in dependency order: resolving one that isn't built
/// yet builds it first.
#[derive(Clone)]
pub struct Resolver {
    building: Arc<Building>,
    /// The service whose factory this was given, if any.
    dependent: Option<usize>,
}

impl Resolver {
    pub(crate) fn new(config: Arc<Config>, bindings: Vec<Binding>) -> Self {
        let index = bindings
            .iter()
            .enumerate()
            .map(|(index, binding)| (binding.type_id, index))
            .collect();

        let slots = bindings
            .into_iter()
            .map(|binding| Slot {
                type_id: binding.type_id,
                name: binding.name,
                provider: binding.provider,
                source: Mutex::new(Some(binding.source)),
                built: OnceCell::new(),
            })
            .collect();

        Self {
            building: Arc::new(Building {
                config,
                slots,
                index,
                waiting: Mutex::new(Vec::new()),
            }),
            dependent: None,
        }
    }

    /// The application's configuration, after every config file has run.
    pub fn config(&self) -> &Config {
        &self.building.config
    }

    /// A shared service, built first if it isn't yet. The handle keeps the
    /// same instance alive when stored in another service; `T` needn't be `Clone`.
    ///
    /// # Errors
    ///
    /// Fails when no provider registered the service, when building it
    /// fails, or when it depends on itself.
    pub async fn resolve<T: ?Sized + Send + Sync + 'static>(&self) -> Result<Arc<T>> {
        let Some(&index) = self.building.index.get(&TypeId::of::<T>()) else {
            return Err(self.missing_service(type_name::<T>()));
        };

        self.build(index)
            .await?
            .downcast_ref::<Arc<T>>()
            .cloned()
            .ok_or_else(|| self.missing_service(type_name::<T>()))
    }

    /// Build every service, then hand them over for booting.
    pub(crate) async fn build_all(self) -> Result<Container> {
        for index in 0..self.building.slots.len() {
            self.build(index).await?;
        }

        let building = Arc::try_unwrap(self.building).map_err(|_| {
            boot_error("A service kept the `Resolver` it was built with: resolve what it needs instead")
        })?;

        let services = building
            .slots
            .into_iter()
            .map(|slot| {
                let value = slot.built.into_inner().and_then(Result::ok);
                (slot.type_id, slot.name, value.expect("every service was built"))
            })
            .collect();

        Ok(Container {
            config: building.config,
            services,
        })
    }

    /// Build a service once, or wait for it to be built, then share how it went.
    async fn build(&self, index: usize) -> Result<&Shared> {
        let slot = &self.building.slots[index];

        if let Some(built) = slot.built.get() {
            return built.as_ref().map_err(Clone::clone);
        }

        let _waiting = match self.dependent {
            Some(dependent) => Some(self.wait_for(dependent, index)?),
            None => None,
        };

        let built = slot.built.get_or_init(|| self.construct(index)).await;

        built.as_ref().map_err(Clone::clone)
    }

    /// Note that a service's factory waits for another service, unless
    /// that service is waiting for it, which would never end.
    fn wait_for(&self, dependent: usize, dependency: usize) -> Result<Waiting<'_>> {
        let mut waiting = self.building.waiting.lock().unwrap_or_else(PoisonError::into_inner);

        if let Some(chain) = dependency_chain(&waiting, dependency, dependent) {
            let names: Vec<&str> = chain
                .iter()
                .chain([&dependency])
                .map(|&index| self.building.slots[index].name)
                .collect();

            return Err(boot_error(format!(
                "`{}` depends on itself: {}",
                self.building.slots[dependency].name,
                names.join(" → ")
            )));
        }

        waiting.push((dependent, dependency));

        Ok(Waiting {
            building: &self.building,
            edge: (dependent, dependency),
        })
    }

    async fn construct(&self, index: usize) -> Result<Shared> {
        let slot = &self.building.slots[index];
        let registered_by = match slot.provider {
            Some(provider) => format!("`{provider}`"),
            None => "the application".to_owned(),
        };

        // Only a construction that never finished leaves the source taken and the outcome unset...
        let source = slot.source.lock().unwrap_or_else(PoisonError::into_inner).take();
        let factory = match source {
            Some(Source::Instance(value)) => return Ok(value),
            Some(Source::Factory(factory)) => factory,
            None => {
                return Err(boot_error(format!(
                    "Building `{}`, registered by {registered_by}, was cancelled: a factory stopped waiting for it",
                    slot.name
                )));
            }
        };

        let resolver = Self {
            building: Arc::clone(&self.building),
            dependent: Some(index),
        };

        // A panicking factory fails like an erring one, naming the service and where it panicked...
        let built = AssertUnwindSafe(factory(resolver)).catch_unwind().await;

        built
            .unwrap_or_else(|panic| Err(panic::into_error(&*panic)))
            .map_err(|error| {
                error.for_boot(format!(
                    "Building `{}`, registered by {registered_by}, failed",
                    slot.name
                ))
            })
    }

    fn missing_service(&self, name: &str) -> Error {
        let needed_by = match self.dependent {
            Some(dependent) => format!(", which `{}` needs", self.building.slots[dependent].name),
            None => String::new(),
        };

        boot_error(format!(
            "There's no `{name}` service{needed_by}: register it with `app.singleton(..)` or `app.instance(..)` \
             (use `app.singleton_as(..)` or `app.instance_as(..)` for trait objects)"
        ))
    }
}

/// A factory waiting for a service, until it's built or the wait is
/// cancelled.
struct Waiting<'a> {
    building: &'a Building,
    edge: (usize, usize),
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut waiting = self.building.waiting.lock().unwrap_or_else(PoisonError::into_inner);

        if let Some(position) = waiting.iter().position(|edge| *edge == self.edge) {
            waiting.swap_remove(position);
        }
    }
}

/// The services from one to another through what each is waiting for,
/// both included, if there's such a chain.
fn dependency_chain(waiting: &[(usize, usize)], from: usize, to: usize) -> Option<Vec<usize>> {
    if from == to {
        return Some(vec![from]);
    }

    waiting
        .iter()
        .filter(|(dependent, _)| *dependent == from)
        .find_map(|&(_, dependency)| {
            let mut rest = dependency_chain(waiting, dependency, to)?;
            rest.insert(0, from);

            Some(rest)
        })
}

impl fmt::Debug for Resolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Resolver").finish_non_exhaustive()
    }
}

pub(crate) fn boot_error(message: impl Into<String>) -> Error {
    Error::msg(StatusCode::INTERNAL_SERVER_ERROR, message)
}

/// The shared services available to providers during
/// [`ServiceProvider::boot`](crate::foundation::ServiceProvider::boot).
/// Configure services in their factories; boot hooks validate them and
/// initialize integrations through their public APIs.
///
/// ```
/// use laravel::container::Container;
/// # pub struct Mailer;
/// # impl Mailer { fn validate(&self) -> laravel::Result<()> { Ok(()) } }
///
/// fn boot(app: &Container) -> laravel::Result<()> {
///     app.resolve::<Mailer>().validate()
/// }
/// ```
///
/// Shared services can't be reconfigured by assigning their fields:
///
/// ```compile_fail
/// use laravel::container::Container;
/// struct Mailer { sender: String }
/// fn boot(app: &Container) {
///     app.resolve::<Mailer>().sender = "receipts@example.com".into();
/// }
/// ```
pub struct Container {
    config: Arc<Config>,
    pub(crate) services: Services,
}

impl Container {
    /// The application's configuration.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// A shared service, or `None` when no provider registered it.
    pub fn try_resolve<T: ?Sized + Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.services.service()
    }

    /// A shared service, the same instance factories and requests receive.
    ///
    /// # Panics
    ///
    /// Panics when no provider registered it.
    #[track_caller]
    pub fn resolve<T: ?Sized + Send + Sync + 'static>(&self) -> Arc<T> {
        let Some(service) = self.try_resolve() else {
            panic!("{}", missing::<T>())
        };

        service
    }
}

impl fmt::Debug for Container {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Container")
            .field("services", &self.services)
            .finish_non_exhaustive()
    }
}

/// The application's services, once booted, shared with every request.
pub(crate) type Services = TypeMap;

/// A service from the container, from anywhere a request is handled.
/// Handlers usually take an [`Inject`] argument
/// instead, but helpers, such as the closures given to
/// [`once`](crate::once), have none.
///
/// ```no_run
/// # #[derive(Clone)] pub struct Plan;
/// pub struct Billing;
/// impl Billing { async fn plan(&self) -> Option<Plan> { None } }
///
/// pub async fn plan() -> Option<Plan> {
///     laravel::resolve::<Billing>().plan().await
/// }
/// ```
///
/// # Panics
///
/// Panics outside of the application (see [`Context`](crate::context::Context)),
/// while it boots, when factories and boot hooks resolve services from their
/// [`Resolver`] or [`Container`] instead, or when no service provider registered it.
#[track_caller]
pub fn resolve<T: ?Sized + Send + Sync + 'static>() -> Inject<T> {
    let context = Context::expect("laravel::resolve()");

    let Some(service) = booted(&context, "laravel::resolve()").service() else {
        panic!("{}", missing::<T>())
    };

    Inject(service)
}

/// The services of the application a context runs in.
///
/// # Panics
///
/// Panics while the application boots, naming the helper that needs them.
#[track_caller]
pub(crate) fn booted<'a>(context: &'a Context, helper: &str) -> &'a Services {
    let Some(services) = context.services() else {
        panic!("{}", booting(helper))
    };

    services
}

/// Why a helper can't be used while the application boots, and what to use instead.
pub(crate) fn booting(helper: &str) -> String {
    format!(
        "`{helper}` can't be used while the application boots: factories resolve services \
         from their `Resolver`, and boot hooks from their `Container`"
    )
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
/// with [`Registrar::instance_as`] or [`Registrar::singleton_as`].
/// Cloning an injection shares the same service and does not require `T: Clone`.
///
/// Responds with a server error when no provider registered the service.
pub struct Inject<T: ?Sized>(Arc<T>);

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
        parts
            .extensions
            .get::<Arc<Services>>()
            .and_then(|services| services.service())
            .map(Inject)
            .ok_or_else(|| boot_error(missing::<T>()))
    }
}

/// A booted service, as [`Inject`] holds it.
pub(crate) fn inject<T: ?Sized + Send + Sync + 'static>(services: &Services) -> Option<Inject<T>> {
    services.service().map(Inject)
}

/// Why a service can't be found, and how to register it.
pub(crate) fn missing<T: ?Sized>() -> String {
    format!(
        "There's no `{}` service: register it with `app.singleton(..)` or `app.instance(..)` \
         (use `app.singleton_as(..)` or `app.instance_as(..)` for trait objects)",
        type_name::<T>()
    )
}
