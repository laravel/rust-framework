//! Events: typed values that listeners react to, with injected services.
//!
//! When a customer places an order, the order code can dispatch one event, and listeners send the
//! receipt and write the audit log without the order code knowing about either. This module
//! provides the [`Event`](derive@Event) derive, the [`#[listener]`](macro@listener) attribute, the
//! [`Dispatcher`] that holds listeners, and [`dispatch`] and [`dispatch_background`]. The
//! [events guide](https://github.com/laravel/rust-framework/blob/1.x/docs/events.md) walks
//! through them.
//!
//! Applications discover tagged listeners in the `app` crate automatically. Register other
//! listeners with
//! [`ApplicationBuilder::with_events`](crate::foundation::ApplicationBuilder::with_events).
//! Dispatching awaits listeners in registration order and returns the first failure. Inside a
//! database transaction, listeners wait for it to commit, unless the event is marked
//! [`#[event(at_dispatch)]`](derive@Event) or the listener is registered with
//! [`Dispatcher::listen_at_dispatch`].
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
//!     app.scope(async || OrderPlaced { id: 42 }.dispatch().await).await.unwrap();
//! });
//! ```

mod fake;
mod queued;

pub use fake::{EventFake, fake};
#[doc(hidden)]
pub use queued::__Queued;
pub use queued::{Queued, QueuedListener};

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
use crate::container::{__Injectable, CallbackResult, Inject, Services};
use crate::context::Context;

/// Mark an async function as an event listener.
///
/// Applications discover tagged functions in their `app` library crate automatically. Packages
/// and custom crate names opt in with [`Dispatcher::discover`].
///
/// The first argument is an [`Event<T>`](struct@Event), followed by up to fifteen `Inject<T>`
/// services and [`Section<T>`](struct@crate::config::Section) config sections. The function
/// returns `()` or `laravel::Result<()>`. The attribute rejects generic, unsafe and non-async
/// functions. `#[listener(at_dispatch)]` registers with [`Dispatcher::listen_at_dispatch`].
///
/// ```
/// use laravel::event::{Event, listener};
/// struct OrderPlaced;
/// #[listener]
/// async fn send_receipt(_: Event<OrderPlaced>) {}
/// #[listener(at_dispatch)]
/// async fn reserve_stock(_: Event<OrderPlaced>) {}
/// laravel::Application::configure();
/// ```
///
/// `#[listener(queued)]` makes a [`QueuedListener`]. Dispatching the event pushes a [`Queued`]
/// job holding the event, and a queue worker runs the listener. The event derives
/// [`Queueable`](derive@crate::queue::Queueable), so the queue stores its model fields as their
/// keys. [`Created<M>`](crate::model::Created) and [`Updated<M>`](crate::model::Updated) are
/// queueable too. [`Deleted<M>`](crate::model::Deleted) isn't, because its row is gone. After the
/// event, a queued listener may take `Inject<T>` services,
/// [`Section<T>`](struct@crate::config::Section) config sections and an
/// [`&Attempt`](crate::queue::Attempt). The attribute turns the function into a unit struct of
/// the same name, which [`Dispatcher::listen`] also accepts. It takes these options, besides
/// `#[job(..)]`'s `name`, `queue`, `tries`, `max_errors`, `backoff`, `timeout`, `retry_for`,
/// `debounce_for`, `max_wait` and `delete_when_missing_models`:
///
/// | Option | Meaning |
/// | --- | --- |
/// | `connection = "redis"` | The connection to push to, instead of the default |
/// | `delay = 10.minutes()` | How long the job waits before a worker may run it |
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// use laravel::queue::Attempt;
///
/// #[derive(laravel::event::Event, laravel::queue::Queueable)]
/// pub struct OrderPlaced { pub order_id: i64 }
///
/// #[listener(queued, queue = "emails", tries = 3, backoff = 1.minutes())]
/// async fn send_receipt(event: Event<OrderPlaced>, attempt: &Attempt) -> laravel::Result<()> {
///     Ok(())
/// }
/// ```
///
/// On the impl of a struct, `#[listener(queued)]` takes an async `handle` function, and
/// optional `failed`, `should_queue`, `middleware` and `debounce_id` functions. None of them take
/// `self`: `handle` and `failed` take the `Event<T>` first, and the others take `&T`.
///
/// ```no_run
/// use laravel::event::{Event, listener};
/// # #[derive(laravel::event::Event, laravel::queue::Queueable)]
/// # pub struct OrderPlaced { pub order_id: i64, pub total: i64 }
///
/// pub struct RewardGiftCard;
///
/// #[listener(queued)]
/// impl RewardGiftCard {
///     fn should_queue(event: &OrderPlaced) -> bool {
///         event.total >= 5000
///     }
///
///     async fn handle(event: Event<OrderPlaced>) -> laravel::Result<()> {
///         Ok(())
///     }
///
///     async fn failed(event: Event<OrderPlaced>, error: &laravel::Error) {}
/// }
/// ```
///
/// ```compile_fail
/// #[laravel::event::listener]
/// fn invalid() {}
/// ```
///
/// ```compile_fail
/// struct NotSerializable;
/// #[laravel::event::listener(queued)]
/// async fn invalid(_: laravel::event::Event<NotSerializable>) {}
/// ```
///
/// ```compile_fail
/// #[laravel::event::listener]
/// async fn invalid(_: laravel::event::Event<String>) -> bool { false }
/// ```
pub use laravel_rust_macros::listener;

/// Give an event type `dispatch` and `dispatch_background` methods.
///
/// `OrderPlaced { .. }.dispatch().await?` calls [`dispatch`], and `.dispatch_background()?`
/// calls [`dispatch_background`]. Those functions dispatch any `Send + Sync + 'static` type, so
/// the derive only adds the methods.
///
/// `#[event(at_dispatch)]` runs every listener of the event when it's dispatched, inside any
/// active database transaction, as [`Dispatcher::listen_at_dispatch`] does for one listener.
/// Generic event types can't take it.
///
/// ```no_run
/// use laravel::event::Event;
///
/// #[derive(Event)]
/// #[event(at_dispatch)]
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
/// #[event(at_dispatch)]
/// struct Invalid<T>(T);
/// ```
pub use laravel_rust_macros::Event;

/// A read-only handle to an event shared by every listener of one dispatch.
///
/// `Event<T>` dereferences to `T`. Cloning copies the handle, without cloning the event.
/// Events need only `Send + Sync + 'static`, with no derives or framework trait.
///
/// ```
/// use laravel::event::Event;
/// struct OrderPlaced { id: u64 }
/// async fn record(event: Event<OrderPlaced>) { let _id = event.id; }
/// ```
pub struct Event<T>(pub(crate) Arc<T>);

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

/// An event's type, so dispatch compiles once instead of once per event type.
#[derive(Clone, Copy)]
struct Kind {
    id: TypeId,
    name: &'static str,
}

impl Kind {
    fn of<E: 'static>() -> Self {
        Self {
            id: TypeId::of::<E>(),
            name: type_name::<E>(),
        }
    }
}
type Call = Box<dyn Fn(Payload) -> BoxFuture<'static, Result<()>> + Send + Sync>;

struct Registered {
    call: Call,
    #[cfg_attr(
        not(feature = "database"),
        expect(dead_code, reason = "only transactions hold listeners until the commit")
    )]
    at_dispatch: bool,
}

/// The application's event listeners, registered during setup and read-only once it boots.
///
/// Providers register listeners first. The application then discovers tagged listeners in
/// `app`, and runs its `with_events` hooks last. Registering a listener twice runs it twice. The
/// dispatcher ignores repeated discovery of a crate.
#[derive(Default)]
pub struct Dispatcher {
    listeners: HashMap<TypeId, Vec<Registered>>,
    discovered: HashSet<String>,
    fakes: Arc<fake::Fakes>,
}

impl Dispatcher {
    /// Append a listener: an async function or closure whose first argument is the
    /// [`Event<T>`](struct@Event), followed by `Inject<T>` services and `Section<T>` config
    /// sections. It returns `()` or `laravel::Result<()>`. Returns `self` for more
    /// registrations.
    ///
    /// Inside a database transaction, dispatch holds the listener until the outermost transaction
    /// commits, and discards it on rollback.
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

    /// Append a listener that runs when the event is dispatched, inside any active database
    /// transaction. Returns `self` for more registrations.
    ///
    /// `dispatch` runs this listener before it returns, so its writes commit or roll back with
    /// the transaction, and its error fails the dispatch. The event's other listeners still wait
    /// for the commit. Without a transaction, the listener runs like any other.
    ///
    /// ```
    /// use laravel::event::{Dispatcher, Event};
    /// struct OrderPlaced;
    /// async fn reserve_stock(_: Event<OrderPlaced>) {}
    /// Dispatcher::default().listen_at_dispatch(reserve_stock);
    /// ```
    pub fn listen_at_dispatch<E, Args, H>(&mut self, listener: H) -> &mut Self
    where
        E: Send + Sync + 'static,
        H: Listener<E, Args>,
    {
        self.register(listener, true)
    }

    /// Append a queued listener by its type, as `#[listener(queued)]` discovery does, since a
    /// listener struct may have fields its registration can't fill.
    #[doc(hidden)]
    pub fn __listen_queued<L: QueuedListener>(&mut self) -> &mut Self {
        self.listen(queued::push::<L>)
    }

    fn register<E, Args, H>(&mut self, listener: H, at_dispatch: bool) -> &mut Self
    where
        E: Send + Sync + 'static,
        H: Listener<E, Args>,
    {
        let listener = Arc::new(listener);
        let call: Call = Box::new(move |event| {
            let listener = Arc::clone(&listener);
            Box::pin(async move {
                let event = event
                    .downcast::<E>()
                    .unwrap_or_else(|_| unreachable!("listener payload type matches its registry key"));
                listener.call(Event(event)).await
            })
        });
        self.listeners
            .entry(TypeId::of::<E>())
            .or_default()
            .push(Registered { call, at_dispatch });

        self
    }

    /// Append the `#[listener]` functions of the crate named `crate_name`, sorted by their full
    /// paths. Returns `self` for more registrations.
    ///
    /// Applications discover the `app` crate automatically, after providers register listeners
    /// and before `with_events` hooks. To opt in from a package provider, or from an application
    /// with another library name, pass `env!("CARGO_CRATE_NAME")`. Discovery includes only the
    /// crate's compiled modules, and each dispatcher discovers a crate once.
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

    fn of(services: &Services) -> Inject<Self> {
        Inject::from(
            services
                .built()
                .expect("the application registers its dispatcher as an instance"),
        )
    }

    async fn run(&self, kind: Kind, event: Payload, options: crate::broadcast::Options) -> Result<()> {
        match self.fakes.intercept(kind, event) {
            Ok(()) => Ok(()),
            Err(event) => {
                crate::broadcast::dispatch(kind.id, kind.name, event.as_ref(), options).await?;
                self.run_listeners(kind.id, event, |_| true).await
            }
        }
    }

    async fn run_listeners(&self, id: TypeId, event: Payload, selected: fn(&Registered) -> bool) -> Result<()> {
        let Some(listeners) = self.listeners.get(&id) else {
            return Ok(());
        };
        for listener in listeners.iter().filter(|listener| selected(listener)) {
            (listener.call)(Arc::clone(&event)).await?;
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

/// Dispatch an event: await every listener for this exact event type, in registration order.
///
/// A [`Broadcast`](crate::broadcast::Broadcast) event is broadcast first. With no listeners,
/// dispatch succeeds. The first error stops dispatch and returns to the caller, and dispatch
/// doesn't undo earlier side effects. Cancellation drops the current listener future and skips
/// the remaining listeners. Listeners run in the caller's task and context, so they resolve the
/// same service instances as the caller.
///
/// Inside a database transaction, dispatch runs the listeners registered with
/// [`Dispatcher::listen_at_dispatch`], or every listener of an
/// [`#[event(at_dispatch)]`](derive@Event) event, and returns. It holds the broadcast and the
/// other listeners until the outermost transaction commits, and discards them if it rolls back.
/// Held listeners run in the task that commits. A held listener's failure returns from the
/// transaction as [`AfterCommitError`](crate::db::AfterCommitError), with the data committed.
///
/// # Errors
///
/// Returns a broadcast failure, a failure to resolve a listener's services, or the first
/// listener's error.
///
/// # Panics
///
/// Awaiting panics outside a request, command or
/// [`Application::scope`](crate::Application::scope).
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
    dispatch_with(event, crate::broadcast::Options::default())
}

/// [`dispatch`] as a future whose type doesn't name the event, so the code that awaits it compiles
/// once for every event type.
#[track_caller]
pub(crate) fn dispatch_boxed<E: Send + Sync + 'static>(event: E) -> BoxFuture<'static, Result<()>> {
    let options = crate::broadcast::Options::default();
    Box::pin(dispatch_erased(
        Kind::of::<E>(),
        Arc::new(event),
        options,
        std::panic::Location::caller(),
    ))
}

#[track_caller]
pub(crate) fn dispatch_with<E: Send + Sync + 'static>(
    event: E,
    options: crate::broadcast::Options,
) -> impl Future<Output = Result<()>> + Send {
    dispatch_erased(
        Kind::of::<E>(),
        Arc::new(event),
        options,
        std::panic::Location::caller(),
    )
}

// Resolves on first poll so `event::dispatch(...)` created outside a scope works when awaited in one...
async fn dispatch_erased(
    kind: Kind,
    event: Payload,
    options: crate::broadcast::Options,
    caller: &'static std::panic::Location<'static>,
) -> Result<()> {
    let context = Context::expect_for("laravel::event::dispatch()", caller);
    let dispatcher = Dispatcher::of(context.services());

    #[cfg(feature = "database")]
    if crate::db::callbacks::current().is_some() && !runs_at_dispatch(kind.id) {
        return hold(dispatcher, kind, event, options).await;
    }

    dispatcher.run(kind, event, options).await
}

#[cfg(feature = "database")]
async fn hold(
    dispatcher: Inject<Dispatcher>,
    kind: Kind,
    event: Payload,
    options: crate::broadcast::Options,
) -> Result<()> {
    // A fake records the event at the commit, so a rolled-back event isn't recorded...
    if dispatcher.fakes.records(kind.id) {
        return crate::db::after_commit(move || async move { dispatcher.run(kind, event, options).await }).await;
    }

    dispatcher
        .run_listeners(kind.id, Arc::clone(&event), |listener| listener.at_dispatch)
        .await?;
    crate::db::after_commit(move || async move {
        crate::broadcast::dispatch(kind.id, kind.name, event.as_ref(), options).await?;
        dispatcher
            .run_listeners(kind.id, event, |listener| !listener.at_dispatch)
            .await
    })
    .await
}

/// Dispatch an event in a background task, without waiting for its listeners.
///
/// The task broadcasts a [`Broadcast`](crate::broadcast::Broadcast) event, then runs the
/// listeners in order, in the caller's context and tracing span. The exception handler reports
/// their errors and panics. The task runs in this process, with no durability and no retries.
/// Server shutdown and the end of a console command wait for it until their deadline, then
/// cancel it. Nested and test command invocations, and runtimes the application doesn't manage,
/// don't wait for it.
///
/// Inside a database transaction, the task starts when the outermost transaction commits, and a
/// rollback discards the event. Listeners marked `at_dispatch` wait for the commit too, because a
/// background task can't join the transaction.
///
/// # Errors
///
/// Fails when shutdown has begun, or there's no Tokio runtime to run the task.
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

    #[cfg(feature = "database")]
    if let Some(frame) = crate::db::callbacks::current() {
        let context = context.without_database_transaction();
        return crate::db::callbacks::defer_sync(frame, move || {
            spawn(context, dispatcher, event, Context::committed_work)
        });
    }

    spawn(context, dispatcher, event, Context::background)
}

fn spawn<E: Send + Sync + 'static>(
    context: Context,
    dispatcher: Inject<Dispatcher>,
    event: E,
    admission: fn(&Context) -> Option<crate::foundation::Background>,
) -> Result<()> {
    let (runtime, work) = crate::task::admit(&context, admission, "background event dispatch")?;
    let kind = Kind::of::<E>();
    let event: Payload = match dispatcher.fakes.intercept(kind, Arc::new(event)) {
        Ok(()) => return Ok(()),
        Err(event) => event,
    };

    crate::task::run_background(context, &runtime, work, async move {
        crate::broadcast::dispatch(kind.id, kind.name, event.as_ref(), crate::broadcast::Options::default()).await?;
        dispatcher.run_listeners(kind.id, event, |_| true).await
    });

    Ok(())
}

/// An async function or closure that takes an [`Event<E>`](struct@Event) and injected services.
///
/// The framework implements this trait for every supported signature. `Args` lets Rust infer
/// the argument types. Applications register listeners with [`Dispatcher::listen`].
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't an event listener",
    label = "expected an async function taking `Event<T>`, `Inject<T>` services and `Section<T>` config sections",
    note = "a listener takes `Event<T>`, then up to fifteen `Inject<T>` services or `Section<T>` config sections, and returns `()` or `laravel::Result<()>`"
)]
pub trait Listener<E, Args>: Send + Sync + 'static {
    /// Call the listener, resolving its service arguments in the current context.
    ///
    /// # Errors
    ///
    /// Fails when a service can't be resolved, or returns the listener's error.
    fn call(&self, event: Event<E>) -> impl Future<Output = Result<()>> + Send;
}

macro_rules! listener {
    ($($arg:ident),*) => {
        impl<E, H, F, R, $($arg,)*> Listener<E, ($($arg,)*)> for H
        where E: Send + Sync + 'static,
              H: Fn(Event<E>, $($arg),*) -> F + Send + Sync + 'static,
              F: Future<Output = R> + Send,
              R: CallbackResult,
              $($arg: __Injectable,)*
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
#[derive(Debug)]
pub struct __AtDispatch {
    pub type_id: fn() -> TypeId,
}
inventory::collect!(__AtDispatch);

#[cfg(feature = "database")]
fn runs_at_dispatch(id: TypeId) -> bool {
    static EVENTS: std::sync::LazyLock<HashSet<TypeId>> = std::sync::LazyLock::new(|| {
        inventory::iter::<__AtDispatch>
            .into_iter()
            .map(|event| (event.type_id)())
            .collect()
    });

    EVENTS.contains(&id)
}

#[doc(hidden)]
#[derive(Debug)]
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
            app.scope(async || dispatch(ApplicationEvent).await).await.unwrap();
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
            app.scope(async || dispatch(DependencyEvent).await).await.unwrap();
            assert_eq!(
                app.resolve::<Counter>().await.calls.load(Ordering::SeqCst),
                usize::from(enabled)
            );
        }
    }

    #[tokio::test]
    async fn the_applications_other_crates_are_discovered_without_a_provider() {
        let app = crate::Application::configure()
            .replace_env(crate::config::Env::default())
            .with_crates(crate::foundation::Crates::__new(vec!["example_package"]))
            .with_services(|services| {
                services.instance(Counter {
                    calls: AtomicUsize::new(0),
                });
            })
            .create();

        app.scope(async || dispatch(DependencyEvent).await).await.unwrap();

        assert_eq!(app.resolve::<Counter>().await.calls.load(Ordering::SeqCst), 1);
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
        app.scope(async || {
            dispatch_background(()).unwrap();
        })
        .await;
        app.begin_shutdown();
        let error = app.scope(async || dispatch_background(())).await.unwrap_err();
        assert!(error.to_string().contains("shutting down"));
        release.notify_one();
        tokio::time::timeout(Duration::from_secs(5), finished.notified())
            .await
            .unwrap();
    }

    #[cfg(feature = "database-sqlite")]
    #[tokio::test]
    async fn background_events_run_when_their_transaction_commits_during_shutdown() {
        struct Committed;

        let ran = Arc::new(Notify::new());
        let app = crate::Application::configure()
            .replace_env(crate::config::Env::default())
            .with_config(|config, _| {
                let mut connection = crate::config::database::ConnectionConfig::new("sqlite::memory:");
                connection.max_connections = 1;
                config.database.default = "primary".into();
                config.database.connections.insert("primary".into(), connection);
            })
            .with_events({
                let ran = Arc::clone(&ran);
                move |events, _| {
                    events.listen(move |_: Event<Committed>| {
                        let ran = Arc::clone(&ran);
                        async move { ran.notify_one() }
                    });
                }
            })
            .create();
        app.scope(async || {
            crate::db::default_connection_for::<crate::db::sqlx::Sqlite>()?
                .transaction(async |tx| {
                    tx.query("SELECT 1").statement().await?;
                    dispatch_background(Committed)?;
                    app.begin_shutdown();
                    Ok(())
                })
                .await
        })
        .await
        .expect("the commit succeeds while shutdown waits for requests in progress");
        tokio::time::timeout(Duration::from_secs(5), ran.notified())
            .await
            .expect("the committed event's listener runs");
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
        app.scope(async || {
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
        app.scope(async || {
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
