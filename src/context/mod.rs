//! The context of the work being done: a request, or work run with
//! [`Application::scope`](crate::Application::scope).
//!
//! Everything the application runs, runs inside a [`Context`]. Helpers read
//! the context, so code never has to pass it around:
//!
//! - [`resolve`](crate::resolve), [`url::route`](crate::url::route), [`url::to`](crate::url::to)
//!   and [`crypt`](crate::crypt)'s helpers need only the application, so they
//!   work in any context.
//! - [`once`](crate::once()) memoizes within one context, so its results last
//!   as long as the request or the scope.
//! - [`laravel::cookie`](crate::cookie) and [`Redirect::back`](crate::http::Redirect::back)'s
//!   referer belong to a request.
//!
//! The application adds values of its own with [`add`], such as the user a
//! request is for. Every log line written in the context carries those
//! values.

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
pub(crate) use self::values::Values;
pub use self::values::{add, add_hidden, all, forget, forget_hidden, get, get_hidden, has};
use crate::auth::AuthSource;
use crate::clock::Clock;
use crate::config::Config;
use crate::console::{Commands, clap};
use crate::container::{BuildScope, Services};
use crate::crypt::{Encrypter, KeyError};
use crate::error::Result;
use crate::exceptions::{ExceptionHandler, RecordReports};
use crate::foundation::{Background, Boot, Shutdown};
use crate::head::{HeadConfig, RequestHead};
use crate::routing::RouteTable;
use crate::session::Session;
use crate::view::{ViewData, Views};

tokio::task_local! {
    static CURRENT: Context;
}

/// The context of one unit of work: a request, or work run with
/// [`Application::scope`](crate::Application::scope). Clones share one
/// context.
///
/// Helpers find the context of the task they run in. To move work to
/// another task, such as with `tokio::spawn`, run the work in the context
/// with [`Context::scope`]. The work then shares the context's memoized
/// results:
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
    building: Option<BuildScope>,
    #[cfg(feature = "database")]
    transaction: Option<crate::db::callbacks::Scope>,
    #[cfg(feature = "database")]
    database_defaults: crate::db::defaults::Defaults,
}

struct State {
    app: Arc<App>,
    console_definition: OnceLock<clap::Command>,
    command_span: OnceLock<tracing::Span>,
    command_signals: OnceLock<crate::console::signals::Callbacks>,
    memos: Memos,
    cache_memos: crate::cache::Memos,
    #[cfg(feature = "database")]
    database_routing: crate::db::routing::States,
    view_data: Mutex<Arc<ViewData>>,
    values: Mutex<Arc<Values>>,
    request: Option<RequestState>,
}

/// The application-wide half of the context, which every request and command of one application shares.
#[derive(Debug)]
pub(crate) struct App {
    pub(crate) commands: Commands,
    pub(crate) routes: Arc<RouteTable>,
    pub(crate) config: Arc<Config>,
    pub(crate) encrypter: Result<Encrypter, KeyError>,
    pub(crate) services: Services,
    pub(crate) boot: Arc<Boot>,
    pub(crate) views: Views,
    pub(crate) assets: Arc<crate::routing::assets::Assets>,
    pub(crate) exceptions: Arc<ExceptionHandler>,
    pub(crate) head: HeadConfig,
    pub(crate) shutdown: Shutdown,
    pub(crate) clock: Clock,
    pub(crate) process_fakes: Arc<crate::process::Fakes>,
    pub(crate) http_client_fakes: Arc<crate::http::client::Fakes>,
    pub(crate) broadcast_fakes: Arc<crate::broadcast::Fakes>,
    /// The problems with the `#[auth::page(..)]` handlers, which stop the application from
    /// serving requests but not from running console commands.
    pub(crate) auth_problems: Vec<String>,
}

pub(crate) struct RequestState {
    root: String,
    path: String,
    query: String,
    referer: Option<String>,
    broadcast_socket: Option<String>,
    session: Mutex<Option<Session>>,
    auth: Mutex<Option<AuthSource>>,
    #[cfg(feature = "inertia")]
    inertia: Mutex<Option<crate::inertia::Inertia>>,
    input: Mutex<Option<Arc<serde_json::Map<String, serde_json::Value>>>>,
    head: Mutex<RequestHead>,
    reports: Option<RecordReports>,
}

impl RequestState {
    /// The path is the request's, without its query or a trailing slash. The query is the
    /// request's, still percent-encoded and without its `?`.
    pub(crate) fn new(root: String, path: String, query: String, referer: Option<String>) -> Self {
        Self {
            root,
            path,
            query,
            referer,
            broadcast_socket: None,
            session: Mutex::default(),
            auth: Mutex::default(),
            #[cfg(feature = "inertia")]
            inertia: Mutex::default(),
            input: Mutex::default(),
            head: Mutex::default(),
            reports: None,
        }
    }

    pub(crate) fn recording_reports(mut self, reports: Option<RecordReports>) -> Self {
        self.reports = reports;

        self
    }

    pub(crate) fn with_broadcast_socket(mut self, socket: Option<String>) -> Self {
        self.broadcast_socket = socket;
        self
    }
}

impl Context {
    pub(crate) fn new(app: Arc<App>, request: Option<RequestState>) -> Self {
        Self {
            state: Arc::new(State {
                app,
                console_definition: OnceLock::new(),
                command_span: OnceLock::new(),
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
            #[cfg(feature = "database")]
            transaction: None,
            #[cfg(feature = "database")]
            database_defaults: crate::db::defaults::Defaults::default(),
        }
    }

    pub(crate) fn building(app: Arc<App>, scope: BuildScope) -> Self {
        Self {
            building: Some(scope),
            ..Self::new(app, None)
        }
    }

    pub(crate) fn build_scope(&self) -> Option<&BuildScope> {
        self.building.as_ref().filter(|scope| scope.active())
    }

    pub(crate) fn fresh(&self) -> Self {
        Self::new(Arc::clone(&self.state.app), None)
    }

    pub(crate) fn without_factory(mut self) -> Self {
        self.building = None;
        self
    }

    /// The context of the work this task is doing, if any.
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

    /// Run a future in this context, so helpers work inside it.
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

    /// Report an error the console has already shown, so console log channels skip it.
    pub(crate) fn report_rendered(&self, error: &crate::Error) {
        self.state.app.exceptions.report_for_console(error);
    }

    pub(crate) fn exceptions(&self) -> &ExceptionHandler {
        &self.state.app.exceptions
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

    /// Whether this is a request's context.
    #[must_use]
    pub fn is_request(&self) -> bool {
        self.state.request.is_some()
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

    pub(crate) fn set_command_span(&self, span: tracing::Span) {
        let _ = self.state.command_span.set(span);
    }

    pub(crate) fn command_span(&self) -> tracing::Span {
        self.state
            .command_span
            .get()
            .cloned()
            .unwrap_or_else(tracing::Span::none)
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

    pub(crate) fn broadcast_fakes(&self) -> &Arc<crate::broadcast::Fakes> {
        &self.state.app.broadcast_fakes
    }

    pub(crate) fn broadcast_socket(&self) -> Option<&str> {
        self.state.request.as_ref()?.broadcast_socket.as_deref()
    }

    pub(crate) fn config(&self) -> &Arc<Config> {
        &self.state.app.config
    }

    pub(crate) fn views(&self) -> &Views {
        &self.state.app.views
    }

    pub(crate) fn assets(&self) -> &crate::routing::assets::Assets {
        &self.state.app.assets
    }

    pub(crate) fn share_with_views(&self, name: &str, value: impl Serialize) {
        // Serialize before locking because serialization may share data itself...
        let value = serde_json::to_value(value);

        let mut data = self.state.view_data.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::make_mut(&mut data).insert_serialized(name.to_owned(), value);
    }

    pub(crate) fn view_data(&self) -> Arc<ViewData> {
        Arc::clone(&self.state.view_data.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub(crate) fn session(&self) -> Option<Session> {
        self.state
            .request
            .as_ref()?
            .session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn set_session(&self, session: Session) {
        if let Some(request) = &self.state.request {
            *request.session.lock().unwrap_or_else(PoisonError::into_inner) = Some(session);
        }
    }

    pub(crate) fn auth_source(&self) -> Option<AuthSource> {
        self.state
            .request
            .as_ref()?
            .auth
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn set_auth_source(&self, source: AuthSource) {
        if let Some(request) = &self.state.request {
            let replaced = request
                .auth
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .replace(source);
            // Drop the replaced source after the lock, since it can hold the last copy of a preset user...
            drop(replaced);
        }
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

    #[cfg(feature = "inertia")]
    pub(crate) fn set_inertia(&self, inertia: Option<crate::inertia::Inertia>) {
        if let Some(request) = &self.state.request {
            *request.inertia.lock().unwrap_or_else(PoisonError::into_inner) = inertia;
        }
    }

    pub(crate) fn root(&self) -> &str {
        self.state
            .request
            .as_ref()
            .map_or(&self.state.app.config.app.url, |request| &request.root)
    }

    /// The current page's URL without its query, and its query, or `None` outside a request.
    pub(crate) fn page(&self) -> Option<(String, &str)> {
        let request = self.state.request.as_ref()?;

        Some((crate::routing::url::join(&request.root, &request.path), &request.query))
    }

    pub(crate) fn head_config(&self) -> &HeadConfig {
        &self.state.app.head
    }

    /// Change the request's head layers, returning whether this is a request's context.
    pub(crate) fn change_head(&self, change: impl FnOnce(&mut RequestHead)) -> bool {
        let Some(request) = &self.state.request else {
            return false;
        };

        change(&mut request.head.lock().unwrap_or_else(PoisonError::into_inner));
        true
    }

    /// A copy of the request's head layers, to resolve outside the lock.
    pub(crate) fn head_snapshot(&self) -> Option<RequestHead> {
        let request = self.state.request.as_ref()?;

        Some(request.head.lock().unwrap_or_else(PoisonError::into_inner).clone())
    }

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
impl App {
    pub(crate) fn empty() -> Arc<Self> {
        let config = Arc::new(Config::default());

        Arc::new_cyclic(|shared| Self {
            commands: Commands::default(),
            routes: Arc::default(),
            encrypter: Err(KeyError::Missing),
            services: Services::new(std::sync::Weak::clone(shared), Arc::clone(&config), Vec::new()),
            boot: Arc::new(Boot::new(
                std::sync::Weak::clone(shared),
                crate::foundation::Providers::default(),
                Vec::new(),
            )),
            views: crate::view::ViewConfig::new(&config).build(&config),
            assets: Arc::new(crate::routing::assets::Assets::new(Vec::new(), false)),
            exceptions: Arc::new(ExceptionHandler::new(crate::exceptions::Exceptions::default(), false)),
            head: HeadConfig::default(),
            shutdown: Shutdown::new(),
            clock: Clock::default(),
            process_fakes: Arc::default(),
            http_client_fakes: Arc::default(),
            broadcast_fakes: Arc::default(),
            auth_problems: Vec::new(),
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
