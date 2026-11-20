//! The context of the work at hand: a request, a console command, a job, or
//! work run with [`Application::scope`](crate::Application::scope).
//!
//! Helpers such as [`config`](crate::config()), [`resolve`](crate::resolve) and
//! [`url::route`](crate::url::route) need the application, and you don't want to
//! pass it through every function. They read the current [`Context`] instead,
//! which the framework sets up for each request and command it runs.
//!
//! - Most helpers need only the application, so they work in any context.
//! - [`cookie`](crate::cookie)'s functions and the referer that
//!   [`Redirect::back`](crate::http::Redirect::back) uses belong to a request.
//! - [`once`](crate::once()) and [`once_for`] memoize a value
//!   for as long as the context lasts.
//! - [`add`] and its siblings attach values to the context. Every log line
//!   written in the context carries the values you [`add`].
//!
//! A task spawned with `tokio::spawn` has no context, so helpers in it panic.
//! Spawn it with [`task::spawn`](crate::task::spawn), or wrap its future in
//! [`Context::scope`].
//!
//! See the [context guide](https://github.com/laravel/rust-framework/blob/1.x/docs/context.md).

mod body;
mod locals;
mod once;
mod values;

use std::fmt;
use std::panic::Location;
use std::sync::{Arc, Mutex, PoisonError};

pub(crate) use self::body::InContext;
use self::locals::Locals;
use self::once::Memos;
pub use self::once::{once, once_for};
pub(crate) use self::values::Values;
pub use self::values::{add, add_hidden, all, forget, forget_hidden, get, get_hidden, has};
use crate::clock::Clock;
use crate::config::Config;
use crate::container::{BuildScope, Services};
use crate::crypt::{Encrypter, KeyError};
use crate::error::Result;
use crate::exceptions::report::{RecordReports, Reporter};
use crate::foundation::shutdown::{Background, Shutdown};
use crate::type_map::TypeMap;

tokio::task_local! {
    static CURRENT: Context;
}

/// The context of one unit of work: a request, a console command, a job, or
/// work run with [`Application::scope`](crate::Application::scope).
///
/// Helpers find the context of the task they run in, so you rarely touch a
/// `Context` yourself. Get it with [`Context::current`] to carry it into a task
/// spawned with `tokio::spawn`, using [`Context::scope`]. Clones share one
/// context, including its memoized values and the values you
/// [`add`].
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
pub(crate) struct App {
    pub(crate) config: Arc<Config>,
    pub(crate) encrypter: Result<Encrypter, KeyError>,
    pub(crate) services: Services,
    pub(crate) reporter: Arc<Reporter>,
    pub(crate) shutdown: Shutdown,
    pub(crate) clock: Clock,
    pub(crate) lottery_draws: crate::lottery::Draws,
    /// What the rest of the framework builds for the application, one value per type, such as its
    /// route table and its views. [`Context::part`] reads them.
    pub(crate) parts: TypeMap,
}

pub(crate) struct RequestState {
    origin: String,
    /// The request's path, without its query or a trailing slash.
    path: String,
    /// The request's query, still percent-encoded and without its `?`.
    query: String,
    referer: Option<String>,
    broadcast_socket: Option<String>,
    /// Whether the request has the `X-Inertia` header.
    inertia_visit: bool,
    input: Mutex<Option<Arc<serde_json::Map<String, serde_json::Value>>>>,
    reports: Option<RecordReports>,
    locals: Locals,
}

impl RequestState {
    /// The state of a request, once the kernel has trimmed its path's trailing slash.
    pub(crate) fn new(request: &axum::extract::Request, origin: String) -> Self {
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
            inertia_visit: headers.contains_key("x-inertia"),
            input: Mutex::default(),
            reports: request.extensions().get::<RecordReports>().cloned(),
            locals: Locals::default(),
        }
    }
}

impl Context {
    pub(crate) fn new(app: Arc<App>, request: Option<RequestState>) -> Self {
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

    /// A new context for the same application, in this context's database transaction, so a job
    /// run now with `dispatch_sync` sees its caller's rows.
    pub(crate) fn fresh(&self) -> Self {
        Self {
            #[cfg(feature = "database")]
            transaction: self.transaction.clone(),
            ..Self::new(Arc::clone(&self.state.app), None)
        }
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

    #[track_caller]
    pub(crate) fn expect(helper: &str) -> Self {
        // Avoid `unwrap_or_else` so panics report the caller's location...
        let Some(context) = Self::current() else {
            Self::missing(helper, None)
        };

        context
    }

    pub(crate) fn expect_for(helper: &str, caller: &'static Location<'static>) -> Self {
        Self::current().unwrap_or_else(|| Self::missing(helper, Some(caller)))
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
    /// [`laravel::task::spawn`](crate::task::spawn) does this for you, and also carries the
    /// tracing span. To use `tokio::spawn` directly, wrap the task's future. The task shares the
    /// context, so `once` still computes each value once. The context doesn't carry the tracing
    /// span, so instrument the future yourself:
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

    pub(crate) fn sync_scope<R>(self, function: impl FnOnce() -> R) -> R {
        #[cfg(feature = "database")]
        return crate::db::defaults::sync_scope(self.database_defaults.clone(), || {
            crate::db::callbacks::sync_restore(self.transaction.clone(), || CURRENT.sync_scope(self, function))
        });
        #[cfg(not(feature = "database"))]
        CURRENT.sync_scope(self, function)
    }

    pub(crate) fn report(&self, error: crate::Error) {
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

    /// Report an error the console has already shown, so console log channels skip it.
    pub(crate) fn report_rendered(&self, error: &crate::Error) {
        self.state.app.reporter.report_for_console(error);
    }

    /// What the framework built for the application under the type `T`, such as its route table.
    ///
    /// # Panics
    ///
    /// Panics when the application wasn't built with a `T`, which is a bug in the framework.
    pub(crate) fn part<T: Send + Sync + 'static>(&self) -> &T {
        self.state.app.part()
    }

    /// The application's `T`, shared, for a value that outlives the borrow of the context.
    pub(crate) fn shared_part<T: Send + Sync + 'static>(&self) -> Arc<T> {
        self.state.app.parts.shared().unwrap_or_else(|| App::missing::<T>())
    }

    /// The context's own `T`, created the first time it's asked for. The cache keeps its memoized
    /// values here, for example.
    pub(crate) fn local<T: Default + Send + Sync + 'static>(&self) -> Arc<T> {
        self.state.locals.get()
    }

    /// The request's own `T`, created the first time it's asked for, or `None` outside a request.
    /// The session keeps the request's session here, for example.
    pub(crate) fn request_local<T: Default + Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        Some(self.state.request.as_ref()?.locals.get())
    }

    pub(crate) fn background(&self) -> Option<Background> {
        self.state.app.shutdown.background()
    }

    #[cfg(feature = "database")]
    pub(crate) fn committed_work(&self) -> Option<Background> {
        self.state.app.shutdown.committed()
    }

    pub(crate) fn shutdown(&self) -> impl Future<Output = ()> + Send + 'static {
        self.state.app.shutdown.begun()
    }

    pub(crate) fn cutting_off(&self) -> impl Future<Output = ()> + Send + 'static {
        self.state.app.shutdown.cutting_off()
    }

    /// Returns whether this context belongs to an HTTP request, rather than to a command, a job, or
    /// [`Application::scope`](crate::Application::scope).
    #[must_use]
    pub fn is_request(&self) -> bool {
        self.state.request.is_some()
    }

    pub(crate) fn clock(&self) -> &Clock {
        &self.state.app.clock
    }

    pub(crate) fn lottery_draws(&self) -> &crate::lottery::Draws {
        &self.state.app.lottery_draws
    }

    pub(crate) fn broadcast_socket(&self) -> Option<&str> {
        self.state.request.as_ref()?.broadcast_socket.as_deref()
    }

    /// Whether the current request is an Inertia visit, which fetches responses in the background.
    pub(crate) fn is_inertia_visit(&self) -> bool {
        self.state.request.as_ref().is_some_and(|request| request.inertia_visit)
    }

    pub(crate) fn config(&self) -> &Arc<Config> {
        &self.state.app.config
    }

    pub(crate) fn form_input(&self) -> Option<Arc<serde_json::Map<String, serde_json::Value>>> {
        self.state
            .request
            .as_ref()?
            .input
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn set_form_input(&self, input: serde_json::Map<String, serde_json::Value>) {
        if let Some(request) = &self.state.request {
            *request.input.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(input));
        }
    }

    pub(crate) fn origin(&self) -> &str {
        self.state
            .request
            .as_ref()
            .map_or(&self.state.app.config.app.url, |request| &request.origin)
    }

    /// The current page's URL without its query, and its query, or `None` outside a request.
    /// The request's origin, its path, and its query, still percent-encoded and without its `?`.
    pub(crate) fn request_url(&self) -> Option<(&str, &str, &str)> {
        let request = self.state.request.as_ref()?;

        Some((&request.origin, &request.path, &request.query))
    }

    /// Change the request's head layers, returning whether this is a request's context.
    /// A copy of the request's head layers, to resolve outside the lock.
    pub(crate) fn referer(&self) -> Option<&str> {
        self.state.request.as_ref()?.referer.as_deref()
    }

    pub(crate) fn encrypter(&self) -> Result<&Encrypter> {
        Ok(self.state.app.encrypter.as_ref().map_err(Clone::clone)?)
    }

    pub(crate) fn services(&self) -> &Services {
        &self.state.app.services
    }

    pub(crate) fn memos(&self) -> &Memos {
        &self.state.memos
    }

    #[cfg(feature = "database")]
    pub(crate) fn database_routing(&self, id: u64) -> Arc<crate::db::routing::RoutingState> {
        self.state.database_routing.get(id)
    }

    #[cfg(feature = "database")]
    pub(crate) fn without_database_transaction(mut self) -> Self {
        self.transaction = None;
        self
    }
}

impl App {
    pub(crate) fn part<T: Send + Sync + 'static>(&self) -> &T {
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
            shutdown: Shutdown::new(),
            clock: Clock::default(),
            lottery_draws: crate::lottery::Draws::default(),
            parts: TypeMap::default(),
            config,
        })
    }
}

impl fmt::Debug for Context {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Context")
            .field("origin", &self.origin())
            .field("referer", &self.referer())
            .finish_non_exhaustive()
    }
}
