//! Browser tests: drive the application in a real browser, with Playwright.
//!
//! A test marked `#[laravel::test(browser)]` serves its application on a free
//! port, so the browser sees the same services, fakes and time as the test.
//! Each step runs as it's called and panics when it fails, at the test's line:
//!
//! ```no_run
//! use laravel::Application;
//! use laravel::testing::browser::VisitsPages;
//!
//! #[laravel::test(browser)]
//! async fn guests_can_sign_up(app: Application) {
//!     app.visit("/register")
//!         .fill("Email", "taylor@laravel.com")
//!         .click("Sign up")
//!         .assert_see("Welcome, Taylor");
//! }
//! ```
//!
//! Browser tests run Playwright with Node.js, from the application's own
//! `node_modules`:
//!
//! ```sh
//! npm install --save-dev @playwright/test
//! npx playwright install chromium
//! ```
//!
//! Without them, browser tests are skipped with a note, unless the `CI`
//! environment variable is set, as CI services set it: then they fail.
//!
//! The [`browser`](crate::config::Browser) config section picks the browser,
//! shows its window and sets how long steps wait. Pages only reach the
//! application and Vite: requests to other sites fail, so tests don't depend
//! on them. Under nextest, which runs each test in a process of its own, the
//! processes share one browser.
//!
//! A failed test leaves a screenshot of its pages and a Playwright trace of
//! each browser window in `target/browser-tests/<test>/`, for CI to keep:
//! open a trace with `npx playwright show-trace <file>` to step through the
//! test beside its source. [`Page::screenshot`] saves one on purpose, and
//! [`Page::pause`] opens Playwright's inspector.

mod artifacts;
mod driver;
#[cfg(feature = "inertia")]
mod inertia;
mod page;
#[cfg(unix)]
mod shared;
mod target;

#[cfg(feature = "inertia")]
pub use self::inertia::InertiaVisit;
pub use self::page::Page;
pub use self::target::{Target, css, label, role, test_id, text};

use std::cell::RefCell;
use std::fmt::Write as _;
use std::io::Write as _;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once, PoisonError};
use std::time::Duration;

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use serde_json::{Value, json};

use self::artifacts::Artifacts;
use self::driver::{Driver, Failure, driver};
use crate::config::Config;
use crate::error::Error;
use crate::exceptions::{Handled, RecordReports};
use crate::foundation::Application;
use crate::routing::RouteTable;

/// How long the helper gets beyond a step's own timeout, before it's
/// considered stuck.
const GRACE: Duration = Duration::from_secs(5);

/// How long launching a browser, or opening a page in it, may take.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(60);

/// How long requests still running at the end of a test get to finish.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(1);

/// Visiting pages of the application in a browser. Import it to call
/// [`visit`](VisitsPages::visit) in a `#[laravel::test(browser)]` test.
pub trait VisitsPages {
    /// A page of the application, in a new browser window with cookies and
    /// storage of its own. The URL is relative to the application's, or
    /// absolute.
    ///
    /// The page opens at its first step, so options such as
    /// [`on_mobile`](Page::on_mobile) can follow:
    ///
    /// ```no_run
    /// # use laravel::testing::browser::VisitsPages;
    /// # async fn test(app: laravel::Application) {
    /// app.visit("/").on_mobile().in_dark_mode().assert_see("Laravel Omega");
    /// # }
    /// ```
    fn visit(&self, url: &str) -> Page;
}

impl VisitsPages for Application {
    #[track_caller]
    fn visit(&self, url: &str) -> Page {
        let Ok(test) = TEST.try_with(Arc::clone) else {
            panic!("visiting pages needs a browser test: mark it `#[laravel::test(browser)]`");
        };
        if self.config().app.url != test.origin {
            panic!("visit pages of the application the test received, which the browser can reach");
        }
        test.serve(self);
        Page::new(test, url)
    }
}

tokio::task_local! {
    /// The browser test running in this task.
    static TEST: Arc<BrowserTest>;
}

thread_local! {
    /// The origin a browser test reserved for the application its factory
    /// is creating on this thread.
    static RESERVED: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The origin a browser test reserved for the application being created on
/// this thread, which becomes its `app.url`.
pub(crate) fn reserved_origin() -> Option<String> {
    RESERVED.with_borrow_mut(Option::take)
}

/// A browser test: its server, and the browser its pages open in.
#[derive(Debug)]
struct BrowserTest {
    origin: String,
    /// Where the application's `node_modules` are, for its Playwright.
    base_path: PathBuf,
    /// The browser, as the helper launched it.
    browser: Value,
    /// Whether the browser has a window, as `pause` needs.
    headed: bool,
    timeout: Duration,
    /// The test's path, such as `checkout::customers_can_pay`.
    name: &'static str,
    artifacts: Arc<Artifacts>,
    /// The application's routes, for `assert_route`.
    routes: Arc<RouteTable>,
    /// The test's application, whose clock pages follow.
    application: Application,
    /// The reserved address, until the first visit serves the application.
    listener: Mutex<Option<TcpListener>>,
    driver: &'static Driver,
    errors: Arc<Errors>,
}

impl BrowserTest {
    /// The time the test stopped the application's clock at, in
    /// milliseconds since the epoch, or `None` for the system's time.
    fn stopped_at(&self) -> Option<u64> {
        let since_epoch = self
            .application
            .clock()
            .stopped_at()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        Some(millis(since_epoch))
    }

    /// Serve the application, unless it's already served. The test's scope
    /// booted it. The address stays reserved until serving starts, so a
    /// failed check fails again on the next visit.
    #[track_caller]
    fn serve(&self, application: &Application) {
        let mut reserved = self.listener.lock().unwrap_or_else(PoisonError::into_inner);
        if reserved.is_none() {
            return;
        }
        check_vite(application.config());
        let listener = reserved.take().expect("the address is still reserved");
        drop(reserved);

        listener
            .set_nonblocking(true)
            .expect("the browser test's listener can be made non-blocking");
        let listener = tokio::net::TcpListener::from_std(listener).expect("the browser test's listener can be served");
        // Around the whole application, as a server is.
        let service = axum::Router::new()
            .fallback_service(application.router().clone())
            .layer(axum::middleware::from_fn_with_state(Arc::clone(&self.errors), record))
            .into_make_service_with_connect_info::<SocketAddr>();
        // It serves until the test's runtime shuts down.
        tokio::spawn(async move {
            let _ = axum::serve(listener, service).await;
        });
    }
}

/// The errors the application reported while serving the browser: those it
/// failed requests with, and those passed to [`report`](crate::report).
#[derive(Debug, Default)]
struct Errors {
    reports: RecordReports,
    failed: Mutex<Vec<(String, Arc<Error>)>>,
}

impl Errors {
    /// List the errors, with their causes, for a failure's message. They're
    /// copied out of the locks first: formatting runs the application's code.
    fn describe(&self, message: &mut String) {
        let failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let reports = self.reports.0.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if failed.is_empty() && reports.is_empty() {
            return;
        }

        message.push_str("\n  the application reported:");
        for (request, error) in &failed {
            describe_error(message, &format!("{request}: "), error);
        }
        for error in &reports {
            describe_error(message, "", error);
        }
    }
}

/// Write an error and its causes into a failure's message.
fn describe_error(message: &mut String, prefix: &str, error: &Error) {
    let _ = write!(message, "\n    {prefix}{error} ({})", error.type_name());
    for cause in error.chain().skip(1) {
        let _ = write!(message, "\n      caused by: {cause}");
    }
}

/// Keep the errors a request reports.
async fn record(State(errors): State<Arc<Errors>>, mut request: Request, next: Next) -> Response {
    let description = format!("{} {}", request.method(), request.uri().path());
    request.extensions_mut().insert(errors.reports.clone());

    let response = next.run(request).await;
    if let Some(handled) = response.extensions().get::<Handled>()
        && handled.reported
    {
        let mut failed = errors.failed.lock().unwrap_or_else(PoisonError::into_inner);
        failed.push((description, Arc::clone(&handled.error)));
    }
    response
}

/// Fail when a Vite application's pages would load no scripts or styles,
/// and fail in confusing ways: when Vite crashed and left its hot file
/// behind, or the assets were never built.
#[track_caller]
fn check_vite(config: &Config) {
    let hot = config.app.public_path("hot");
    let Ok(url) = std::fs::read_to_string(&hot) else {
        let uses_vite = ["ts", "js", "mts", "mjs"]
            .iter()
            .any(|extension| config.app.base_path.join(format!("vite.config.{extension}")).exists());
        let built = ["build/.vite/manifest.json", "build/manifest.json"]
            .iter()
            .any(|manifest| config.app.public_path(manifest).exists());
        if uses_vite && !built {
            panic!(
                "There are no assets for pages to load: build them with `npm run build`, or start Vite with `npm run dev`."
            );
        }
        return;
    };
    let url = url.trim();
    let running = url::Url::parse(url)
        .and_then(|url| url.socket_addrs(|| None).map_err(|_| url::ParseError::InvalidPort))
        .is_ok_and(|addresses| {
            addresses
                .iter()
                .any(|address| TcpStream::connect_timeout(address, Duration::from_millis(500)).is_ok())
        });
    if !running {
        panic!(
            "Vite isn't running at {url}, which {} says it is: start it with `npm run dev`, or delete that file to use the built assets.",
            hot.display()
        );
    }
}

/// What a browser test returns: `()`, or a `Result` that fails it with `Err`.
#[doc(hidden)]
pub trait __Outcome {
    /// What the test returns when it's skipped.
    fn skipped() -> Self;

    /// Whether the test failed by what it returned.
    fn failed(&self) -> bool;
}

impl __Outcome for () {
    fn skipped() -> Self {}

    fn failed(&self) -> bool {
        false
    }
}

impl<E> __Outcome for Result<(), E> {
    fn skipped() -> Self {
        Ok(())
    }

    fn failed(&self) -> bool {
        self.is_err()
    }
}

/// Run a test generated by `#[laravel::test(browser)]`.
///
/// # Panics
///
/// Panics when the factory doesn't create the application on this thread,
/// or the browser can't start for a reason other than a missing install.
#[doc(hidden)]
#[track_caller]
pub fn __run<T, F>(name: &'static str, create: impl FnOnce() -> Application, test: impl FnOnce(Application) -> F) -> T
where
    T: __Outcome,
    F: Future<Output = T>,
{
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("browser tests can listen on 127.0.0.1");
    let port = listener.local_addr().expect("the listener has an address").port();
    let origin = format!("http://127.0.0.1:{port}");

    let application = {
        // Cleared even when the factory panics, so the thread's next
        // application isn't given this test's address.
        struct Reservation;
        impl Drop for Reservation {
            fn drop(&mut self) {
                RESERVED.set(None);
            }
        }
        let _reservation = Reservation;
        RESERVED.set(Some(origin.clone()));
        create()
    };
    if application.config().app.url != origin {
        panic!("a browser test's factory should create a new application, on the test's thread");
    }

    let base_path = std::path::absolute(&application.config().app.base_path)
        .expect("the application's base path can be made absolute");
    let settings = &application.config().browser;
    let (driver, browser) = match launch(&base_path, settings.engine.name(), !settings.headed) {
        Ok(launched) => launched,
        Err(Failure::Unavailable(reason)) if std::env::var_os("CI").is_none() => {
            skip(&reason);
            return T::skipped();
        }
        Err(failure) => panic!("{}", failure.message()),
    };

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("The test runtime could not be created");
    let artifacts = Arc::new(Artifacts::new(name, settings.trace));
    let state = Arc::new(BrowserTest {
        origin,
        base_path,
        browser,
        headed: settings.headed,
        timeout: settings.timeout,
        name,
        artifacts: Arc::clone(&artifacts),
        routes: application.route_table(),
        application: application.clone(),
        listener: Mutex::new(Some(listener)),
        driver,
        errors: Arc::default(),
    });
    // The test runs in the application's scope, as a request would, which
    // boots it first. It's only called now the browser has launched: a
    // skipped test never runs.
    let scoped = application.clone();
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        runtime.block_on(TEST.scope(state, scoped.scope(test(application))))
    }));
    // Requests still running, such as an open event stream, are cut off.
    runtime.shutdown_timeout(SHUTDOWN_TIMEOUT);
    // The test's pages are closed, so their traces are saved. A test fails by
    // panicking, or by returning an error.
    artifacts.finish(result.as_ref().map_or(true, __Outcome::failed));
    result.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Start the browser, or connect to the one shared by the nextest run.
fn launch(base_path: &Path, engine: &str, headless: bool) -> Result<(&'static Driver, Value), Failure> {
    let driver = driver()?;
    let mut browser = json!({ "basePath": base_path, "engine": engine, "headless": headless });
    #[cfg(unix)]
    if let Some(endpoint) = shared::endpoint(base_path, engine, headless) {
        browser["endpoint"] = endpoint?.into();
    }
    driver.call("launch", browser.clone(), LAUNCH_TIMEOUT)?;
    Ok((driver, browser))
}

/// Say once why browser tests are skipped. It's written to the terminal
/// directly, since the test harness only shows a passing test's output
/// with `--nocapture`.
fn skip(reason: &str) {
    static NOTED: Once = Once::new();
    NOTED.call_once(|| {
        let _ = writeln!(
            std::io::stderr(),
            "\nBrowser tests are skipped: {reason}\nSet `CI=true` to fail them instead.\n"
        );
    });
}
