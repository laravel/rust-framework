//! `laravel::context`, which the `laravel-rust` package documents.

mod body;
mod locals;
mod once;
mod values;

use std::fmt;
use std::panic::Location;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Map, Value};

#[doc(hidden)]
pub use self::body::InContext;
use self::locals::Locals;
use self::once::Memos;
pub use self::once::{once, once_for};
#[doc(hidden)]
pub use self::values::Values;
pub use self::values::{add, add_hidden, all, forget, forget_hidden, get, get_hidden, has};
use crate::clock::Clock;
use crate::config::Config;
use crate::container::{BuildScope, Services};
use crate::crypt::{Encrypter, KeyError};
use crate::error::Result;
use crate::errors::report::{RecordReports, Reporter};
use crate::foundation::shutdown::{Background, Shutdown};
use crate::type_map::TypeMap;

tokio::task_local! {
    static CURRENT: Context;
}

/// The context of one unit of work: a request, a console command, a job, or
/// work run with [`Application::scope`](crate::Application::scope).
///
/// Helpers find the context of the task they run in, so you rarely touch a `Context` yourself.
/// To carry the context into a task spawned with `tokio::spawn`, get it with
/// [`Context::current`] and wrap the task's future with [`Context::scope`].
///
/// Clones share one context, including its memoized values and the values you [`add`].
#[derive(Clone)]
pub struct Context {
    state: Arc<State>,
    building: Option<BuildScope>,
    #[cfg(feature = "database")]
    transaction: Option<crate::db::callbacks::Scope>,
    #[cfg(feature = "database")]
    database_defaults: crate::db::defaults::Defaults,
}

struct State {
    app: Arc<App>,
    memos: Memos,
    #[cfg(feature = "database")]
    database_routing: crate::db::routing::States,
    values: Mutex<Arc<Values>>,
    locals: Locals,
    request: Option<RequestState>,
}

/// The application-wide half of the context, which every request and command of one application shares.
#[derive(Debug)]
pub struct App {
    pub config: Arc<Config>,
    pub encrypter: Result<Encrypter, KeyError>,
    pub services: Services,
    pub reporter: Arc<Reporter>,
    pub shutdown: Shutdown,
    pub clock: Clock,
    pub lottery_draws: crate::lottery::Draws,
    /// The kind of process that runs the application, once a server, worker, or command that runs
    /// ticks starts.
    pub host: std::sync::OnceLock<crate::foundation::Host>,
    /// What the rest of the framework builds for the application, one value per type, such as its
    /// route table and its views. [`Context::part`] reads them.
    pub parts: TypeMap,
}

pub struct RequestState {
    origin: String,
    /// The request's path, without its query or a trailing slash.
    path: String,
    /// The request's query, still percent-encoded and without its `?`.
    query: String,
    referer: Option<String>,
    broadcast_socket: Option<String>,
    cloud_request_id: Option<String>,
    /// Whether the request has the `X-Inertia` header.
    inertia_visit: bool,
    input: Mutex<Option<Arc<serde_json::Map<String, serde_json::Value>>>>,
    reports: Option<RecordReports>,
    locals: Locals,
}

impl std::fmt::Debug for RequestState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("RequestState").finish_non_exhaustive()
    }
}

impl RequestState {
    /// The state of a request, once the kernel has trimmed its path's trailing slash.
    pub fn new<B>(request: &http::Request<B>, origin: String) -> Self {
        let headers = request.headers();

        Self {
            origin,
            path: request.uri().path().to_owned(),
            query: request.uri().query().unwrap_or_default().to_owned(),
            referer: headers
                .get(http::header::REFERER)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned),
            broadcast_socket: headers
                .get("x-socket-id")
                .map(|value| value.to_str().unwrap_or_default().to_owned()),
            cloud_request_id: headers
                .get("cloud-request-id")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned),
            inertia_visit: headers.contains_key("x-inertia"),
            input: Mutex::default(),
            reports: request.extensions().get::<RecordReports>().cloned(),
            locals: Locals::default(),
        }
    }

    /// The request's origin, such as `https://example.com`.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// The request's path, without its query or a trailing slash.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The request's query, still percent-encoded and without its `?`.
    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn referer(&self) -> Option<&str> {
        self.referer.as_deref()
    }

    /// The `X-Socket-ID` header, which names the browser's broadcast connection.
    pub fn broadcast_socket(&self) -> Option<&str> {
        self.broadcast_socket.as_deref()
    }

    /// The `Cloud-Request-ID` header, which Laravel Cloud's load balancer sets on each request.
    pub fn cloud_request_id(&self) -> Option<&str> {
        self.cloud_request_id.as_deref()
    }

    /// Whether the request is an Inertia visit, which fetches responses in the background.
    pub const fn is_inertia_visit(&self) -> bool {
        self.inertia_visit
    }

    /// The input the request's form was validated from, which a failed validation flashes.
    pub fn form_input(&self) -> Option<Arc<serde_json::Map<String, serde_json::Value>>> {
        self.input.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn set_form_input(&self, input: Arc<serde_json::Map<String, serde_json::Value>>) {
        *self.input.lock().unwrap_or_else(PoisonError::into_inner) = Some(input);
    }

    /// The request's own `T`, created the first time it's asked for. The session keeps the
    /// request's session here, for example.
    pub fn local<T: Default + Send + Sync + 'static>(&self) -> Arc<T> {
        self.locals.get()
    }
}

impl Context {
    /// The context a factory runs in. A transient belongs to the one resolution that builds it, so
    /// it runs in the resolving context, such as a request. A singleton outlives that context, so
    /// it runs in one of its own.
    pub(crate) fn building(app: Arc<App>, scope: BuildScope) -> Self {
        let resolving = scope
            .is_transient()
            .then(Self::current)
            .flatten()
            .filter(|context| Arc::ptr_eq(&context.state.app, &app));

        Self {
            building: Some(scope),
            ..resolving.unwrap_or_else(|| Self::new(app, None))
        }
    }

    pub(crate) fn build_scope(&self) -> Option<&BuildScope> {
        self.building.as_ref().filter(|scope| scope.active())
    }

    pub(crate) fn without_factory(mut self) -> Self {
        self.building = None;
        self
    }

    /// Returns the context of the current task, or `None` outside the application, such as in a
    /// task spawned with `tokio::spawn`.
    pub fn current() -> Option<Self> {
        let context = CURRENT.try_with(Self::clone).ok();
        #[cfg(feature = "database")]
        let context = context.map(|mut context| {
            context.transaction = crate::db::callbacks::captured();
            context.database_defaults = crate::db::defaults::current();
            context
        });
        context
    }

    #[cold]
    #[track_caller]
    fn missing(helper: &str, caller: Option<&Location>) -> ! {
        let called_at = caller
            .map(|caller| format!(" (called at {caller})"))
            .unwrap_or_default();

        panic!(
            "`{helper}` can only be used inside the application: while it handles a request or runs a command, \
             in `Application::scope`, or in a task spawned with `laravel::task::spawn`{called_at}"
        )
    }

    /// Returns a future that runs `future` in this context, so helpers work inside it.
    ///
    /// [`laravel::task::spawn`](crate::task::spawn) does this for you and also carries the
    /// tracing span. To use `tokio::spawn` directly, wrap the task's future. The task shares the
    /// context, so [`once`](crate::once()) still computes each value once. `scope` doesn't carry
    /// the tracing span, so instrument the future yourself:
    ///
    /// ```no_run
    /// use laravel::context::Context;
    /// use tracing::Instrument;
    ///
    /// # async fn example() {
    /// let context = Context::current().expect("handling a request");
    ///
    /// let task = context.scope(async {
    ///     let url = laravel::url::to("/users");
    ///     // ...
    /// });
    ///
    /// tokio::spawn(task.instrument(tracing::Span::current()));
    /// # }
    /// ```
    pub fn scope<F: Future>(self, future: F) -> impl Future<Output = F::Output> {
        #[cfg(feature = "database")]
        return crate::db::defaults::scope(
            self.database_defaults.clone(),
            crate::db::callbacks::restore(self.transaction.clone(), CURRENT.scope(self, future)),
        );
        #[cfg(not(feature = "database"))]
        CURRENT.scope(self, future)
    }

    /// Returns whether this context belongs to an HTTP request, rather than to a command, a job, or
    /// [`Application::scope`](crate::Application::scope).
    #[must_use]
    pub fn is_request(&self) -> bool {
        self.state.request.is_some()
    }

    /// Returns a fresh context for the same application, detached from any HTTP request, its
    /// [`add`] values, its [`once`](crate::once()) memos, and any open database transaction or
    /// default database connection override.
    ///
    /// Use this when passing a future to an API that spawns its own task, so the task can still
    /// call helpers such as `laravel::resolve` and `laravel::db` without pinning the request's
    /// state or caching `once` values for the life of the task. To spawn a detached task directly,
    /// use [`laravel::task::spawn_detached`](crate::task::spawn_detached) instead. Don't pass
    /// `detached.scope(...)` to [`laravel::task::spawn`](crate::task::spawn), which still captures
    /// the caller's context and tracing span.
    ///
    /// ```no_run
    /// use laravel::context::Context;
    ///
    /// # async fn example() {
    /// let context = Context::current().expect("handling a request").detached();
    ///
    /// tokio::spawn(context.scope(async {
    ///     let _name = &laravel::config().app.name;
    /// }));
    /// # }
    /// ```
    #[must_use]
    pub fn detached(&self) -> Self {
        Self::new(Arc::clone(&self.state.app), None)
    }

    pub(crate) fn app(&self) -> &Arc<App> {
        &self.state.app
    }

    pub(crate) fn clock(&self) -> &Clock {
        &self.state.app.clock
    }

    pub(crate) fn lottery_draws(&self) -> &crate::lottery::Draws {
        &self.state.app.lottery_draws
    }

    pub(crate) fn memos(&self) -> &Memos {
        &self.state.memos
    }
}

/// What Laravel's own crates read from a [`Context`] and do with one.
///
/// The `laravel` crate doesn't export this trait, so an application can't call these methods. It
/// reaches the same things through helpers, such as `laravel::config()` and `laravel::resolve`.
pub trait Internals: Sized {
    /// A context of the application `app`, for the request `request` or outside any request.
    fn new(app: Arc<App>, request: Option<RequestState>) -> Self;

    /// A new context for the same application, in this context's database transaction, so a job
    /// run now with `dispatch_sync` sees its caller's rows.
    #[must_use]
    fn fresh(&self) -> Self;

    /// The context of the current task.
    ///
    /// # Panics
    ///
    /// Panics outside the application, with a message that names `helper`.
    #[track_caller]
    fn expect(helper: &str) -> Self;

    /// The context of the current task, for a helper that `caller` called.
    ///
    /// # Panics
    ///
    /// Panics outside the application, with a message that names `helper` and `caller`.
    fn expect_for(helper: &str, caller: &'static Location<'static>) -> Self;

    /// Runs `function` in this context, so helpers work inside it. This is [`Context::scope`] for
    /// code that isn't a future.
    fn sync_scope<R>(self, function: impl FnOnce() -> R) -> R;

    /// This context outside its database transaction, for work that outlives the code that opened it.
    #[cfg(feature = "database")]
    #[must_use]
    fn without_database_transaction(self) -> Self;

    /// The application's configuration.
    fn config(&self) -> &Arc<Config>;

    /// The application's encrypter.
    ///
    /// # Errors
    ///
    /// Returns an error when the application's key is missing or invalid.
    fn encrypter(&self) -> Result<&Encrypter>;

    /// The application's container.
    fn services(&self) -> &Services;

    /// What the framework built for the application under the type `T`, such as its route table.
    ///
    /// # Panics
    ///
    /// Panics when the application wasn't built with a `T`, which is a bug in the framework.
    fn part<T: Send + Sync + 'static>(&self) -> &T;

    /// Reports `error` to the application's reporter, and records it for the request's test response.
    fn report(&self, error: crate::Error);

    /// Report an error the console has already shown, so console log channels skip it.
    fn report_rendered(&self, error: &crate::Error);

    /// A guard for background work, which shutdown waits for. `None` once shutdown no longer waits.
    fn background(&self) -> Option<Background>;

    /// A guard for work that runs after a database transaction commits, which shutdown waits for.
    #[cfg(feature = "database")]
    fn committed_work(&self) -> Option<Background>;

    /// The kind of process that runs the application, or `None` before a server, worker, or
    /// command that runs ticks starts.
    fn host(&self) -> Option<&crate::foundation::Host>;

    /// Resolves once the application starts shutting down.
    fn shutdown(&self) -> impl Future<Output = ()> + Send + 'static;

    /// Resolves at the shutdown deadline, when handlers and response bodies must stop.
    fn cutting_off(&self) -> impl Future<Output = ()> + Send + 'static;

    /// The state of the request this context belongs to, or `None` outside a request.
    fn request(&self) -> Option<&RequestState>;

    /// The request's origin, such as `https://example.com`, or the configured `app.url` outside a request.
    fn origin(&self) -> &str;

    /// The context's own `T`, created the first time it's asked for. The cache keeps its memoized
    /// values here, for example.
    fn local<T: Default + Send + Sync + 'static>(&self) -> Arc<T>;

    /// The values the context carries, which `laravel::context::add` and its siblings change.
    fn values(&self) -> Arc<Values>;

    /// Replaces the values the context carries, as a queued job does with the values of its dispatcher.
    fn restore_values(&self, logged: Map<String, Value>, hidden: Map<String, Value>);

    /// The context's read and write routing for the database connection `id`.
    #[cfg(feature = "database")]
    fn database_routing(&self, id: u64) -> Arc<crate::db::routing::RoutingState>;
}

impl Internals for Context {
    fn new(app: Arc<App>, request: Option<RequestState>) -> Self {
        Self {
            state: Arc::new(State {
                app,
                memos: Memos::default(),
                #[cfg(feature = "database")]
                database_routing: crate::db::routing::States::default(),
                values: Mutex::default(),
                locals: Locals::default(),
                request,
            }),
            building: None,
            #[cfg(feature = "database")]
            transaction: None,
            #[cfg(feature = "database")]
            database_defaults: crate::db::defaults::Defaults::default(),
        }
    }

    fn fresh(&self) -> Self {
        Self {
            #[cfg(feature = "database")]
            transaction: self.transaction.clone(),
            ..Self::new(Arc::clone(&self.state.app), None)
        }
    }

    #[track_caller]
    fn expect(helper: &str) -> Self {
        // Avoid `unwrap_or_else` so panics report the caller's location...
        let Some(context) = Self::current() else {
            Self::missing(helper, None)
        };

        context
    }

    fn expect_for(helper: &str, caller: &'static Location<'static>) -> Self {
        Self::current().unwrap_or_else(|| Self::missing(helper, Some(caller)))
    }

    fn sync_scope<R>(self, function: impl FnOnce() -> R) -> R {
        #[cfg(feature = "database")]
        return crate::db::defaults::sync_scope(self.database_defaults.clone(), || {
            crate::db::callbacks::sync_restore(self.transaction.clone(), || CURRENT.sync_scope(self, function))
        });
        #[cfg(not(feature = "database"))]
        CURRENT.sync_scope(self, function)
    }

    #[cfg(feature = "database")]
    fn without_database_transaction(mut self) -> Self {
        self.transaction = None;
        self
    }

    fn config(&self) -> &Arc<Config> {
        &self.state.app.config
    }

    fn encrypter(&self) -> Result<&Encrypter> {
        Ok(self.state.app.encrypter.as_ref().map_err(Clone::clone)?)
    }

    fn services(&self) -> &Services {
        &self.state.app.services
    }

    fn part<T: Send + Sync + 'static>(&self) -> &T {
        self.state.app.part()
    }

    fn report(&self, error: crate::Error) {
        let reported = self.state.app.reporter.report(&error);

        if reported
            && let Some(RecordReports(reports)) =
                self.state.request.as_ref().and_then(|request| request.reports.as_ref())
        {
            reports
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(Arc::new(error));
        }
    }

    fn report_rendered(&self, error: &crate::Error) {
        self.state.app.reporter.report_for_console(error);
    }

    fn background(&self) -> Option<Background> {
        self.state.app.shutdown.background()
    }

    #[cfg(feature = "database")]
    fn committed_work(&self) -> Option<Background> {
        self.state.app.shutdown.committed()
    }

    fn host(&self) -> Option<&crate::foundation::Host> {
        self.state.app.host.get()
    }

    fn shutdown(&self) -> impl Future<Output = ()> + Send + 'static {
        self.state.app.shutdown.begun()
    }

    fn cutting_off(&self) -> impl Future<Output = ()> + Send + 'static {
        self.state.app.shutdown.cutting_off()
    }

    fn request(&self) -> Option<&RequestState> {
        self.state.request.as_ref()
    }

    fn origin(&self) -> &str {
        self.state
            .request
            .as_ref()
            .map_or(&self.state.app.config.app.url, |request| &request.origin)
    }

    fn local<T: Default + Send + Sync + 'static>(&self) -> Arc<T> {
        self.state.locals.get()
    }

    fn values(&self) -> Arc<Values> {
        Arc::clone(&self.state.values.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn restore_values(&self, logged: Map<String, Value>, hidden: Map<String, Value>) {
        self.change_values(|values| *values = Values { logged, hidden });
    }

    #[cfg(feature = "database")]
    fn database_routing(&self, id: u64) -> Arc<crate::db::routing::RoutingState> {
        self.state.database_routing.get(id)
    }
}

impl App {
    pub fn part<T: Send + Sync + 'static>(&self) -> &T {
        self.parts.get().unwrap_or_else(|| Self::missing::<T>())
    }

    #[cold]
    fn missing<T>() -> ! {
        panic!(
            "the application was built without its `{}`, which is a bug in Laravel",
            std::any::type_name::<T>()
        )
    }
}

#[cfg(test)]
impl App {
    /// An application with nothing registered, for unit tests of the context.
    pub(crate) fn empty() -> Arc<Self> {
        let config = Arc::new(Config::default());

        Arc::new_cyclic(|shared| Self {
            encrypter: Err(KeyError::Missing),
            services: Services::new(std::sync::Weak::clone(shared), Arc::clone(&config), Vec::new()),
            reporter: Arc::default(),
            shutdown: Shutdown::default(),
            clock: Clock::default(),
            lottery_draws: crate::lottery::Draws::default(),
            host: std::sync::OnceLock::new(),
            parts: TypeMap::default(),
            config,
        })
    }
}

impl fmt::Debug for Context {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Context")
            .field("origin", &self.origin())
            .field("referer", &self.request().and_then(RequestState::referer))
            .finish_non_exhaustive()
    }
}
