//! The context of the work being done: a request, or work run with
//! [`Application::scope`](crate::Application::scope).
//!
//! Everything the application runs, runs inside a [`Context`]. Helpers read
//! it, so it never has to be passed around:
//!
//! - [`resolve`](crate::resolve), [`url::route`](crate::url::route), [`url::to`](crate::url::to)
//!   and [`crypt`](crate::crypt)'s helpers need only the application, so they
//!   work in any context;
//! - [`once`](crate::once) memoizes within one context, so its results last
//!   as long as the request, or the scope;
//! - [`laravel::cookie`](crate::cookie) and [`Redirect::back`](crate::Redirect::back)'s
//!   referer belong to a request.
//!
//! The application adds values of its own with [`add`], such as the user a
//! request is for, and every log line written in the context carries
//! them.

mod body;
mod once;
mod values;

use std::fmt;
use std::panic::Location;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use serde::Serialize;

pub(crate) use self::body::InContext;
use self::once::Memos;
pub use self::once::{once, once_for};
use self::values::Values;
pub use self::values::{add, add_hidden, all, forget, forget_hidden, get, get_hidden, has};
use crate::clock::Clock;
use crate::config::Config;
use crate::console::{Commands, clap};
use crate::container::{BuildScope, Product, Services};
use crate::crypt::{AppEncrypter, Encrypter};
use crate::error::Result;
use crate::exceptions::{ExceptionHandler, RecordReports};
use crate::foundation::{Background, Boot, Shutdown};
use crate::http::RequestId;
use crate::routing::RouteTable;
use crate::session::Session;
use crate::view::{ViewData, Views};

tokio::task_local! {
    static CURRENT: Context;
}

/// The identity of an HTTP request or console invocation.
///
/// HTTP invocations reuse the request ID. Console invocations generate a fresh ID,
/// including nested commands. Background work that retains the context keeps its ID.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct InvocationId(Arc<str>);

impl InvocationId {
    /// The invocation's identifier.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for InvocationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The context of one unit of work: a request, or work run with
/// [`Application::scope`](crate::Application::scope). Clones share it.
///
/// Helpers find the context of the task they run in. Work moved to another
/// task, such as with `tokio::spawn`, takes the context along with
/// [`Context::scope`], and shares its memoized results:
///
/// ```no_run
/// use laravel::context::Context;
///
/// # async fn home() {}
/// async fn store() -> laravel::Result<()> {
///     let context = Context::current().expect("handling a request");
///
///     tokio::spawn(context.scope(async {
///         let url = laravel::url::route(home, ());
///         // ...
///     }));
///
///     Ok(())
/// }
/// ```
#[derive(Clone)]
pub struct Context {
    state: Arc<State>,
    invocation_id: Option<InvocationId>,
    /// What the factory waiting for this work builds, if any.
    building: Option<BuildScope>,
    /// Prevent log listeners and their descendants from notifying themselves.
    log_events_suppressed: bool,
    /// The database transaction the task is in, if any.
    #[cfg(feature = "database")]
    transaction: Option<Arc<crate::db::callbacks::Frame>>,
    /// The connections the task's queries use by default.
    #[cfg(feature = "database")]
    database_defaults: crate::db::defaults::Defaults,
}

struct State {
    app: Arc<Shared>,
    console_definition: OnceLock<clap::Command>,
    command_signals: OnceLock<crate::console::signals::Callbacks>,
    memos: Memos,
    cache_memos: crate::cache::Memos,
    #[cfg(feature = "database")]
    database_routing: crate::db::routing::States,
    /// Data shared with every view rendered in this context.
    /// Shared, so reading it for a render is free; `share` copies it only
    /// while a render still holds the last version.
    view_data: Mutex<Arc<ViewData>>,
    /// The values the application added. Shared, so a log line reads them
    /// without copying.
    values: Mutex<Arc<Values>>,
    request: Option<RequestState>,
}

/// What every context of an application shares.
#[derive(Debug)]
pub(crate) struct Shared {
    pub(crate) commands: Commands,
    pub(crate) routes: Arc<RouteTable>,
    pub(crate) config: Arc<Config>,
    pub(crate) encrypter: AppEncrypter,
    pub(crate) services: Services,
    pub(crate) boot: Arc<Boot>,
    pub(crate) views: Views,
    pub(crate) assets: Arc<crate::routing::assets::Assets>,
    pub(crate) exceptions: Arc<ExceptionHandler>,
    pub(crate) shutdown: Shutdown,
    pub(crate) clock: Clock,
    pub(crate) process_fakes: Arc<crate::process::Fakes>,
    pub(crate) http_client_fakes: Arc<crate::http::client::Fakes>,
}

/// What only a request's context has.
pub(crate) struct RequestState {
    id: RequestId,
    /// The scheme and host of the request, such as `https://example.com`.
    root: String,
    referer: Option<String>,
    /// The session, once `StartSession` has started it: the innermost's,
    /// as with the `Session` extractor, should there be two.
    session: Mutex<Option<Session>>,
    /// The request's Inertia, once Inertia's middleware has started it.
    #[cfg(feature = "inertia")]
    inertia: Mutex<Option<crate::inertia::Inertia>>,
    /// The input a browser form sent, once its body is read, for invalid input to flash back.
    input: Mutex<Option<Arc<serde_json::Map<String, serde_json::Value>>>>,
    /// Where a test request keeps the errors it reports.
    reports: Option<RecordReports>,
}

impl RequestState {
    pub(crate) fn new(id: RequestId, root: String, referer: Option<String>) -> Self {
        Self {
            id,
            root,
            referer,
            session: Mutex::default(),
            #[cfg(feature = "inertia")]
            inertia: Mutex::default(),
            input: Mutex::default(),
            reports: None,
        }
    }

    /// Keep the errors the request reports, for a test's assertions.
    pub(crate) fn recording_reports(mut self, reports: Option<RecordReports>) -> Self {
        self.reports = reports;

        self
    }
}

impl Context {
    /// A fresh context in the application: a request's, or with no request.
    pub(crate) fn new(app: Arc<Shared>, request: Option<RequestState>) -> Self {
        Self {
            invocation_id: request.as_ref().map(|request| InvocationId(request.id.as_str().into())),
            state: Arc::new(State {
                app,
                console_definition: OnceLock::new(),
                command_signals: OnceLock::new(),
                memos: Memos::default(),
                cache_memos: crate::cache::Memos::default(),
                #[cfg(feature = "database")]
                database_routing: crate::db::routing::States::default(),
                view_data: Mutex::default(),
                values: Mutex::default(),
                request,
            }),
            building: None,
            log_events_suppressed: CURRENT
                .try_with(|context| context.log_events_suppressed)
                .unwrap_or(false),
            #[cfg(feature = "database")]
            transaction: None,
            #[cfg(feature = "database")]
            database_defaults: crate::db::defaults::Defaults::default(),
        }
    }

    /// A fresh invocation, including commands called from another command or request.
    pub(crate) fn console(app: Arc<Shared>) -> Self {
        Self {
            invocation_id: Some(InvocationId(crate::str::uuid().simple().to_string().into())),
            ..Self::new(app, None)
        }
    }

    /// A fresh context for a factory, such as a service's.
    pub(crate) fn building(app: Arc<Shared>, scope: BuildScope) -> Self {
        Self {
            building: Some(scope),
            ..Self::new(app, None)
        }
    }

    /// What the factory waiting for this work builds, if any, until its build is done.
    pub(crate) fn being_built(&self) -> Option<&Product> {
        self.build_scope().map(BuildScope::product)
    }

    /// The active factory's dependency tracking, shared with its resolver.
    pub(crate) fn build_scope(&self) -> Option<&BuildScope> {
        self.building.as_ref().filter(|scope| scope.active())
    }

    /// This context, for work no factory waits for, such as background work.
    pub(crate) fn without_factory(mut self) -> Self {
        self.building = None;
        self
    }

    /// Suppress log notifications in this execution, not in unrelated work sharing its state.
    pub(crate) fn without_log_events(mut self) -> Self {
        self.log_events_suppressed = true;
        self
    }

    pub(crate) const fn log_events_suppressed(&self) -> bool {
        self.log_events_suppressed
    }

    /// The context of the work this task is doing, if any.
    pub fn current() -> Option<Self> {
        let context = CURRENT.try_with(Self::clone).ok();
        #[cfg(feature = "database")]
        let context = context.map(|mut context| {
            context.transaction = crate::db::callbacks::current();
            context.database_defaults = crate::db::defaults::current();
            context
        });
        context
    }

    /// The current context, for helpers that can't work without one.
    ///
    /// # Panics
    ///
    /// Panics outside of the application, naming the helper: like using a
    /// service that was never registered, it's a mistake in the code.
    #[track_caller]
    pub(crate) fn expect(helper: &str) -> Self {
        // Avoid `unwrap_or_else` so panics report the caller's location...
        let Some(context) = Self::current() else {
            Self::missing(helper, None)
        };

        context
    }

    /// The current context, for a helper's future that looks for it when
    /// first polled, naming where the helper was called.
    ///
    /// # Panics
    ///
    /// Panics outside of the application, like [`Context::expect`].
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

    /// Run a future in this context, so helpers work inside it.
    pub fn scope<F: Future>(self, future: F) -> impl Future<Output = F::Output> {
        #[cfg(feature = "database")]
        return crate::db::defaults::scope(
            self.database_defaults.clone(),
            crate::db::callbacks::scope(self.transaction.clone(), CURRENT.scope(self, future)),
        );
        #[cfg(not(feature = "database"))]
        CURRENT.scope(self, future)
    }

    /// Run a function in this context: for polling something, such as a
    /// response's body, outside the future the context was scoped to.
    pub(crate) fn sync_scope<R>(self, function: impl FnOnce() -> R) -> R {
        #[cfg(feature = "database")]
        return crate::db::defaults::sync_scope(self.database_defaults.clone(), || {
            crate::db::callbacks::sync_scope(self.transaction.clone(), || CURRENT.sync_scope(self, function))
        });
        #[cfg(not(feature = "database"))]
        CURRENT.sync_scope(self, function)
    }

    /// Report a failure that has no response to become, such as one while
    /// streaming a response: logged, and passed to the reporters.
    pub(crate) fn report(&self, error: crate::Error) {
        let reported = self.state.app.exceptions.report(&error);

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

    /// The application's exception handler.
    #[cfg(feature = "inertia")]
    pub(crate) fn exceptions(&self) -> &ExceptionHandler {
        &self.state.app.exceptions
    }

    /// Admit background work while the application is running.
    pub(crate) fn background(&self) -> Option<Background> {
        self.state.app.shutdown.background()
    }

    /// Resolves once the server begins to stop.
    pub(crate) fn shutdown(&self) -> impl Future<Output = ()> + Send + 'static {
        self.state.app.shutdown.begun()
    }

    /// Resolves once the server cuts off the requests still running, at
    /// the end of its grace period.
    pub(crate) fn cutting_off(&self) -> impl Future<Output = ()> + Send + 'static {
        self.state.app.shutdown.cutting_off()
    }

    /// Whether this is a request's context.
    #[must_use]
    pub fn is_request(&self) -> bool {
        self.state.request.is_some()
    }

    pub(crate) fn invocation_id(&self) -> Option<&InvocationId> {
        self.invocation_id.as_ref()
    }

    pub(crate) fn routes(&self) -> &RouteTable {
        &self.state.app.routes
    }

    pub(crate) fn set_console_definition(&self, definition: clap::Command) {
        let _ = self.state.console_definition.set(definition);
    }

    pub(crate) fn console_definition(&self) -> clap::Command {
        let mut definition = self
            .state
            .console_definition
            .get()
            .cloned()
            .unwrap_or_else(|| self.state.app.commands.definition());
        definition.build();

        definition
    }

    pub(crate) fn set_command_signals(&self, callbacks: crate::console::signals::Callbacks) {
        let _ = self.state.command_signals.set(callbacks);
    }

    pub(crate) fn command_signals(&self) -> Option<&crate::console::signals::Callbacks> {
        self.state.command_signals.get()
    }

    pub(crate) fn clock(&self) -> &Clock {
        &self.state.app.clock
    }

    pub(crate) fn process_fakes(&self) -> &Arc<crate::process::Fakes> {
        &self.state.app.process_fakes
    }

    pub(crate) fn http_client_fakes(&self) -> &Arc<crate::http::client::Fakes> {
        &self.state.app.http_client_fakes
    }

    pub(crate) fn config(&self) -> &Arc<Config> {
        &self.state.app.config
    }

    /// The application's views.
    pub(crate) fn views(&self) -> &Views {
        &self.state.app.views
    }

    /// Packages' assets.
    pub(crate) fn assets(&self) -> &crate::routing::assets::Assets {
        &self.state.app.assets
    }

    /// Share data with every view rendered in this context.
    pub(crate) fn share_with_views(&self, name: &str, value: impl Serialize) {
        // Serialize before locking because serialization may share data itself...
        let value = serde_json::to_value(value);

        let mut data = self.state.view_data.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::make_mut(&mut data).insert_serialized(name.to_owned(), value);
    }

    /// The data shared with every view rendered in this context.
    pub(crate) fn view_data(&self) -> Arc<ViewData> {
        Arc::clone(&self.state.view_data.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// The request's session, once it's started.
    pub(crate) fn session(&self) -> Option<Session> {
        self.state
            .request
            .as_ref()?
            .session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Remember the request's session, for helpers such as `csrf_token()`.
    pub(crate) fn set_session(&self, session: Session) {
        if let Some(request) = &self.state.request {
            *request.session.lock().unwrap_or_else(PoisonError::into_inner) = Some(session);
        }
    }

    /// The input the request's browser form sent, once its body is read.
    pub(crate) fn form_input(&self) -> Option<Arc<serde_json::Map<String, serde_json::Value>>> {
        self.state
            .request
            .as_ref()?
            .input
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Remember the input the request's browser form sent, to flash back when it's invalid.
    pub(crate) fn set_form_input(&self, input: serde_json::Map<String, serde_json::Value>) {
        if let Some(request) = &self.state.request {
            *request.input.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(input));
        }
    }

    /// The request's Inertia, for helpers such as `inertia::render()`.
    #[cfg(feature = "inertia")]
    pub(crate) fn inertia(&self) -> Option<crate::inertia::Inertia> {
        self.state
            .request
            .as_ref()?
            .inertia
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Remember the request's Inertia while its middleware runs, for helpers such as `inertia::render()`.
    #[cfg(feature = "inertia")]
    pub(crate) fn set_inertia(&self, inertia: Option<crate::inertia::Inertia>) {
        if let Some(request) = &self.state.request {
            *request.inertia.lock().unwrap_or_else(PoisonError::into_inner) = inertia;
        }
    }

    /// The scheme and host URLs start with: the request's, or else the
    /// application's URL, from `APP_URL`.
    pub(crate) fn root(&self) -> &str {
        self.state
            .request
            .as_ref()
            .map_or(&self.state.app.config.app.url, |request| &request.root)
    }

    /// The request's previous page, from its `Referer`.
    pub(crate) fn referer(&self) -> Option<&str> {
        self.state.request.as_ref()?.referer.as_deref()
    }

    /// The application's encrypter.
    ///
    /// # Errors
    ///
    /// Fails when the application has no valid key.
    pub(crate) fn encrypter(&self) -> Result<&Encrypter> {
        Ok(self.state.app.encrypter.get()?)
    }

    /// The application's services.
    pub(crate) fn services(&self) -> &Services {
        &self.state.app.services
    }

    pub(crate) fn memos(&self) -> &Memos {
        &self.state.memos
    }

    pub(crate) fn cache_memos(&self) -> &crate::cache::Memos {
        &self.state.cache_memos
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

#[cfg(test)]
impl Shared {
    /// An application with no routes, services or key.
    pub(crate) fn empty() -> Arc<Self> {
        let config = Arc::new(Config::default());

        Arc::new_cyclic(|shared| Self {
            commands: Commands::default(),
            routes: Arc::default(),
            encrypter: AppEncrypter::new(Err(crate::crypt::KeyError::Missing)),
            services: Services::new(std::sync::Weak::clone(shared), Arc::clone(&config), Vec::new()),
            boot: Arc::new(Boot::new(
                std::sync::Weak::clone(shared),
                crate::foundation::Providers::default(),
                Vec::new(),
            )),
            views: crate::view::ViewConfig::new(&config).build(&config),
            assets: Arc::new(crate::routing::assets::Assets::new(Vec::new(), false)),
            exceptions: Arc::new(ExceptionHandler::new(crate::exceptions::Exceptions::default(), false)),
            shutdown: Shutdown::new(),
            clock: Clock::default(),
            process_fakes: Arc::default(),
            http_client_fakes: Arc::default(),
            config,
        })
    }
}

impl fmt::Debug for Context {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Context")
            .field("root", &self.root())
            .field("referer", &self.referer())
            .finish_non_exhaustive()
    }
}
