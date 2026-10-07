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

mod driver;

use std::cell::RefCell;
use std::io::Write as _;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};

use self::driver::{Driver, Failure, blocking, driver};
use crate::foundation::Application;

/// How long a step waits for the page, such as for an element to appear.
const TIMEOUT: Duration = Duration::from_secs(5);

/// How long the helper gets beyond a step's own timeout, before it's
/// considered stuck.
const GRACE: Duration = Duration::from_secs(5);

/// How long launching a browser may take.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(60);

/// How long requests still running at the end of a test get to finish.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(1);

const ENGINE: &str = "chromium";

/// Visiting pages of the application in a browser. Import it to call
/// [`visit`](VisitsPages::visit) in a `#[laravel::test(browser)]` test.
pub trait VisitsPages {
    /// Open a page in a new browser window, with cookies and storage of its
    /// own, and wait for it to load. The URL is relative to the
    /// application's, or absolute.
    ///
    /// ```no_run
    /// # use laravel::testing::browser::VisitsPages;
    /// # async fn test(app: laravel::Application) {
    /// app.visit("/").assert_see("Laravel Omega");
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

        let opened = test.driver.call(
            "open",
            json!({
                "basePath": test.base_path,
                "engine": ENGINE,
                "baseURL": test.origin,
                "timeout": millis(TIMEOUT),
            }),
            LAUNCH_TIMEOUT,
        );
        let page = match opened {
            Ok(id) => Page {
                id: id.as_u64().expect("the helper numbers pages"),
                driver: test.driver,
            },
            Err(failure) => panic!("{}", failure.message()),
        };
        page.call("goto", json!({ "url": url }));
        page
    }
}

/// A page open in the browser. Its steps wait for the page, such as for an
/// element to appear, and panic when it doesn't.
///
/// Steps that look for an element take a name, as a person would see it:
///
/// - `click` looks for a button or link with that text, then any element with
///   that text, then one with that `id` or `name`.
/// - `fill` looks for a field with that label, then that `id` or `name`, then
///   that placeholder.
/// - A name with characters such as `#`, `.`, `[` or `:` is read as CSS, and
///   `@name` finds `data-testid="name"`.
///
/// To be explicit, use [`css`] or [`text`]. When several visible elements
/// match, the step fails rather than picking one.
#[derive(Debug)]
#[must_use = "a page closes when it's dropped"]
pub struct Page {
    id: u64,
    driver: &'static Driver,
}

impl Page {
    /// Click an element: a button or link with this text, by default.
    #[track_caller]
    pub fn click(&self, target: impl Into<Target>) -> &Self {
        self.step("click", json!({ "target": target.into().0 }));
        self
    }

    /// Type into a field, replacing its value: the field with this label,
    /// by default.
    #[track_caller]
    pub fn fill(&self, field: impl Into<Target>, value: &str) -> &Self {
        self.step("fill", json!({ "target": field.into().0, "value": value }));
        self
    }

    /// Assert the page shows this text, exactly, waiting for it to appear.
    #[track_caller]
    pub fn assert_see(&self, text: &str) -> &Self {
        if self.step("see", json!({ "text": text })) != Value::Bool(true) {
            self.fail(&format!(
                "Expected to see {text:?}, but it didn't appear within {TIMEOUT:?}."
            ));
        }
        self
    }

    /// Assert the page doesn't show this text, waiting for it to disappear.
    #[track_caller]
    pub fn assert_dont_see(&self, text: &str) -> &Self {
        if self.step("dontSee", json!({ "text": text })) != Value::Bool(true) {
            self.fail(&format!(
                "Expected not to see {text:?}, but it was still visible after {TIMEOUT:?}."
            ));
        }
        self
    }

    /// The page's URL.
    ///
    /// # Panics
    ///
    /// Panics when the browser can't be reached.
    #[track_caller]
    pub fn url(&self) -> String {
        match self.call("url", json!({})) {
            Value::String(url) => url,
            _ => panic!("the browser didn't report the page's URL"),
        }
    }

    /// Run a step that waits for the page for up to the timeout.
    #[track_caller]
    fn step(&self, op: &str, mut arguments: Value) -> Value {
        arguments["timeout"] = millis(TIMEOUT).into();
        self.call(op, arguments)
    }

    #[track_caller]
    fn call(&self, op: &str, mut arguments: Value) -> Value {
        arguments["page"] = self.id.into();
        match self.driver.call(op, arguments, TIMEOUT + GRACE) {
            Ok(value) => value,
            Err(failure) => self.fail(failure.message()),
        }
    }

    /// Fail the test, saying where the page was.
    #[track_caller]
    fn fail(&self, message: &str) -> ! {
        match self.driver.call("url", json!({ "page": self.id }), GRACE) {
            Ok(Value::String(url)) => panic!("{message}\n  page: {url}"),
            _ => panic!("{message}"),
        }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        let _ = self.driver.call("close", json!({ "page": self.id }), GRACE);
    }
}

/// An element to find: a name, as [`Page`] describes, or one of [`css`] and
/// [`text`].
#[derive(Debug, Clone)]
pub struct Target(Value);

impl From<&str> for Target {
    fn from(name: &str) -> Self {
        Self(json!({ "guess": name }))
    }
}

impl From<&String> for Target {
    fn from(name: &String) -> Self {
        Self::from(name.as_str())
    }
}

impl From<String> for Target {
    fn from(name: String) -> Self {
        Self::from(name.as_str())
    }
}

/// The element matching a CSS selector.
pub fn css(selector: &str) -> Target {
    Target(json!({ "css": selector }))
}

/// The element whose text is exactly this, for text a name would read as CSS,
/// such as `text("Total: $12")`.
pub fn text(text: &str) -> Target {
    Target(json!({ "text": text }))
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

/// A browser test's server.
#[derive(Debug)]
struct BrowserTest {
    origin: String,
    /// Where the application's `node_modules` are, for its Playwright.
    base_path: PathBuf,
    /// The reserved address, until the first visit serves the application.
    listener: Mutex<Option<TcpListener>>,
    driver: &'static Driver,
}

impl BrowserTest {
    /// Serve the application, booting it first, unless it's already served.
    #[track_caller]
    fn serve(&self, application: &Application) {
        let Some(listener) = self.listener.lock().unwrap_or_else(PoisonError::into_inner).take() else {
            return;
        };

        let runtime = tokio::runtime::Handle::current();
        if let Err(error) = blocking(|| runtime.block_on(application.boot())) {
            panic!("The application failed to boot: {error}");
        }

        listener
            .set_nonblocking(true)
            .expect("the browser test's listener can be made non-blocking");
        let listener = tokio::net::TcpListener::from_std(listener).expect("the browser test's listener can be served");
        let service = application
            .router()
            .clone()
            .into_make_service_with_connect_info::<SocketAddr>();
        // It serves until the test's runtime shuts down.
        tokio::spawn(async move {
            let _ = axum::serve(listener, service).await;
        });
    }
}

/// What a test returns when it's skipped.
#[doc(hidden)]
pub trait __Skipped {
    fn skipped() -> Self;
}

impl __Skipped for () {
    fn skipped() -> Self {}
}

impl<E> __Skipped for Result<(), E> {
    fn skipped() -> Self {
        Ok(())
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
pub fn __run<T, F>(create: impl FnOnce() -> Application, test: impl FnOnce(Application) -> F) -> T
where
    T: __Skipped,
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
    let driver = match driver().and_then(|driver| launch(driver, &base_path).map(|()| driver)) {
        Ok(driver) => driver,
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
    let state = Arc::new(BrowserTest {
        origin,
        base_path,
        listener: Mutex::new(Some(listener)),
        driver,
    });
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        runtime.block_on(TEST.scope(state, test(application)))
    }));
    // Requests still running, such as an open event stream, are cut off.
    runtime.shutdown_timeout(SHUTDOWN_TIMEOUT);
    result.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn launch(driver: &Driver, base_path: &Path) -> Result<(), Failure> {
    let arguments = json!({ "basePath": base_path, "engine": ENGINE });
    driver.call("launch", arguments, LAUNCH_TIMEOUT).map(|_| ())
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
