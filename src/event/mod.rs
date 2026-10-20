//! Typed events, async listeners and service injection.
//!
//! Tagged listeners in the `app` crate are discovered automatically. Register
//! other listeners with [`ApplicationBuilder::with_events`](crate::foundation::ApplicationBuilder::with_events).
//! Dispatching awaits listeners in registration order and returns the first failure.
//! Events marked [`#[event(after_commit)]`](derive@Event), and listeners registered with
//! [`Dispatcher::listen_after_commit`], wait for the active database transaction to commit.
//!
//! ```
//! use laravel::{Application, event::Event};
//!
//! #[derive(Event)]
//! struct OrderPlaced { id: u64 }
//! async fn record_order(event: Event<OrderPlaced>) { assert_eq!(event.id, 42); }
//!
//! let app = Application::configure()
//!     .replace_env(laravel::config::Env::default())
//!     .with_events(|events, _| { events.listen(record_order); })
//!     .create();
//! laravel::testing::__run(async {
//!     app.scope(OrderPlaced { id: 42 }.dispatch()).await.unwrap();
//! });
//! ```

mod fake;

pub use fake::{EventFake, fake};

use std::any::{Any, TypeId, type_name};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::ops::Deref;
#[cfg(feature = "database")]
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

#[cfg(any(test, feature = "database"))]
use futures_util::FutureExt;
use futures_util::future::BoxFuture;

use crate::Result;
use crate::container::{self, Inject, Services};
use crate::context::{Context, InvocationId};
use crate::time::Timestamp;

/// Mark an async function as an event listener.
///
/// Applications automatically discover tagged functions in their `app` library
/// crate. Packages and custom crate names opt in with [`Dispatcher::discover`].
///
/// The first argument is an [`Event<T>`](Event), followed by up to fifteen
/// `Inject<T>` arguments. Return `()` or `laravel::Result<()>`.
/// Generic, unsafe and non-async functions are not supported.
/// `#[listener(after_commit)]` registers with [`Dispatcher::listen_after_commit`].
///
/// ```
/// use laravel::event::{Event, listener};
/// struct OrderPlaced;
/// #[listener]
/// async fn record_order(_: Event<OrderPlaced>) {}
/// #[listener(after_commit)]
/// async fn send_receipt(_: Event<OrderPlaced>) {}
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

/// Give an event type `dispatch` and `dispatch_background` methods.
///
/// `OrderPlaced { .. }.dispatch().await?` is [`dispatch`], and
/// `.dispatch_background()?` is [`dispatch_background`]. Any `Send + Sync + 'static`
/// type can be dispatched with those functions; the derive adds the methods and
/// marks the type as an event.
///
/// `#[event(after_commit)]` holds every dispatch until the active database
/// transaction commits, and discards it if the transaction rolls back. Without an
/// active transaction, the event dispatches immediately. Generic event types can't
/// wait for commit.
///
/// ```no_run
/// use laravel::event::Event;
///
/// #[derive(Event)]
/// #[event(after_commit)]
/// struct OrderPlaced { id: u64 }
///
/// async fn place_order() -> laravel::Result<()> {
///     OrderPlaced { id: 42 }.dispatch().await?;
///     OrderPlaced { id: 42 }.dispatch_background()?;
///     Ok(())
/// }
/// ```
///
/// ```compile_fail
/// #[derive(laravel::event::Event)]
/// #[event(after_commit)]
/// struct Invalid<T>(T);
/// ```
pub use laravel_omega_macros::Event;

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
pub struct Event<T> {
    envelope: Arc<Envelope<T>>,
}

impl<T> Event<T> {
    /// The timestamp and invocation identity captured before listener execution or deferral.
    ///
    /// ```
    /// use laravel::event::Event;
    /// struct OrderPlaced { id: u64 }
    /// async fn record(event: Event<OrderPlaced>) {
    ///     tracing::info!(
    ///         occurred_at = %event.metadata().occurred_at,
    ///         invocation_id = ?event.metadata().invocation_id,
    ///         order_id = event.id,
    ///         "Order placed",
    ///     );
    /// }
    /// ```
    #[must_use]
    pub fn metadata(&self) -> &Metadata {
        &self.envelope.metadata
    }

    pub(crate) fn capture(event: T, context: &Context) -> Self {
        Self {
            envelope: Arc::new(Envelope {
                event,
                metadata: Metadata {
                    occurred_at: Timestamp::try_from(context.clock().now()).unwrap_or(Timestamp::UNIX_EPOCH),
                    invocation_id: context.invocation_id().cloned(),
                },
            }),
        }
    }
}

/// Dispatch-time information shared by all listeners and fake snapshots of an event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metadata {
    /// When dispatch began, on the application's UTC clock, including test time travel.
    ///
    /// Captured on first poll for awaited dispatch and at the call for background dispatch,
    /// before transaction deferral. This is not the listener's start time or a commit timestamp.
    pub occurred_at: Timestamp,
    /// The originating HTTP request or console invocation's ID.
    ///
    /// HTTP invocations reuse the `X-Request-Id` response header. Console invocations,
    /// including nested commands, generate fresh IDs. Background work retains its originating
    /// ID. Absent in application scopes without an invocation. This is not a distributed trace ID.
    pub invocation_id: Option<InvocationId>,
}

struct Envelope<T> {
    event: T,
    metadata: Metadata,
}

impl<T> Deref for Event<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.envelope.event
    }
}

impl<T> Clone for Event<T> {
    fn clone(&self) -> Self {
        Self {
            envelope: Arc::clone(&self.envelope),
        }
    }
}

impl<T: fmt::Debug> fmt::Debug for Event<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.envelope.event.fmt(f)
    }
}

type Payload = Arc<dyn Any + Send + Sync>;
type Call = Box<dyn Fn(Payload) -> BoxFuture<'static, Result<()>> + Send + Sync>;

#[derive(Clone, Copy)]
enum Failures {
    Propagate,
    #[cfg(feature = "database")]
    Report,
}

impl Failures {
    async fn execute(self, call: impl Future<Output = Result<()>>) -> Result<()> {
        match self {
            Self::Propagate => call.await,
            #[cfg(feature = "database")]
            Self::Report => {
                report_failure(call).await;
                Ok(())
            }
        }
    }
}

struct Registered {
    call: Call,
    #[cfg_attr(not(feature = "database"), allow(dead_code))]
    after_commit: bool,
}

/// Listeners configured during application setup, then shared read-only.
///
/// Providers register first, then tagged listeners in `app` are discovered,
/// followed by the application's `with_events` hooks.
/// Registering a listener twice runs it twice; repeated discovery of a crate is ignored.
#[derive(Default)]
pub struct Dispatcher {
    listeners: HashMap<TypeId, Vec<Registered>>,
    discovered: HashSet<String>,
    fakes: Arc<fake::Fakes>,
}

impl Dispatcher {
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
        self.register(listener, false)
    }

    /// Append a listener that waits for the active database transaction to commit.
    ///
    /// Inside a transaction, dispatch holds this listener until the outermost
    /// transaction commits and discards it on rollback; the event's other listeners
    /// run immediately. Without a transaction, it runs in place like any listener.
    ///
    /// ```
    /// use laravel::event::{Dispatcher, Event};
    /// struct OrderPlaced;
    /// async fn send_receipt(_: Event<OrderPlaced>) {}
    /// Dispatcher::default().listen_after_commit(send_receipt);
    /// ```
    pub fn listen_after_commit<E, Args, H>(&mut self, listener: H) -> &mut Self
    where
        E: Send + Sync + 'static,
        H: Listener<E, Args>,
    {
        self.register(listener, true)
    }

    fn register<E, Args, H>(&mut self, listener: H, after_commit: bool) -> &mut Self
    where
        E: Send + Sync + 'static,
        H: Listener<E, Args>,
    {
        let listener = Arc::new(listener);
        let call: Call = Box::new(move |event| {
            let listener = Arc::clone(&listener);
            Box::pin(async move {
                let event = event
                    .downcast::<Envelope<E>>()
                    .unwrap_or_else(|_| unreachable!("listener payload type matches its registry key"));
                listener.call(Event { envelope: event }).await
            })
        });
        self.listeners
            .entry(TypeId::of::<E>())
            .or_default()
            .push(Registered { call, after_commit });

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

    /// The application's dispatcher, which every application registers.
    fn of(services: &Services) -> Inject<Self> {
        Inject::new(
            services
                .built()
                .expect("the application registers its dispatcher as an instance"),
        )
    }

    /// Whether dispatching `E` would reach a listener or an active fake.
    fn observes<E: 'static>(&self) -> bool {
        self.listeners.contains_key(&TypeId::of::<E>()) || self.fakes.records::<E>()
    }

    /// Whether any listener for `E` waits for the active database transaction.
    #[cfg(feature = "database")]
    fn holds_listeners<E: 'static>(&self) -> bool {
        self.listeners
            .get(&TypeId::of::<E>())
            .is_some_and(|listeners| listeners.iter().any(|listener| listener.after_commit))
    }

    async fn run<E: Send + Sync + 'static>(&self, event: Event<E>, failures: Failures) -> Result<()> {
        match self.fakes.intercept(event) {
            Ok(()) => Ok(()),
            Err(event) => self.run_listeners::<E>(event.envelope, |_| true, failures).await,
        }
    }

    /// Run the selected listeners in order, holding after-commit listeners for the active transaction.
    async fn run_listeners<E: 'static>(
        &self,
        event: Payload,
        selected: fn(&Registered) -> bool,
        failures: Failures,
    ) -> Result<()> {
        let Some(listeners) = self.listeners.get(&TypeId::of::<E>()) else {
            return Ok(());
        };
        for listener in listeners.iter().filter(|listener| selected(listener)) {
            let call = failures.execute((listener.call)(Arc::clone(&event)));
            #[cfg(feature = "database")]
            if listener.after_commit {
                crate::db::after_commit(move || call).await?;
                continue;
            }

            call.await?;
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
/// Inside a database transaction, an [`#[event(after_commit)]`](derive@Event) event
/// is held until commit; listener failures then return [`AfterCommitError`](crate::db::AfterCommitError)
/// from the transaction. With no listeners, succeeds. The first error stops dispatch and returns to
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
/// naming this helper.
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
        let context = Context::expect_for("laravel::event::dispatch()", caller);
        dispatch_captured(Event::capture(event, &context), &context).await
    }
}

pub(crate) async fn dispatch_captured<E: Send + Sync + 'static>(event: Event<E>, context: &Context) -> Result<()> {
    let dispatcher = Dispatcher::of(context.services());

    #[cfg(feature = "database")]
    if waits_for_commit::<E>() {
        return crate::db::after_commit(move || async move { dispatcher.run(event, Failures::Propagate).await }).await;
    }

    dispatcher.run(event, Failures::Propagate).await
}

/// Whether dispatching `E` here would reach a listener or an active fake.
///
/// # Panics
///
/// Panics outside the application, as [`dispatch`] does.
#[track_caller]
pub(crate) fn observed<E: 'static>() -> bool {
    Dispatcher::of(Context::expect("laravel::event::dispatch()").services()).observes::<E>()
}

/// Dispatch an event built only when a listener or fake would receive it, for the framework's
/// frequent events.
///
/// # Panics
///
/// Panics outside the application, as [`dispatch`] does.
pub(crate) async fn dispatch_observed<E: Send + Sync + 'static>(event: impl FnOnce() -> E) -> Result<()> {
    let context = Context::expect("laravel::event::dispatch()");
    let dispatcher = Dispatcher::of(context.services());
    if !dispatcher.observes::<E>() {
        return Ok(());
    }

    dispatcher
        .run(Event::capture(event(), &context), Failures::Propagate)
        .await
}

/// Observe database work without letting immediate or deferred listeners change its result.
#[cfg(feature = "database")]
pub(crate) async fn dispatch_observed_reporting<E: Send + Sync + 'static>(event: impl FnOnce() -> E) {
    let Some(context) = Context::current() else {
        return;
    };
    report_failure(async {
        let dispatcher = Dispatcher::of(context.services());
        if !dispatcher.observes::<E>() {
            return Ok(());
        }
        dispatcher
            .run(Event::capture(event(), &context), Failures::Report)
            .await
    })
    .await;
}

#[cfg(feature = "database")]
async fn report_failure(call: impl Future<Output = Result<()>>) {
    let result = AssertUnwindSafe(call)
        .catch_unwind()
        .await
        .unwrap_or_else(|panic| Err(crate::exceptions::panic::into_error(&*panic)));
    if let Err(error) = result {
        crate::report(error);
    }
}

/// Observe synchronous infrastructure without requiring an application context or blocking its caller.
pub(crate) fn dispatch_observed_background<E: Send + Sync + 'static>(event: impl FnOnce() -> E) {
    let Some(context) = Context::current() else {
        return;
    };
    if !Dispatcher::of(context.services()).observes::<E>() {
        return;
    }

    // Shutdown and runtime absence must not turn a synchronous observation into an operation failure...
    let _ = dispatch_background(event());
}

/// Dispatch in a background task without waiting for listener completion.
///
/// Inside a database transaction, an [`#[event(after_commit)]`](derive@Event) event
/// is scheduled when the transaction commits, and discarded if it rolls back.
/// Keeps the caller's context and tracing span. Listener errors and panics are
/// reported through the exception handler. Work is allowed to finish during
/// server shutdown or after the process's console command, then cancelled at
/// the deadline. This is in-process work,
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
    const HELPER: &str = "laravel::event::dispatch_background()";
    let context = Context::expect(HELPER);
    let dispatcher = Dispatcher::of(context.services());
    let event = Event::capture(event, &context);

    #[cfg(feature = "database")]
    if waits_for_commit::<E>()
        && let Some(frame) = crate::db::callbacks::current()
    {
        let context = context.without_database_transaction();
        return crate::db::callbacks::defer_sync(frame, move || spawn(context, dispatcher, event));
    }

    spawn(context, dispatcher, event)
}

/// Admit and spawn a background dispatch, or record it with the active fake.
fn spawn<E: Send + Sync + 'static>(context: Context, dispatcher: Inject<Dispatcher>, event: Event<E>) -> Result<()> {
    let (runtime, work) = admit(&context)?;
    let event: Payload = match dispatcher.fakes.intercept(event) {
        Ok(()) => return Ok(()),
        Err(event) => event.envelope,
    };

    #[cfg(feature = "database")]
    if let Some(frame) = crate::db::callbacks::current()
        && dispatcher.holds_listeners::<E>()
    {
        let held = {
            let context = context.clone().without_database_transaction();
            let dispatcher = dispatcher.clone();
            let event = Arc::clone(&event);
            move || {
                let (runtime, work) = admit(&context)?;
                crate::task::run_background(context, &runtime, work, async move {
                    dispatcher
                        .run_listeners::<E>(event, |listener| listener.after_commit, Failures::Propagate)
                        .await
                });
                Ok(())
            }
        };
        crate::db::callbacks::defer_sync(frame, held)?;
        crate::task::run_background(context, &runtime, work, async move {
            dispatcher
                .run_listeners::<E>(event, |listener| !listener.after_commit, Failures::Propagate)
                .await
        });
        return Ok(());
    }

    crate::task::run_background(context, &runtime, work, async move {
        dispatcher
            .run_listeners::<E>(event, |_| true, Failures::Propagate)
            .await
    });

    Ok(())
}

/// Check that background work can start now: a Tokio runtime exists and shutdown hasn't begun.
fn admit(context: &Context) -> Result<(tokio::runtime::Handle, crate::foundation::Background)> {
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

    Ok((runtime, work))
}

/// An async function or closure accepting an event and injected services.
///
/// Implemented automatically for supported signatures. `Args` lets Rust infer
/// the argument types; applications register listeners through [`Dispatcher::listen`].
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't an event listener",
    label = "expected an async function taking `Event<T>` and `Inject<T>` services",
    note = "a listener takes `Event<T>`, then up to fifteen `Inject<T>` services, and returns `()` or `laravel::Result<()>`"
)]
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
    fn resolve(listener: &'static str) -> impl Future<Output = Result<Self>> + Send;
}

impl<T: ?Sized + Send + Sync + 'static> __Dependency for Inject<T> {
    fn resolve(listener: &'static str) -> impl Future<Output = Result<Self>> + Send {
        let context = Context::expect("event listener injection");

        async move {
            container::inject_in(&context)
                .await
                .map_err(|error| error.for_boot(format!("Injecting event listener `{listener}` failed")))
        }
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
                self(event, $($arg::resolve(type_name::<H>()).await?),*).await.into_result()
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
pub struct __AfterCommit {
    pub type_id: fn() -> TypeId,
}
inventory::collect!(__AfterCommit);

/// Whether `E` is marked with `#[event(after_commit)]`.
#[cfg(feature = "database")]
fn waits_for_commit<E: 'static>() -> bool {
    static EVENTS: std::sync::LazyLock<HashSet<TypeId>> = std::sync::LazyLock::new(|| {
        inventory::iter::<__AfterCommit>
            .into_iter()
            .map(|event| (event.type_id)())
            .collect()
    });

    EVENTS.contains(&TypeId::of::<E>())
}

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
                .replace_env(crate::config::Env::default())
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
                .replace_env(crate::config::Env::default())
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
            .replace_env(crate::config::Env::default())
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
            .replace_env(crate::config::Env::default())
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
            .replace_env(crate::config::Env::default())
            .create();
        app.scope(async {
            let context = Context::current().unwrap();
            std::thread::spawn(move || {
                context
                    .scope(async {
                        let events = fake();
                        let error = dispatch_background(()).unwrap_err();
                        assert!(error.to_string().contains("Tokio runtime"));
                        let _ = events.assert_nothing_dispatched();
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
            let _ = events.assert_nothing_dispatched();
        })
        .await;
    }
}
