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
//! 3. **Boot.** Providers receive the [`Container`] of built services, with
//!    mutable access, to wire them together.
//!
//! Then services are frozen and shared, read-only, with every request:
//! handlers take an [`Inject`] argument, and middleware, and anything else
//! running in the application, call [`resolve`].

use std::any::{TypeId, type_name};
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::ops::Deref;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use axum::extract::FromRequestParts;
use http::StatusCode;
use http::request::Parts;
use tokio::sync::OnceCell;

use crate::config::Config;
use crate::context::Context;
use crate::error::{Error, Result};
use crate::type_map::{Owned as Value, Shared, TypeMap};
type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
type Factory = Box<dyn FnOnce(Resolver) -> BoxFuture<'static, Result<Value>> + Send>;

/// How a service comes to be.
enum Source {
    Instance(Value),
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

/// Declares a provider's services, in
/// [`ServiceProvider::register`](crate::foundation::ServiceProvider::register).
///
/// The config is final by then, so it can decide which services to
/// register, or which implementation to build:
///
/// ```
/// use laravel::container::Registrar;
/// # #[derive(Clone)] pub struct Database;
/// # impl Database { async fn connect(url: &str) -> laravel::Result<Self> { Ok(Database) } }
/// # pub struct Mailer;
/// # impl Mailer { fn new(database: Database) -> Self { Mailer } }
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
///         Ok(Mailer::new(database.clone()))
///     });
/// }
/// ```
pub struct Registrar {
    config: Arc<Config>,
    bindings: Vec<Binding>,
    provider: Option<&'static str>,
}

impl Registrar {
    pub(crate) fn new(config: Arc<Config>) -> Self {
        Self {
            config,
            bindings: Vec::new(),
            provider: None,
        }
    }

    /// Attribute what's registered next to a provider, or to the
    /// application with `None`, for error messages.
    pub(crate) fn provider(&mut self, provider: Option<&'static str>) {
        self.provider = provider;
    }

    pub(crate) fn into_bindings(self) -> Vec<Binding> {
        self.bindings
    }

    /// The application's configuration, after every config file has run.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Register a service that's already built.
    pub fn instance<T: Send + Sync + 'static>(&mut self, service: T) -> &mut Self {
        self.bind::<T>(Source::Instance(Box::new(service)))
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
        let factory: Factory =
            Box::new(move |resolver| Box::pin(async move { Ok(Box::new(factory(resolver).await?) as Value) }));

        self.bind::<T>(Source::Factory(factory))
    }

    fn bind<T: 'static>(&mut self, source: Source) -> &mut Self {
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

/// A service being built: its value once built, and until then, how to build it.
struct Slot {
    type_id: TypeId,
    name: &'static str,
    provider: Option<&'static str>,
    source: Mutex<Option<Source>>,
    /// Concurrent requests for the service wait for the one building it.
    value: OnceCell<Value>,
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
                value: OnceCell::new(),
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

    /// A service, built first if it isn't yet.
    ///
    /// # Errors
    ///
    /// Fails when no provider registered the service, when building it
    /// fails, or when it depends on itself.
    pub async fn resolve<T: Send + Sync + 'static>(&self) -> Result<&T> {
        let Some(&index) = self.building.index.get(&TypeId::of::<T>()) else {
            return Err(self.missing(type_name::<T>()));
        };

        self.build(index).await?;

        self.building.slots[index]
            .value
            .get()
            .and_then(|value| value.downcast_ref())
            .ok_or_else(|| self.missing(type_name::<T>()))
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
                let value = slot.value.into_inner().expect("every service was built");
                (slot.type_id, slot.name, value)
            })
            .collect();

        Ok(Container {
            config: building.config,
            services,
        })
    }

    async fn build(&self, index: usize) -> Result<()> {
        let slot = &self.building.slots[index];
        if slot.value.initialized() {
            return Ok(());
        }

        let _waiting = match self.dependent {
            Some(dependent) => Some(self.wait_for(dependent, index)?),
            None => None,
        };

        slot.value.get_or_try_init(|| self.construct(index)).await?;
        Ok(())
    }

    /// Note that a service's factory waits for another service, unless
    /// that service is waiting for it, which would never end.
    fn wait_for(&self, dependent: usize, dependency: usize) -> Result<Waiting<'_>> {
        let mut waiting = self.building.waiting.lock().unwrap_or_else(PoisonError::into_inner);

        if let Some(chain) = chain(&waiting, dependency, dependent) {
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

    fn construct(&self, index: usize) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async move {
            let slot = &self.building.slots[index];
            let registered_by = match slot.provider {
                Some(provider) => format!("`{provider}`"),
                None => "the application".to_owned(),
            };

            // Only one caller constructs a service at a time, so it's gone
            // only when an earlier attempt failed or was cancelled.
            let source = slot.source.lock().unwrap_or_else(PoisonError::into_inner).take();
            let Some(source) = source else {
                return Err(boot_error(format!(
                    "Building `{}`, registered by {registered_by}, failed earlier",
                    slot.name
                )));
            };

            match source {
                Source::Instance(value) => Ok(value),
                Source::Factory(factory) => {
                    let resolver = Self {
                        building: Arc::clone(&self.building),
                        dependent: Some(index),
                    };

                    factory(resolver).await.map_err(|error| {
                        boot_error(format!(
                            "Building `{}`, registered by {registered_by}, failed: {error}",
                            slot.name
                        ))
                    })
                }
            }
        })
    }

    fn missing(&self, name: &str) -> Error {
        let needed_by = match self.dependent {
            Some(dependent) => format!(", which `{}` needs", self.building.slots[dependent].name),
            None => String::new(),
        };

        boot_error(format!(
            "There's no `{name}` service{needed_by}: register it with `app.singleton(..)` or `app.instance(..)`"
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
fn chain(waiting: &[(usize, usize)], from: usize, to: usize) -> Option<Vec<usize>> {
    if from == to {
        return Some(vec![from]);
    }

    waiting
        .iter()
        .filter(|(dependent, _)| *dependent == from)
        .find_map(|&(_, dependency)| {
            let mut rest = chain(waiting, dependency, to)?;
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

/// The built services, while providers boot: in
/// [`ServiceProvider::boot`](crate::foundation::ServiceProvider::boot), they
/// wire services together, with mutable access to every one of them.
///
/// ```
/// use laravel::container::Container;
/// # pub struct Mailer;
/// # impl Mailer { fn set_sender(&mut self, sender: &str) {} }
///
/// fn boot(app: &mut Container) -> laravel::Result<()> {
///     app.resolve_mut::<Mailer>().set_sender("receipts@example.com");
///     Ok(())
/// }
/// ```
pub struct Container {
    config: Arc<Config>,
    services: TypeMap<Value>,
}

impl Container {
    /// The application's configuration.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// A service, or `None` when no provider registered it.
    pub fn try_resolve<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.services.get()
    }

    /// A service, to change, or `None` when no provider registered it.
    pub fn try_resolve_mut<T: Send + Sync + 'static>(&mut self) -> Option<&mut T> {
        self.services.get_mut()
    }

    /// A service.
    ///
    /// # Panics
    ///
    /// Panics when no provider registered it.
    #[track_caller]
    pub fn resolve<T: Send + Sync + 'static>(&self) -> &T {
        let Some(service) = self.try_resolve() else {
            panic!("{}", missing::<T>())
        };
        service
    }

    /// A service, to change: while the application boots, services are
    /// its own, so a provider can wire them together, such as by configuring
    /// a built client. Once it has booted, they're shared, read-only.
    ///
    /// # Panics
    ///
    /// Panics when no provider registered it.
    #[track_caller]
    pub fn resolve_mut<T: Send + Sync + 'static>(&mut self) -> &mut T {
        let Some(service) = self.try_resolve_mut() else {
            panic!("{}", missing::<T>())
        };
        service
    }

    /// Share the services, read-only, with every request.
    pub(crate) fn freeze(self) -> Services {
        self.services.into_shared()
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
pub(crate) type Services = TypeMap<Shared>;

/// A service from the container, from anywhere a request is handled:
/// PHP Laravel's `app()` helper. Handlers usually take an [`Inject`] argument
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
/// or when no service provider registered it.
#[track_caller]
pub fn resolve<T: Send + Sync + 'static>() -> Inject<T> {
    let context = Context::expect("laravel::resolve()");

    let Some(service) = context.services().and_then(Services::shared) else {
        panic!("{}", missing::<T>())
    };
    Inject(service)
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
/// Responds with a server error when no provider registered the service.
pub struct Inject<T>(Arc<T>);

impl<T> Deref for Inject<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> Clone for Inject<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T: fmt::Debug> fmt::Debug for Inject<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<S, T> FromRequestParts<S> for Inject<T>
where
    S: Send + Sync,
    T: Send + Sync + 'static,
{
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self> {
        parts
            .extensions
            .get::<Arc<Services>>()
            .and_then(|services| services.shared())
            .map(Inject)
            .ok_or_else(|| boot_error(missing::<T>()))
    }
}

/// A booted service, as [`Inject`] holds it.
pub(crate) fn inject<T: Send + Sync + 'static>(services: &Services) -> Option<Inject<T>> {
    services.shared().map(Inject)
}

/// Why a service can't be found, and how to register it.
pub(crate) fn missing<T>() -> String {
    format!(
        "There's no `{}` service: register it with `app.singleton(..)` or `app.instance(..)`",
        type_name::<T>()
    )
}
