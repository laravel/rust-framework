//! Typed events, async listeners and service injection.
//!
//! Tagged listeners in the `app` crate are discovered automatically. Register
//! other listeners with [`ApplicationBuilder::with_events`](crate::foundation::ApplicationBuilder::with_events).
//! Dispatching awaits listeners in registration order and returns the first failure.
//!
//! ```
//! use laravel::{Application, event::{self, Event}};
//!
//! struct OrderPlaced { id: u64 }
//! async fn record_order(event: Event<OrderPlaced>) { assert_eq!(event.id, 42); }
//!
//! let app = Application::configure()
//!     .with_env(laravel::config::Env::default())
//!     .with_events(|events, _| { events.listen(record_order); })
//!     .create();
//! laravel::testing::__run(async {
//!     app.scope(event::dispatch(OrderPlaced { id: 42 })).await.unwrap();
//! });
//! ```

mod fake;

pub use fake::{EventFake, fake};

use std::any::{Any, TypeId, type_name};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::ops::Deref;
use std::sync::Arc;

#[cfg(test)]
use futures_util::FutureExt;
use futures_util::future::BoxFuture;

use crate::Result;
use crate::container::{self, Inject};
use crate::context::Context;

/// Mark an async function as an event listener.
///
/// Applications automatically discover tagged functions in their `app` library
/// crate. Packages and custom crate names opt in with [`Dispatcher::discover`].
///
/// The first argument is an [`Event<T>`](Event), followed by up to fifteen
/// `Inject<T>` arguments. Return `()` or `laravel::Result<()>`.
/// Generic, unsafe and non-async functions are not supported.
///
/// ```
/// use laravel::event::{Event, listener};
/// struct OrderPlaced;
/// #[listener]
/// async fn record_order(_: Event<OrderPlaced>) {}
/// laravel::Application::configure();
/// ```
///
/// ```compile_fail
/// #[laravel::event::listener]
/// fn invalid() {}
/// ```
///
/// ```compile_fail
/// #[laravel::event::listener]
/// async fn invalid(_: laravel::event::Event<String>) -> bool { false }
/// ```
pub use laravel_omega_macros::listener;

/// A read-only handle to an event shared by every listener of one dispatch.
///
/// Dereferences to `T`. Cloning copies the handle, without cloning the event.
/// Events need only `Send + Sync + 'static`, with no derives or framework trait.
///
/// ```
/// use laravel::event::Event;
/// struct OrderPlaced { id: u64 }
/// async fn record(event: Event<OrderPlaced>) { let _id = event.id; }
/// ```
pub struct Event<T>(Arc<T>);

impl<T> Deref for Event<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> Clone for Event<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T: fmt::Debug> fmt::Debug for Event<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

type Payload = Arc<dyn Any + Send + Sync>;
type Call = Box<dyn Fn(Payload) -> BoxFuture<'static, Result<()>> + Send + Sync>;

/// Listeners configured during application setup, then shared read-only.
///
/// Providers register first, then tagged listeners in `app` are discovered,
/// followed by the application's `with_events` hooks.
/// Registering a listener twice runs it twice; repeated discovery of a crate is ignored.
#[derive(Default)]
pub struct Dispatcher {
    listeners: HashMap<TypeId, Vec<Call>>,
    discovered: HashSet<String>,
    fakes: Arc<fake::Fakes>,
    #[cfg(feature = "database")]
    after_commit: HashSet<TypeId>,
}

impl Dispatcher {
    /// Defer dispatch of this event type until the active transaction's outermost commit.
    /// Without a transaction, dispatch behaves normally. Rollback discards the event.
    ///
    /// ```
    /// struct OrderPlaced;
    /// laravel::Application::configure().with_events(|events, _| {
    ///     events.after_commit::<OrderPlaced>();
    /// });
    /// ```
    #[cfg(feature = "database")]
    pub fn after_commit<E: Send + Sync + 'static>(&mut self) -> &mut Self {
        self.after_commit.insert(TypeId::of::<E>());
        self
    }

    /// Append a function or closure, inferring its event and injected service types.
    ///
    /// The event is the first argument. Other arguments must be `Inject<T>`.
    /// Listeners are async and return `()` or `laravel::Result<()>`.
    ///
    /// ```
    /// use laravel::event::{Dispatcher, Event};
    /// struct OrderPlaced;
    /// async fn record(_: Event<OrderPlaced>) {}
    /// Dispatcher::default().listen(record);
    /// ```
    pub fn listen<E, Args, H>(&mut self, listener: H) -> &mut Self
    where
        E: Send + Sync + 'static,
        H: Listener<E, Args>,
    {
        let listener = Arc::new(listener);
        self.listeners
            .entry(TypeId::of::<E>())
            .or_default()
            .push(Box::new(move |event| {
                let listener = Arc::clone(&listener);
                Box::pin(async move {
                    let event = event
                        .downcast::<E>()
                        .unwrap_or_else(|_| unreachable!("listener payload type matches its registry key"));
                    listener.call(Event(event)).await
                })
            }));
        self
    }

    /// Append this crate's `#[listener]` functions in fully qualified Rust-path order.
    ///
    /// Applications discover the `app` crate automatically, after providers register
    /// listeners and before `with_events` hooks. Pass `env!("CARGO_CRATE_NAME")` from
    /// a package provider or an application with a custom library name to opt in.
    /// Only compiled modules in that crate are included, once per dispatcher.
    ///
    /// ```
    /// laravel::Application::configure().with_events(|events, _| {
    ///     events.discover(env!("CARGO_CRATE_NAME"));
    /// });
    /// ```
    pub fn discover(&mut self, crate_name: &str) -> &mut Self {
        if self.discovered.insert(crate_name.to_owned()) {
            let mut listeners: Vec<_> = inventory::iter::<__Registration>
                .into_iter()
                .filter(|listener| listener.crate_name == crate_name)
                .collect();
            listeners.sort_unstable_by_key(|listener| (listener.name)());
            for listener in listeners {
                (listener.register)(self);
            }
        }
        self
    }

    async fn run<E: Send + Sync + 'static>(&self, event: E) -> Result<()> {
        match self.fakes.intercept(event) {
            Ok(()) => Ok(()),
            Err(event) => self.run_listeners(event).await,
        }
    }

    async fn run_listeners<E: Send + Sync + 'static>(&self, event: E) -> Result<()> {
        if let Some(listeners) = self.listeners.get(&TypeId::of::<E>()) {
            let event: Payload = Arc::new(event);
            for listener in listeners {
                listener(Arc::clone(&event)).await?;
            }
        }
        Ok(())
    }
}

impl fmt::Debug for Dispatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dispatcher")
            .field("event_types", &self.listeners.len())
            .field("discovered", &self.discovered)
            .finish_non_exhaustive()
    }
}

/// Await every listener for this exact event type, in registration order.
///
/// With no listeners, succeeds. The first error stops dispatch and returns to
/// the caller; earlier side effects are not undone. Cancellation drops the
/// current listener future and skips remaining listeners. Nothing is spawned.
///
/// # Errors
///
/// Returns an injection failure or the first listener's error.
///
/// # Panics
///
/// Panics outside a request, command or [`Application::scope`](crate::Application::scope),
/// naming this helper, or if the application's dispatcher was removed.
///
/// ```no_run
/// async fn place_order() -> laravel::Result<()> {
///     struct OrderPlaced { id: u64 }
///     laravel::event::dispatch(OrderPlaced { id: 42 }).await?;
///     Ok(())
/// }
/// ```
#[track_caller]
pub fn dispatch<E: Send + Sync + 'static>(event: E) -> impl Future<Output = Result<()>> + Send {
    // Resolve on first poll so `app.scope(event::dispatch(...))` works...
    let caller = std::panic::Location::caller();
    async move {
        let context = Context::current().unwrap_or_else(|| {
            panic!(
                "`laravel::event::dispatch()` can only be used inside the application: while it handles a request, \
             or in `Application::scope` (called at {caller})"
            )
        });
        let dispatcher = context
            .services()
            .and_then(container::inject::<Dispatcher>)
            .unwrap_or_else(|| panic!("{} (called at {caller})", container::missing::<Dispatcher>()));
        #[cfg(feature = "database")]
        if dispatcher.after_commit.contains(&TypeId::of::<E>()) {
            return crate::db::after_commit(move || async move { dispatcher.run(event).await }).await;
        }
        dispatcher.run(event).await
    }
}

/// Dispatch in a background task without waiting for listener completion.
///
/// Keeps the caller's context and tracing span. Listener errors and panics are
/// reported through the exception handler. Work is allowed to finish during
/// server shutdown, then cancelled at its deadline. This is in-process work,
/// without durability, retries or guarantees after a process exits.
///
/// # Errors
///
/// Fails if shutdown has begun or there is no Tokio runtime to run the work.
///
/// # Panics
///
/// Panics outside a request, command or [`Application::scope`](crate::Application::scope).
///
/// ```no_run
/// async fn place_order() -> laravel::Result<()> {
///     struct OrderPlaced { id: u64 }
///     laravel::event::dispatch_background(OrderPlaced { id: 42 })?;
///     Ok(())
/// }
/// ```
#[track_caller]
pub fn dispatch_background<E: Send + Sync + 'static>(event: E) -> Result<()> {
    let context = Context::expect("laravel::event::dispatch_background()");
    let runtime = tokio::runtime::Handle::try_current().map_err(|error| {
        crate::Error::msg(
            500,
            format!("Background event dispatch requires a Tokio runtime: {error}"),
        )
    })?;
    let work = context.background().ok_or_else(|| {
        crate::Error::msg(
            503,
            "Background event dispatch cannot start while the application is shutting down",
        )
    })?;
    let dispatcher = context
        .services()
        .and_then(container::inject::<Dispatcher>)
        .unwrap_or_else(|| panic!("{}", container::missing::<Dispatcher>()));
    #[cfg(feature = "database")]
    if dispatcher.after_commit.contains(&TypeId::of::<E>()) && crate::db::callbacks::current().is_some() {
        let callback = crate::db::callbacks::defer(crate::db::callbacks::current(), move || async move {
            dispatch_background(event)
        })?;
        if let Some(callback) = callback {
            crate::task::run_background(context, &runtime, work, callback());
        }
        return Ok(());
    }
    let event = match dispatcher.fakes.intercept(event) {
        Ok(()) => return Ok(()),
        Err(event) => event,
    };
    crate::task::run_background(
        context,
        &runtime,
        work,
        async move { dispatcher.run_listeners(event).await },
    );
    Ok(())
}

/// An async function or closure accepting an event and injected services.
///
/// Implemented automatically for supported signatures. `Args` lets Rust infer
/// the argument types; applications register listeners through [`Dispatcher::listen`].
pub trait Listener<E, Args>: Send + Sync + 'static {
    /// Invoke this listener, resolving its service arguments in the current context.
    fn call(&self, event: Event<E>) -> impl Future<Output = Result<()>> + Send;
}

/// The return types supported by listeners: `()` and `laravel::Result<()>`.
pub trait ListenerResult: sealed::Result {
    /// Normalize the listener's result.
    #[doc(hidden)]
    fn into_result(self) -> Result<()>;
}
impl ListenerResult for () {
    fn into_result(self) -> Result<()> {
        Ok(())
    }
}
impl ListenerResult for Result<()> {
    fn into_result(self) -> Result<()> {
        self
    }
}

#[doc(hidden)]
pub trait __Dependency: sealed::Dependency + Sized + Send + 'static {
    fn resolve(listener: &str) -> Result<Self>;
}
impl<T: ?Sized + Send + Sync + 'static> __Dependency for Inject<T> {
    fn resolve(listener: &str) -> Result<Self> {
        Context::expect("event listener injection")
            .services()
            .and_then(container::inject)
            .ok_or_else(|| {
                container::boot_error(format!(
                    "Injecting event listener `{listener}` failed: {}",
                    container::missing::<T>()
                ))
            })
    }
}
mod sealed {
    pub trait Result {}
    impl Result for () {}
    impl Result for crate::Result<()> {}
    pub trait Dependency {}
    impl<T: ?Sized + Send + Sync + 'static> Dependency for crate::container::Inject<T> {}
}
macro_rules! listener {
    ($($arg:ident),*) => {
        impl<E, H, F, R, $($arg,)*> Listener<E, ($($arg,)*)> for H
        where E: Send + Sync + 'static,
              H: Fn(Event<E>, $($arg),*) -> F + Send + Sync + 'static,
              F: Future<Output = R> + Send,
              R: ListenerResult,
              $($arg: __Dependency,)*
        {
            async fn call(&self, event: Event<E>) -> Result<()> {
                self(event, $($arg::resolve(type_name::<H>())?),*).await.into_result()
            }
        }
    }
}
listener!();
listener!(A1);
listener!(A1, A2);
listener!(A1, A2, A3);
listener!(A1, A2, A3, A4);
listener!(A1, A2, A3, A4, A5);
listener!(A1, A2, A3, A4, A5, A6);
listener!(A1, A2, A3, A4, A5, A6, A7);
listener!(A1, A2, A3, A4, A5, A6, A7, A8);
listener!(A1, A2, A3, A4, A5, A6, A7, A8, A9);
listener!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10);
listener!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11);
listener!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12);
listener!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13);
listener!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14);
listener!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14, A15);

#[doc(hidden)]
pub use inventory as __inventory;

#[doc(hidden)]
pub struct __Registration {
    pub crate_name: &'static str,
    pub name: fn() -> &'static str,
    pub register: fn(&mut Dispatcher),
}
inventory::collect!(__Registration);

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::sync::Notify;

    struct DependencyEvent;
    struct Counter {
        calls: AtomicUsize,
    }
    async fn dependency_listener(_: Event<DependencyEvent>, counter: Inject<Counter>) {
        counter.calls.fetch_add(1, Ordering::SeqCst);
    }
    inventory::submit! {
        __Registration {
            crate_name: "example_package",
            name: || "example_package::dependency_listener",
            register: |events| { events.listen(dependency_listener); },
        }
    }

    struct ApplicationEvent;
    #[derive(Default)]
    struct Registrations(std::sync::Mutex<Vec<&'static str>>);

    async fn application_listener(_: Event<ApplicationEvent>, registrations: Inject<Registrations>) {
        registrations.0.lock().unwrap().push("discovered app");
    }
    inventory::submit! {
        __Registration {
            crate_name: "app",
            name: || "app::application_listener",
            register: |events| { events.listen(application_listener); },
        }
    }

    #[tokio::test]
    async fn app_discovery_runs_between_providers_and_builder_hooks_once_per_application() {
        struct PackageProvider;
        impl crate::foundation::ServiceProvider for PackageProvider {
            fn register(&self, app: &mut crate::container::Registrar) {
                app.events().listen(
                    |_: Event<ApplicationEvent>, registrations: Inject<Registrations>| async move {
                        registrations.0.lock().unwrap().push("provider");
                    },
                );
            }
        }
        for _ in 0..2 {
            let app = crate::Application::configure()
                .with_env(crate::config::Env::default())
                .with_services(|services| {
                    services.instance(Registrations::default());
                })
                .with_providers(|providers| {
                    providers.add(PackageProvider);
                })
                .with_events(|events, _| {
                    events.listen(
                        |_: Event<ApplicationEvent>, registrations: Inject<Registrations>| async move {
                            registrations.0.lock().unwrap().push("builder hook");
                        },
                    );
                    events.discover("app").discover("app");
                })
                .create();
            app.scope(dispatch(ApplicationEvent)).await.unwrap();
            assert_eq!(
                *app.resolve::<Registrations>().await.0.lock().unwrap(),
                ["provider", "discovered app", "builder hook"]
            );
        }
    }

    #[tokio::test]
    async fn dependency_records_only_activate_when_their_provider_discovers_them() {
        struct PackageProvider;
        impl crate::foundation::ServiceProvider for PackageProvider {
            fn register(&self, app: &mut crate::container::Registrar) {
                app.events().discover("example_package");
            }
        }
        for enabled in [false, true] {
            let app = crate::Application::configure()
                .with_env(crate::config::Env::default())
                .with_services(|services| {
                    services.instance(Counter {
                        calls: AtomicUsize::new(0),
                    });
                })
                .with_providers(|providers| {
                    if enabled {
                        providers.add(PackageProvider);
                    }
                })
                .create();
            app.scope(dispatch(DependencyEvent)).await.unwrap();
            assert_eq!(
                app.resolve::<Counter>().await.calls.load(Ordering::SeqCst),
                usize::from(enabled)
            );
        }
    }

    #[tokio::test]
    async fn shutdown_allows_admitted_events_to_finish_and_rejects_new_work() {
        let finished = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let app = crate::Application::configure()
            .with_env(crate::config::Env::default())
            .with_events({
                let finished = Arc::clone(&finished);
                let release = Arc::clone(&release);
                move |events, _| {
                    events.listen(move |_: Event<()>| {
                        let finished = Arc::clone(&finished);
                        let release = Arc::clone(&release);
                        async move {
                            release.notified().await;
                            finished.notify_one();
                        }
                    });
                }
            })
            .create();
        app.scope(async {
            dispatch_background(()).unwrap();
        })
        .await;
        app.begin_shutdown();
        let error = app.scope(async { dispatch_background(()) }).await.unwrap_err();
        assert!(error.to_string().contains("shutting down"));
        release.notify_one();
        tokio::time::timeout(Duration::from_secs(5), finished.notified())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn shutdown_deadline_cancels_background_work_and_releases_its_event() {
        struct Payload(Arc<AtomicUsize>, Arc<Notify>);
        impl Drop for Payload {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
                self.1.notify_one();
            }
        }
        let entered = Arc::new(Notify::new());
        let dropped = Arc::new(Notify::new());
        let count = Arc::new(AtomicUsize::new(0));
        let app = crate::Application::configure()
            .with_env(crate::config::Env::default())
            .with_events({
                let entered = Arc::clone(&entered);
                move |events, _| {
                    events.listen(move |event: Event<Payload>| {
                        let entered = Arc::clone(&entered);
                        async move {
                            entered.notify_one();
                            std::future::pending::<()>().await;
                            drop(event);
                        }
                    });
                }
            })
            .create();
        app.scope(async {
            dispatch_background(Payload(Arc::clone(&count), Arc::clone(&dropped))).unwrap();
        })
        .await;
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .unwrap();
        app.begin_shutdown();
        assert_eq!(count.load(Ordering::SeqCst), 0);
        app.cut_off_requests();
        tokio::time::timeout(Duration::from_secs(5), dropped.notified())
            .await
            .unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn background_fakes_record_only_after_runtime_and_shutdown_admission_succeed() {
        let app = crate::Application::configure()
            .with_env(crate::config::Env::default())
            .create();
        app.scope(async {
            let context = Context::current().unwrap();
            std::thread::spawn(move || {
                context
                    .scope(async {
                        let events = fake();
                        let error = dispatch_background(()).unwrap_err();
                        assert!(error.to_string().contains("Tokio runtime"));
                        events.assert_nothing_dispatched();
                    })
                    .now_or_never()
                    .unwrap();
            })
            .join()
            .unwrap();

            let events = fake();
            app.begin_shutdown();
            let error = dispatch_background(()).unwrap_err();
            assert!(error.to_string().contains("shutting down"));
            events.assert_nothing_dispatched();
        })
        .await;
    }
}
