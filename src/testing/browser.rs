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

mod driver;
#[cfg(unix)]
mod shared;

use std::cell::{Cell, RefCell};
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
use serde_json::{Map, Value, json};

use self::driver::{Driver, Failure, blocking, driver};
use crate::config::Config;
use crate::error::Error;
use crate::exceptions::{Handled, RecordReports};
use crate::foundation::Application;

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

        Page {
            test,
            url: url.to_owned(),
            options: Map::new(),
            id: Cell::new(None),
        }
    }
}

/// A page in the browser. Its steps wait for the page, such as for an
/// element to appear, and panic when it doesn't.
///
/// Steps that look for an element take a name, as a person would see it:
///
/// - `click` looks for a button or link with that text, then any element with
///   that text, then one with that `id` or `name`.
/// - `fill` and `attach` look for a field with that label, then that `id` or
///   `name`, then that placeholder.
/// - A name with characters such as `#`, `.`, `[` or `:` is read as CSS, and
///   `@name` finds `data-testid="name"`.
///
/// To be explicit, use [`css`] or [`text`]. When several visible elements
/// match, the step fails rather than picking one.
#[derive(Debug)]
#[must_use = "a page opens at its first step"]
pub struct Page {
    test: Arc<BrowserTest>,
    url: String,
    /// The browser window's options, such as its device.
    options: Map<String, Value>,
    /// The helper's number for the page, once it's open.
    id: Cell<Option<u64>>,
}

impl Page {
    /// Open the page as on a phone: a small, touch screen.
    #[track_caller]
    pub fn on_mobile(self) -> Self {
        self.option("on_mobile", "device", "mobile".into())
    }

    /// Open the page as on a laptop's large screen.
    #[track_caller]
    pub fn on_desktop(self) -> Self {
        self.option("on_desktop", "device", "desktop".into())
    }

    /// Open the page as on a device Playwright knows, by its name, such as
    /// `"iPhone 15"`, `"Pixel 7"` or `"iPad Pro 11"`: its screen, user agent
    /// and touch.
    #[track_caller]
    pub fn on_device(self, name: &str) -> Self {
        self.option("on_device", "device", name.into())
    }

    /// Open the page in a window of this size, in CSS pixels.
    #[track_caller]
    pub fn with_viewport(self, width: u32, height: u32) -> Self {
        self.option("with_viewport", "viewport", json!({ "width": width, "height": height }))
    }

    /// Open the page preferring a dark color scheme, as `prefers-color-scheme` reads.
    #[track_caller]
    pub fn in_dark_mode(self) -> Self {
        self.option("in_dark_mode", "colorScheme", "dark".into())
    }

    /// Open the page preferring a light color scheme.
    #[track_caller]
    pub fn in_light_mode(self) -> Self {
        self.option("in_light_mode", "colorScheme", "light".into())
    }

    /// Open the page with the browser in this locale, such as `"fr-FR"`:
    /// `navigator.language`, `Accept-Language` and number and date formats.
    #[track_caller]
    pub fn with_locale(self, locale: &str) -> Self {
        self.option("with_locale", "locale", locale.into())
    }

    /// Open the page with the browser in this timezone, such as
    /// `"America/Chicago"`.
    #[track_caller]
    pub fn with_timezone(self, timezone: &str) -> Self {
        self.option("with_timezone", "timezoneId", timezone.into())
    }

    /// Open the page with this user agent.
    #[track_caller]
    pub fn with_user_agent(self, user_agent: &str) -> Self {
        self.option("with_user_agent", "userAgent", user_agent.into())
    }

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

    /// Choose a file for a file input: the input with this label, by
    /// default. The path is relative to the application's base path.
    #[track_caller]
    pub fn attach(&self, field: impl Into<Target>, path: impl AsRef<Path>) -> &Self {
        let path = self.test.base_path.join(path);
        self.step("attach", json!({ "target": field.into().0, "files": [path] }));
        self
    }

    /// Assert the page shows this text, exactly, waiting for it to appear.
    #[track_caller]
    pub fn assert_see(&self, text: &str) -> &Self {
        if self.step("see", json!({ "text": text })) != Value::Bool(true) {
            self.fail(&format!(
                "Expected to see {text:?}, but it didn't appear within {:?}.",
                self.test.timeout
            ));
        }
        self
    }

    /// Assert the page doesn't show this text, waiting for it to disappear.
    #[track_caller]
    pub fn assert_dont_see(&self, text: &str) -> &Self {
        if self.step("dontSee", json!({ "text": text })) != Value::Bool(true) {
            self.fail(&format!(
                "Expected not to see {text:?}, but it was still visible after {:?}.",
                self.test.timeout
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

    #[track_caller]
    fn option(mut self, method: &str, name: &str, value: Value) -> Self {
        if self.id.get().is_some() {
            panic!("`{method}` should come before the page's first step, which opens it");
        }
        self.options.insert(name.to_owned(), value);
        self
    }

    /// The page's number, opening it on its first step.
    #[track_caller]
    fn id(&self) -> u64 {
        if let Some(id) = self.id.get() {
            return id;
        }

        let opened = self.test.driver.call(
            "open",
            json!({
                "browser": self.test.browser,
                "baseURL": self.test.origin,
                "options": self.options,
                "timeout": millis(self.test.timeout),
            }),
            LAUNCH_TIMEOUT,
        );
        let id = match opened {
            Ok(id) => id.as_u64().expect("the helper numbers pages"),
            Err(failure) => self.fail(failure.message()),
        };
        // Known before it loads, so it's closed even if loading fails.
        self.id.set(Some(id));
        self.call("goto", json!({ "url": self.url }));
        id
    }

    /// Run a step that waits for the page for up to the timeout.
    #[track_caller]
    fn step(&self, op: &str, mut arguments: Value) -> Value {
        arguments["timeout"] = millis(self.test.timeout).into();
        self.call(op, arguments)
    }

    #[track_caller]
    fn call(&self, op: &str, mut arguments: Value) -> Value {
        arguments["page"] = self.id().into();
        match self.test.driver.call(op, arguments, self.test.timeout + GRACE) {
            Ok(value) => value,
            Err(failure) => self.fail(failure.message()),
        }
    }

    /// Fail the test, saying where the page was, and what went wrong in the
    /// application meanwhile.
    #[track_caller]
    fn fail(&self, message: &str) -> ! {
        let mut message = message.to_owned();
        if let Some(id) = self.id.get()
            && let Ok(Value::String(url)) = self.test.driver.call("url", json!({ "page": id }), GRACE)
        {
            let _ = write!(message, "\n  page: {url}");
        }
        self.test.errors.describe(&mut message);
        panic!("{message}");
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        if let Some(id) = self.id.get() {
            let _ = self.test.driver.call("close", json!({ "page": id }), GRACE);
        }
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

/// A browser test: its server, and the browser its pages open in.
#[derive(Debug)]
struct BrowserTest {
    origin: String,
    /// Where the application's `node_modules` are, for its Playwright.
    base_path: PathBuf,
    /// The browser, as the helper launched it.
    browser: Value,
    timeout: Duration,
    /// The reserved address, until the first visit serves the application.
    listener: Mutex<Option<TcpListener>>,
    driver: &'static Driver,
    errors: Arc<Errors>,
}

impl BrowserTest {
    /// Serve the application, booting it first, unless it's already served.
    #[track_caller]
    fn serve(&self, application: &Application) {
        let Some(listener) = self.listener.lock().unwrap_or_else(PoisonError::into_inner).take() else {
            return;
        };
        check_vite(application.config());

        let runtime = tokio::runtime::Handle::current();
        if let Err(error) = blocking(|| runtime.block_on(application.boot())) {
            panic!("The application failed to boot: {error}");
        }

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
    /// List the errors, for a failure's message.
    fn describe(&self, message: &mut String) {
        let failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner);
        let reports = self.reports.0.lock().unwrap_or_else(PoisonError::into_inner);
        if failed.is_empty() && reports.is_empty() {
            return;
        }

        message.push_str("\n  the application reported:");
        for (request, error) in failed.iter() {
            let _ = write!(message, "\n    {request}: {error} ({})", error.type_name());
            for cause in error.chain().skip(1) {
                let _ = write!(message, "\n      caused by: {cause}");
            }
        }
        for error in reports.iter() {
            let _ = write!(message, "\n    {error} ({})", error.type_name());
        }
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

/// Fail when a crashed Vite left its hot file behind: pages would load no
/// scripts or styles, and fail in confusing ways.
#[track_caller]
fn check_vite(config: &Config) {
    let hot = config.app.public_path("hot");
    let Ok(url) = std::fs::read_to_string(&hot) else {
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
    let state = Arc::new(BrowserTest {
        origin,
        base_path,
        browser,
        timeout: settings.timeout,
        listener: Mutex::new(Some(listener)),
        driver,
        errors: Arc::default(),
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
