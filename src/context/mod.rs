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
//! them, as with PHP Laravel's `Context` facade.

mod body;
mod once;
mod values;

use std::fmt;
use std::sync::atomic::{AtomicU8, Ordering};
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
use crate::container::Services;
use crate::crypt::{AppEncrypter, Encrypter};
use crate::error::Result;
use crate::exceptions::{ExceptionHandler, RecordReports};
use crate::foundation::{Background, Boot, Shutdown};
use crate::routing::RouteTable;
use crate::session::Session;
use crate::view::{ViewData, Views};

tokio::task_local! {
    static CURRENT: Context;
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
pub struct Context(Arc<State>);

struct State {
    app: Arc<Shared>,
    console_definition: OnceLock<clap::Command>,
    command_signals: OnceLock<crate::console::signals::Callbacks>,
    memos: Memos,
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
    pub(crate) boot: Arc<Boot>,
    pub(crate) views: Views,
    pub(crate) assets: Arc<crate::routing::assets::Assets>,
    pub(crate) exceptions: Arc<ExceptionHandler>,
    pub(crate) shutdown: Shutdown,
    pub(crate) clock: Clock,
    pub(crate) caches: crate::cache::Stores,
    #[cfg(feature = "redis")]
    pub(crate) redis: crate::redis::Connections,
}

/// What only a request's context has.
pub(crate) struct RequestState {
    /// The scheme and host of the request, such as `https://example.com`.
    root: String,
    referer: Option<String>,
    /// The session, once `StartSession` has started it: the innermost's,
    /// as with the `Session` extractor, should there be two.
    session: Mutex<Option<Session>>,
    /// The htmx request headers the response depends on, for its `Vary`.
    htmx_vary: AtomicU8,
    /// Where a test request keeps the errors it reports.
    reports: Option<RecordReports>,
}

impl RequestState {
    pub(crate) fn new(root: String, referer: Option<String>) -> Self {
        Self {
            root,
            referer,
            session: Mutex::default(),
            htmx_vary: AtomicU8::new(0),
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
        Self(Arc::new(State {
            app,
            console_definition: OnceLock::new(),
            command_signals: OnceLock::new(),
            memos: Memos::default(),
            view_data: Mutex::default(),
            values: Mutex::default(),
            request,
        }))
    }

    /// The context of the work this task is doing, if any.
    pub fn current() -> Option<Self> {
        CURRENT.try_with(Self::clone).ok()
    }

    /// The current context, for helpers that can't work without one.
    ///
    /// # Panics
    ///
    /// Panics outside of the application, naming the helper: like using a
    /// service that was never registered, it's a mistake in the code.
    #[track_caller]
    pub(crate) fn expect(helper: &str) -> Self {
        // Not `unwrap_or_else`: a panic in a closure reports the closure's
        // location, not the caller's.
        let Some(context) = Self::current() else {
            panic!(
                "`{helper}` can only be used inside the application: while it handles a request, \
                 or in `Application::scope`"
            )
        };
        context
    }

    /// The current context, for an async helper, which looks for it when
    /// its future runs, so the future can be created outside the context
    /// it's awaited in. The panic names where the helper was called.
    pub(crate) fn expect_from(helper: &str, caller: &std::panic::Location<'_>) -> Self {
        let Some(context) = Self::current() else {
            panic!(
                "`{helper}` can only be used inside the application: while it handles a request, \
                 or in `Application::scope` (called at {caller})"
            )
        };
        context
    }

    /// Run a future in this context, so helpers work inside it.
    pub async fn scope<F: Future>(self, future: F) -> F::Output {
        CURRENT.scope(self, future).await
    }

    /// Run a function in this context: for polling something, such as a
    /// response's body, outside the future the context was scoped to.
    pub(crate) fn sync_scope<R>(self, function: impl FnOnce() -> R) -> R {
        CURRENT.sync_scope(self, function)
    }

    /// Report a failure that has no response to become, such as one while
    /// streaming a response: logged, and passed to the reporters.
    pub(crate) fn report(&self, error: crate::Error) {
        let reported = self.0.app.exceptions.report(&error);

        if reported
            && let Some(RecordReports(reports)) = self.0.request.as_ref().and_then(|request| request.reports.as_ref())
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
        &self.0.app.exceptions
    }

    /// Admit background work while the application is running.
    pub(crate) fn background(&self) -> Option<Background> {
        self.0.app.shutdown.background()
    }

    /// Resolves once the server begins to stop.
    pub(crate) fn shutdown(&self) -> impl Future<Output = ()> + Send + 'static {
        self.0.app.shutdown.begun()
    }

    /// Resolves once the server cuts off the requests still running, at
    /// the end of its grace period.
    pub(crate) fn cutting_off(&self) -> impl Future<Output = ()> + Send + 'static {
        self.0.app.shutdown.cutting_off()
    }

    /// Whether this is a request's context.
    pub fn is_request(&self) -> bool {
        self.0.request.is_some()
    }

    pub(crate) fn routes(&self) -> &RouteTable {
        &self.0.app.routes
    }

    pub(crate) fn set_console_definition(&self, definition: clap::Command) {
        let _ = self.0.console_definition.set(definition);
    }

    pub(crate) fn set_command_signals(&self, callbacks: crate::console::signals::Callbacks) {
        let _ = self.0.command_signals.set(callbacks);
    }

    pub(crate) fn command_signals(&self) -> Option<&crate::console::signals::Callbacks> {
        self.0.command_signals.get()
    }

    pub(crate) fn console_definition(&self) -> clap::Command {
        let mut definition = self
            .0
            .console_definition
            .get()
            .cloned()
            .unwrap_or_else(|| self.0.app.commands.definition());
        definition.build();
        definition
    }

    /// The scheme and host URLs start with: the request's, or else the
    /// application's URL, from `APP_URL`.
    pub(crate) fn clock(&self) -> &Clock {
        &self.0.app.clock
    }

    /// A cache store, created when it's first used.
    pub(crate) fn cache(&self, driver: crate::config::cache::Driver) -> crate::cache::Cache {
        self.0.app.caches.get(
            driver,
            &self.0.app.config,
            #[cfg(feature = "redis")]
            &self.0.app.redis,
        )
    }

    /// The application's Redis connections.
    #[cfg(feature = "redis")]
    pub(crate) fn redis(&self) -> &crate::redis::Connections {
        &self.0.app.redis
    }

    pub(crate) fn config(&self) -> &Arc<Config> {
        &self.0.app.config
    }

    /// The application's views.
    pub(crate) fn views(&self) -> &Views {
        &self.0.app.views
    }

    /// Packages' assets.
    pub(crate) fn assets(&self) -> &crate::routing::assets::Assets {
        &self.0.app.assets
    }

    /// Share data with every view rendered in this context.
    pub(crate) fn share_with_views(&self, name: &str, value: impl Serialize) {
        // Serialized before locking, since a value's `Serialize` may share
        // data itself.
        let value = serde_json::to_value(value);

        let mut data = self.0.view_data.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::make_mut(&mut data).insert_serialized(name.to_owned(), value);
    }

    /// The data shared with every view rendered in this context.
    pub(crate) fn view_data(&self) -> Arc<ViewData> {
        Arc::clone(&self.0.view_data.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// The request's session, once it's started.
    pub(crate) fn session(&self) -> Option<Session> {
        self.0
            .request
            .as_ref()?
            .session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Note that the response depends on some htmx request headers.
    pub(crate) fn vary_on_htmx(&self, headers: u8) {
        if let Some(request) = &self.0.request {
            request.htmx_vary.fetch_or(headers, Ordering::Relaxed);
        }
    }

    /// The htmx request headers the response depends on.
    pub(crate) fn htmx_vary(&self) -> u8 {
        self.0
            .request
            .as_ref()
            .map_or(0, |request| request.htmx_vary.load(Ordering::Relaxed))
    }

    /// Remember the request's session, for helpers such as `csrf_token()`.
    pub(crate) fn set_session(&self, session: Session) {
        if let Some(request) = &self.0.request {
            *request.session.lock().unwrap_or_else(PoisonError::into_inner) = Some(session);
        }
    }

    pub(crate) fn root(&self) -> &str {
        self.0
            .request
            .as_ref()
            .map_or(&self.0.app.config.app.url, |request| &request.root)
    }

    /// The request's previous page, from its `Referer`.
    pub(crate) fn referer(&self) -> Option<&str> {
        self.0.request.as_ref()?.referer.as_deref()
    }

    /// The application's encrypter.
    ///
    /// # Errors
    ///
    /// Fails when the application has no valid key.
    pub(crate) fn encrypter(&self) -> Result<&Encrypter> {
        Ok(self.0.app.encrypter.get()?)
    }

    /// The application's services, once booted.
    pub(crate) fn services(&self) -> Option<&Services> {
        self.0.app.boot.get().map(AsRef::as_ref)
    }

    pub(crate) fn memos(&self) -> &Memos {
        &self.0.memos
    }
}

#[cfg(test)]
impl Shared {
    /// An application with no routes, services or key.
    pub(crate) fn empty() -> Arc<Self> {
        let config = Arc::new(Config::default());

        Arc::new(Self {
            commands: Commands::default(),
            routes: Arc::default(),
            encrypter: AppEncrypter::new(Err(crate::crypt::KeyError::Missing)),
            boot: Arc::new(Boot::new(
                Arc::clone(&config),
                Vec::new(),
                crate::foundation::Providers::default(),
                Vec::new(),
            )),
            views: crate::view::ViewConfig::new(&config).build(&config),
            assets: Arc::new(crate::routing::assets::Assets::new(Vec::new(), false)),
            exceptions: Arc::new(ExceptionHandler::new(crate::exceptions::Exceptions::default(), false)),
            shutdown: Shutdown::new(),
            clock: Clock::default(),
            caches: crate::cache::Stores::default(),
            #[cfg(feature = "redis")]
            redis: crate::redis::Connections::from_config(&config),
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
