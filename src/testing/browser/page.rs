//! Pages, and the steps tests take on them.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use super::artifacts::display;
use super::target::Target;
use super::{BrowserTest, GRACE, LAUNCH_TIMEOUT, millis};
use crate::routing::{HandlerId, RouteHandler};
use crate::url::RouteParams;

/// A page in the browser. Its steps wait for the page, such as for an
/// element to appear, and panic at the test's line when it doesn't.
///
/// Steps that look for an element take a name, as a person would see it:
///
/// - `click` looks for a button or link with that text, then any element with
///   that text, then one with that `id` or `name`. `press` only looks for
///   buttons: with that text, then with that `id` or `name`.
/// - `fill` and the other field steps look for a field with that label, then
///   that `id` or `name`, then that placeholder.
/// - Assertions such as `assert_visible` look for that text, then that `id`
///   or `name`.
/// - A name with characters such as `#`, `.`, `[` or `:` is read as CSS, and
///   `@name` finds `data-testid="name"`.
///
/// To be explicit, use a [`Target`] such as [`css`](super::css) or
/// [`role`](super::role). When several visible elements match, the step
/// fails rather than picking one: narrow it down with [`within`](Page::within).
///
/// JavaScript errors fail the test at the next step: uncaught exceptions and
/// `console.error` lines, apart from failed requests, which are the
/// application's answers. Allow them with
/// [`allow_javascript_errors`](Page::allow_javascript_errors).
#[derive(Debug)]
#[must_use = "a page does nothing unless a step opens it"]
pub struct Page {
    tab: Arc<Tab>,
    /// The elements steps are scoped to, by `within`, outermost first.
    scope: Vec<Target>,
}

/// A browser tab, which closes once no [`Page`] for it is left.
#[derive(Debug)]
struct Tab {
    test: Arc<BrowserTest>,
    settings: Mutex<Settings>,
    /// The helper's number for the tab, once it's open.
    id: OnceLock<u64>,
    /// Whether a failure's screenshot was taken.
    captured: AtomicBool,
    /// The application's time the window's clock was last set to, in
    /// milliseconds since the epoch, or `None` for the system's. Shared by
    /// the window's tabs, as the clock is.
    clock: Arc<Mutex<Option<u64>>>,
}

#[derive(Debug, Default, Clone)]
struct Settings {
    /// Where the window's trace is saved as it closes.
    trace: Option<PathBuf>,
    /// Where the first step goes.
    url: String,
    /// The browser window's options, for the helper.
    options: Map<String, Value>,
    allow_javascript_errors: bool,
    /// Text of `console.error` lines to allow.
    allowed_console: Vec<String>,
}

impl Page {
    pub(super) fn new(test: Arc<BrowserTest>, url: &str) -> Self {
        let settings = Settings {
            url: url.to_owned(),
            ..Settings::default()
        };
        Self {
            tab: Arc::new(Tab {
                test,
                settings: Mutex::new(settings),
                id: OnceLock::new(),
                captured: AtomicBool::new(false),
                clock: Arc::default(),
            }),
            scope: Vec::new(),
        }
    }

    /// Open the page as on a phone: a small, touch screen.
    ///
    /// # Panics
    ///
    /// Panics after the page's first step, which opens it.
    #[track_caller]
    pub fn on_mobile(self) -> Self {
        self.option("on_mobile", "device", "mobile".into())
    }

    /// Open the page as on a laptop's large screen.
    ///
    /// # Panics
    ///
    /// Panics after the page's first step, which opens it.
    #[track_caller]
    pub fn on_desktop(self) -> Self {
        self.option("on_desktop", "device", "desktop".into())
    }

    /// Open the page as on a device Playwright knows, by its name, such as
    /// `"iPhone 15"`, `"Pixel 7"` or `"iPad Pro 11"`: its screen, user agent
    /// and touch.
    ///
    /// # Panics
    ///
    /// Panics after the page's first step, which opens it.
    #[track_caller]
    pub fn on_device(self, name: &str) -> Self {
        self.option("on_device", "device", name.into())
    }

    /// Open the page in a window of this size, in CSS pixels.
    ///
    /// # Panics
    ///
    /// Panics after the page's first step, which opens it.
    #[track_caller]
    pub fn with_viewport(self, width: u32, height: u32) -> Self {
        self.option("with_viewport", "viewport", json!({ "width": width, "height": height }))
    }

    /// Open the page preferring a dark color scheme, as `prefers-color-scheme` reads.
    ///
    /// # Panics
    ///
    /// Panics after the page's first step, which opens it.
    #[track_caller]
    pub fn in_dark_mode(self) -> Self {
        self.option("in_dark_mode", "colorScheme", "dark".into())
    }

    /// Open the page preferring a light color scheme.
    ///
    /// # Panics
    ///
    /// Panics after the page's first step, which opens it.
    #[track_caller]
    pub fn in_light_mode(self) -> Self {
        self.option("in_light_mode", "colorScheme", "light".into())
    }

    /// Open the page with the browser in this locale, such as `"fr-FR"`:
    /// `navigator.language`, `Accept-Language` and number and date formats.
    ///
    /// # Panics
    ///
    /// Panics after the page's first step, which opens it.
    #[track_caller]
    pub fn with_locale(self, locale: &str) -> Self {
        self.option("with_locale", "locale", locale.into())
    }

    /// Open the page with the browser in this timezone, such as
    /// `"America/Chicago"`.
    ///
    /// # Panics
    ///
    /// Panics after the page's first step, which opens it.
    #[track_caller]
    pub fn with_timezone(self, timezone: &str) -> Self {
        self.option("with_timezone", "timezoneId", timezone.into())
    }

    /// Open the page with this user agent.
    ///
    /// # Panics
    ///
    /// Panics after the page's first step, which opens it.
    #[track_caller]
    pub fn with_user_agent(self, user_agent: &str) -> Self {
        self.option("with_user_agent", "userAgent", user_agent.into())
    }

    /// Let the page reach another site, such as `"https://js.stripe.com"`:
    /// pages only reach the application and Vite, by default.
    ///
    /// # Panics
    ///
    /// Panics when the origin isn't an absolute URL, or after the page's first step.
    #[track_caller]
    pub fn allow_network(self, origin: &str) -> Self {
        if url::Url::parse(origin).is_err() {
            panic!("`allow_network` takes an origin, such as \"https://js.stripe.com\", not {origin:?}");
        }
        self.append("allow_network", "allowNetwork", origin.into())
    }

    /// Answer requests to URLs matching a glob, such as
    /// `"https://cdn.example.com/**"`, with this body: HTML, or JSON when
    /// it starts with `{` or `[`.
    ///
    /// # Panics
    ///
    /// Panics after the page's first step, which opens it.
    #[track_caller]
    pub fn fake_url(self, pattern: &str, body: &str) -> Self {
        let trimmed = body.trim_start();
        let content_type = if trimmed.starts_with('{') || trimmed.starts_with('[') {
            "application/json"
        } else {
            "text/html"
        };
        let fake = json!({ "url": pattern, "body": body, "contentType": content_type });
        self.append("fake_url", "fakes", fake)
    }

    /// Don't fail the test for the page's JavaScript errors.
    pub fn allow_javascript_errors(self) -> Self {
        self.tab.settings().allow_javascript_errors = true;
        self
    }

    /// Don't fail the test for `console.error` lines containing this text.
    pub fn allow_console(self, text: &str) -> Self {
        self.tab.settings().allowed_console.push(text.to_owned());
        self
    }

    /// Steps scoped to one element, such as a form or a dialog, for names
    /// that appear elsewhere on the page too. A name finds the element with
    /// that `id` or `name`.
    ///
    /// ```no_run
    /// # use laravel::testing::browser::{VisitsPages, css};
    /// # async fn test(app: laravel::Application) {
    /// let page = app.visit("/settings");
    ///
    /// page.within(css("#password")).fill("Password", "secret").press("Save");
    /// page.assert_see("Password updated");
    /// # }
    /// ```
    pub fn within(&self, target: impl Into<Target>) -> Self {
        let mut scope = self.scope.clone();
        scope.push(target.into());
        Self {
            tab: Arc::clone(&self.tab),
            scope,
        }
    }

    /// Open a URL in a new tab of the same window, with the same cookies
    /// and storage.
    ///
    /// # Panics
    ///
    /// Panics when the tab can't be opened, as any step does when it fails.
    #[track_caller]
    pub fn open_tab(&self, url: &str) -> Self {
        let test = &self.tab.test;
        let id = self.call("tab", json!({ "baseURL": test.origin }));
        let settings = Settings {
            url: url.to_owned(),
            ..self.tab.settings().clone()
        };
        let tab = Tab {
            test: Arc::clone(test),
            settings: Mutex::new(settings),
            id: OnceLock::from(id.as_u64().expect("the helper numbers pages")),
            captured: AtomicBool::new(false),
            clock: Arc::clone(&self.tab.clock),
        };
        let page = Self {
            tab: Arc::new(tab),
            scope: Vec::new(),
        };
        page.step("goto", &format!("open_tab {url:?}"), json!({ "url": url }));
        page
    }

    /// Go to another URL in this tab.
    ///
    /// # Panics
    ///
    /// Panics when the step fails.
    #[track_caller]
    pub fn navigate(&self, url: &str) -> &Self {
        self.step("goto", &format!("navigate {url:?}"), json!({ "url": url }))
    }

    /// Go back, as the browser's back button does.
    ///
    /// # Panics
    ///
    /// Panics when the step fails.
    #[track_caller]
    pub fn back(&self) -> &Self {
        self.step("back", "back", json!({}))
    }

    /// Go forward, as the browser's forward button does.
    ///
    /// # Panics
    ///
    /// Panics when the step fails.
    #[track_caller]
    pub fn forward(&self) -> &Self {
        self.step("forward", "forward", json!({}))
    }

    /// Reload the page.
    ///
    /// # Panics
    ///
    /// Panics when the step fails.
    #[track_caller]
    pub fn refresh(&self) -> &Self {
        self.step("reload", "refresh", json!({}))
    }

    /// Click an element: a button or link with this text, by default.
    ///
    /// # Panics
    ///
    /// Panics when no element matches, or the step fails.
    #[track_caller]
    pub fn click(&self, target: impl Into<Target>) -> &Self {
        let target = target.into();
        self.step("click", &format!("click {target}"), json!({ "target": target.json() }))
    }

    /// Press a button with this text, by default.
    ///
    /// # Panics
    ///
    /// Panics when no element matches, or the step fails.
    #[track_caller]
    pub fn press(&self, button: impl Into<Target>) -> &Self {
        let button = button.into();
        self.step("press", &format!("press {button}"), json!({ "target": button.json() }))
    }

    /// Move the mouse over an element, as `click` finds it.
    ///
    /// # Panics
    ///
    /// Panics when no element matches, or the step fails.
    #[track_caller]
    pub fn hover(&self, target: impl Into<Target>) -> &Self {
        let target = target.into();
        self.step("hover", &format!("hover {target}"), json!({ "target": target.json() }))
    }

    /// Type into a field, replacing its value.
    ///
    /// # Panics
    ///
    /// Panics when no element matches, or the step fails.
    #[track_caller]
    pub fn fill(&self, field: impl Into<Target>, value: &str) -> &Self {
        let field = field.into();
        self.step(
            "fill",
            &format!("fill {field} {value:?}"),
            json!({ "target": field.json(), "value": value }),
        )
    }

    /// Empty a field.
    ///
    /// # Panics
    ///
    /// Panics when no element matches, or the step fails.
    #[track_caller]
    pub fn clear(&self, field: impl Into<Target>) -> &Self {
        let field = field.into();
        self.step(
            "fill",
            &format!("clear {field}"),
            json!({ "target": field.json(), "value": "" }),
        )
    }

    /// Choose an option of a select, by its value or its text.
    ///
    /// # Panics
    ///
    /// Panics when no element matches, or the step fails.
    #[track_caller]
    pub fn select(&self, field: impl Into<Target>, option: &str) -> &Self {
        let field = field.into();
        self.step(
            "select",
            &format!("select {field} {option:?}"),
            json!({ "target": field.json(), "option": option }),
        )
    }

    /// Check a checkbox.
    ///
    /// # Panics
    ///
    /// Panics when no element matches, or the step fails.
    #[track_caller]
    pub fn check(&self, field: impl Into<Target>) -> &Self {
        let field = field.into();
        self.step(
            "check",
            &format!("check {field}"),
            json!({ "target": field.json(), "checked": true }),
        )
    }

    /// Uncheck a checkbox.
    ///
    /// # Panics
    ///
    /// Panics when no element matches, or the step fails.
    #[track_caller]
    pub fn uncheck(&self, field: impl Into<Target>) -> &Self {
        let field = field.into();
        self.step(
            "check",
            &format!("uncheck {field}"),
            json!({ "target": field.json(), "checked": false }),
        )
    }

    /// Choose a radio button: the one in the group `name` with this value,
    /// or labelled with it.
    ///
    /// # Panics
    ///
    /// Panics when no element matches, or the step fails.
    #[track_caller]
    pub fn radio(&self, name: &str, value: &str) -> &Self {
        self.step(
            "radio",
            &format!("radio {name:?} {value:?}"),
            json!({ "name": name, "value": value }),
        )
    }

    /// Choose a file for a file input. The path is relative to the
    /// application's base path.
    ///
    /// # Panics
    ///
    /// Panics when no element matches, or the step fails.
    #[track_caller]
    pub fn attach(&self, field: impl Into<Target>, path: impl AsRef<Path>) -> &Self {
        let (field, path) = (field.into(), path.as_ref());
        let title = format!("attach {field} {:?}", path.display().to_string());
        let path = self.tab.test.base_path.join(path);
        self.step("attach", &title, json!({ "target": field.json(), "files": [path] }))
    }

    /// Press keys in a field, such as `"Enter"` or `"Control+A"`, as
    /// Playwright names them.
    ///
    /// # Panics
    ///
    /// Panics when no element matches, or the step fails.
    #[track_caller]
    pub fn keys(&self, field: impl Into<Target>, keys: &str) -> &Self {
        let field = field.into();
        self.step(
            "keys",
            &format!("keys {field} {keys:?}"),
            json!({ "target": field.json(), "keys": keys }),
        )
    }

    /// Assert the page shows this text, exactly, waiting for it to appear.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn assert_see(&self, text: &str) -> &Self {
        self.expect("see", &format!("assert_see {text:?}"), json!({ "text": text }), |_| {
            format!("expected to see {text:?}{}, but it didn't appear", self.scoped())
        })
    }

    /// Assert the page doesn't show this text, waiting for it to disappear.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn assert_dont_see(&self, text: &str) -> &Self {
        self.expect(
            "dontSee",
            &format!("assert_dont_see {text:?}"),
            json!({ "text": text }),
            |_| {
                format!(
                    "expected not to see {text:?}{}, but it was still visible",
                    self.scoped()
                )
            },
        )
    }

    /// Assert an element is visible, waiting for it to appear.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn assert_visible(&self, target: impl Into<Target>) -> &Self {
        let target = target.into();
        self.expect(
            "visible",
            &format!("assert_visible {target}"),
            json!({ "target": target.json() }),
            |_| format!("expected {} to be visible, but it wasn't", self.subject(&target)),
        )
    }

    /// Assert no element like this is visible, waiting for it to disappear.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn assert_missing(&self, target: impl Into<Target>) -> &Self {
        let target = target.into();
        self.expect(
            "missing",
            &format!("assert_missing {target}"),
            json!({ "target": target.json() }),
            |_| format!("expected {} to be missing, but it was visible", self.subject(&target)),
        )
    }

    /// Assert how many elements like this are visible.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn assert_count(&self, target: impl Into<Target>, count: usize) -> &Self {
        let target = target.into();
        self.expect(
            "count",
            &format!("assert_count {target} {count}"),
            json!({ "target": target.json(), "count": count }),
            |actual| format!("expected {count} of {}, but there were {actual}", self.subject(&target)),
        )
    }

    /// Assert a field's value.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn assert_value(&self, field: impl Into<Target>, value: &str) -> &Self {
        let field = field.into();
        self.expect(
            "value",
            &format!("assert_value {field} {value:?}"),
            json!({ "target": field.json(), "value": value }),
            |actual| {
                format!(
                    "expected {} to have the value {value:?}, but it had {actual}",
                    self.subject(&field)
                )
            },
        )
    }

    /// Assert a checkbox or radio button is checked.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn assert_checked(&self, field: impl Into<Target>) -> &Self {
        let field = field.into();
        self.expect(
            "checked",
            &format!("assert_checked {field}"),
            json!({ "target": field.json(), "checked": true }),
            |_| format!("expected {} to be checked, but it wasn't", self.subject(&field)),
        )
    }

    /// Assert a checkbox or radio button isn't checked.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn assert_not_checked(&self, field: impl Into<Target>) -> &Self {
        let field = field.into();
        self.expect(
            "checked",
            &format!("assert_not_checked {field}"),
            json!({ "target": field.json(), "checked": false }),
            |_| format!("expected {} not to be checked, but it was", self.subject(&field)),
        )
    }

    /// Assert a button or field is enabled.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn assert_enabled(&self, target: impl Into<Target>) -> &Self {
        let target = target.into();
        self.expect(
            "enabled",
            &format!("assert_enabled {target}"),
            json!({ "target": target.json(), "enabled": true }),
            |_| format!("expected {} to be enabled, but it was disabled", self.subject(&target)),
        )
    }

    /// Assert a button or field is disabled.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn assert_disabled(&self, target: impl Into<Target>) -> &Self {
        let target = target.into();
        self.expect(
            "enabled",
            &format!("assert_disabled {target}"),
            json!({ "target": target.json(), "enabled": false }),
            |_| format!("expected {} to be disabled, but it was enabled", self.subject(&target)),
        )
    }

    /// Assert the page's URL, absolute or relative to the application's,
    /// waiting for a navigation in progress.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn assert_url_is(&self, url: &str) -> &Self {
        // Relative to the application, wherever the page is.
        let absolute = url::Url::parse(&self.tab.test.origin)
            .and_then(|origin| origin.join(url))
            .map_or_else(|_| url.to_owned(), String::from);
        self.expect(
            "url",
            &format!("assert_url_is {url:?}"),
            json!({ "url": absolute }),
            |actual| format!("expected the page's URL to be {url:?}, but it was {actual}"),
        )
    }

    /// Assert the page's path, such as `/orders/1`.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn assert_path_is(&self, path: &str) -> &Self {
        self.expect(
            "path",
            &format!("assert_path_is {path:?}"),
            json!({ "path": path }),
            |actual| format!("expected the page's path to be {path:?}, but it was {actual}"),
        )
    }

    /// Assert the page is the route a handler handles, with these
    /// parameters, as [`url::route`](crate::url::route) builds its URL.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails, or the handler doesn't handle
    /// exactly one route.
    #[track_caller]
    pub fn assert_route<H, T>(&self, handler: H, parameters: impl RouteParams) -> &Self
    where
        H: RouteHandler<T>,
    {
        let test = &self.tab.test;
        match test
            .application
            .routes()
            .destination(HandlerId::of(handler), parameters.into_params(), &test.origin)
        {
            Ok(expected) => self.assert_url_is(&format!("{}{}", expected.root, expected.path)),
            Err(error) => panic!("{error}"),
        }
    }

    /// Assert a value in the page's query string.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn assert_query_string_has(&self, name: &str, value: &str) -> &Self {
        self.expect(
            "query",
            &format!("assert_query_string_has {name:?} {value:?}"),
            json!({ "name": name, "value": value }),
            |actual| {
                let actual = if actual.is_null() {
                    "missing".to_owned()
                } else {
                    actual.to_string()
                };
                format!("expected the query string's {name:?} to be {value:?}, but it was {actual}")
            },
        )
    }

    /// Assert the page's query string doesn't have a value.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn assert_query_string_missing(&self, name: &str) -> &Self {
        self.expect(
            "queryMissing",
            &format!("assert_query_string_missing {name:?}"),
            json!({ "name": name }),
            |actual| format!("expected the query string to have no {name:?}, but it was {actual}"),
        )
    }

    /// Assert the page's title.
    ///
    /// # Panics
    ///
    /// Panics when the assertion fails.
    #[track_caller]
    pub fn assert_title(&self, title: &str) -> &Self {
        self.expect(
            "title",
            &format!("assert_title {title:?}"),
            json!({ "title": title }),
            |actual| format!("expected the page's title to be {title:?}, but it was {actual}"),
        )
    }

    /// The page's URL.
    ///
    /// # Panics
    ///
    /// Panics when the browser can't be reached.
    #[track_caller]
    pub fn url(&self) -> String {
        self.read("url", json!({}))
    }

    /// An element's text, as the page shows it.
    ///
    /// # Panics
    ///
    /// Panics when no element matches, or the browser can't be reached.
    #[track_caller]
    pub fn text(&self, target: impl Into<Target>) -> String {
        self.read("text", json!({ "target": target.into().json() }))
    }

    /// A field's value.
    ///
    /// # Panics
    ///
    /// Panics when no element matches, or the browser can't be reached.
    #[track_caller]
    pub fn value(&self, field: impl Into<Target>) -> String {
        self.read("value", json!({ "target": field.into().json() }))
    }

    /// Evaluate a JavaScript expression in the page, such as
    /// `"document.title"` or `"localStorage.getItem('theme')"`, and return
    /// its value. A promise is awaited.
    ///
    /// # Panics
    ///
    /// Panics when the expression fails, or its value doesn't fit `T`.
    #[track_caller]
    pub fn script<T: DeserializeOwned>(&self, expression: &str) -> T {
        self.read("script", json!({ "expression": expression }))
    }

    /// Save a screenshot of the whole page as `<name>.png`, in the test's
    /// `target/browser-tests` directory.
    ///
    /// # Panics
    ///
    /// Panics when the directory can't be created, or the browser can't
    /// take the screenshot.
    #[track_caller]
    pub fn screenshot(&self, name: &str) -> &Self {
        let Some(path) = self.tab.test.artifacts.screenshot(name) else {
            panic!("The screenshot's directory can't be created");
        };
        self.call("screenshot", json!({ "path": path }));
        self
    }

    /// Pause the test in Playwright's inspector, to look around the page
    /// and step through the test. It needs the browser's window:
    /// `config.browser.headed`.
    ///
    /// # Panics
    ///
    /// Panics without the browser's window.
    #[track_caller]
    pub fn pause(&self) -> &Self {
        let test = &self.tab.test;
        if !test.headed {
            panic!("`pause` needs the browser's window: set `config.browser.headed = true` in the test's factory");
        }
        let id = self.id();
        if let Err(failure) = test.driver.call("pause", json!({ "page": id }), PAUSE_TIMEOUT) {
            self.fail(failure.message());
        }
        self
    }

    #[track_caller]
    fn option(self, method: &str, name: &str, value: Value) -> Self {
        if self.tab.id.get().is_some() {
            panic!("`{method}` should come before the page's first step, which opens it");
        }
        self.tab.settings().options.insert(name.to_owned(), value);
        self
    }

    /// Add to an option that's a list.
    #[track_caller]
    fn append(self, method: &str, name: &str, value: Value) -> Self {
        let mut values = match self.tab.settings().options.get(name) {
            Some(Value::Array(values)) => values.clone(),
            _ => Vec::new(),
        };
        values.push(value);
        self.option(method, name, values.into())
    }

    /// Run a step, then check the page had no JavaScript errors.
    #[track_caller]
    fn step(&self, op: &str, title: &str, mut arguments: Value) -> &Self {
        locate(&mut arguments, title);
        // Inertia visits are counted from the last action.
        arguments["action"] = true.into();
        arguments["scope"] = self.scope_json();
        arguments["timeout"] = millis(self.tab.test.timeout).into();
        self.call(op, arguments);
        self.check_javascript();
        self
    }

    /// Run an assertion, failing with the message for the value it found.
    #[track_caller]
    fn expect(
        &self,
        assertion: &str,
        title: &str,
        mut arguments: Value,
        message: impl FnOnce(&Value) -> String,
    ) -> &Self {
        locate(&mut arguments, title);
        arguments["assertion"] = assertion.into();
        arguments["scope"] = self.scope_json();
        arguments["timeout"] = millis(self.tab.test.timeout).into();
        let result = self.call("assert", arguments);

        if result.get("ok") != Some(&Value::Bool(true)) {
            let message = match result.get("failure").and_then(Value::as_str) {
                Some(failure) => failure.to_owned(),
                None => format!(
                    "{} within {:?}.",
                    message(result.get("actual").unwrap_or(&Value::Null)),
                    self.tab.test.timeout
                ),
            };
            self.fail(&message);
        }
        self.check_javascript();
        self
    }

    /// Read a value from the page.
    #[track_caller]
    pub(super) fn read<T: DeserializeOwned>(&self, op: &str, mut arguments: Value) -> T {
        arguments["scope"] = self.scope_json();
        arguments["timeout"] = millis(self.tab.test.timeout).into();
        let value = self.call(op, arguments);
        match serde_json::from_value(value) {
            Ok(value) => value,
            Err(error) => self.fail(&format!("the page's value doesn't fit the type asked for: {error}")),
        }
    }

    fn scope_json(&self) -> Value {
        self.scope.iter().map(|target| target.json().clone()).collect()
    }

    /// An element as a message names it, with where steps are scoped to.
    fn subject(&self, target: &Target) -> String {
        format!("{target}{}", self.scoped())
    }

    /// Where steps are scoped to, for messages.
    fn scoped(&self) -> String {
        self.scope.iter().fold(String::new(), |mut scoped, target| {
            let _ = write!(scoped, " within {target}");
            scoped
        })
    }

    /// The tab's number, opening it on its first step.
    #[track_caller]
    fn id(&self) -> u64 {
        if let Some(id) = self.tab.id.get() {
            return *id;
        }

        let test = &self.tab.test;
        let trace = test.artifacts.trace();
        let time = test.stopped_at();
        *self.tab.clock.lock().unwrap_or_else(PoisonError::into_inner) = time;
        let (url, options) = {
            let mut settings = self.tab.settings();
            settings.trace.clone_from(&trace);
            (settings.url.clone(), settings.options.clone())
        };
        let opened = test.driver.call(
            "open",
            json!({
                "browser": test.browser,
                "baseURL": test.origin,
                "options": options,
                "timeout": millis(test.timeout),
                "trace": trace,
                "title": test.name,
                "time": time,
            }),
            LAUNCH_TIMEOUT,
        );
        let id = match opened {
            Ok(id) => id.as_u64().expect("the helper numbers pages"),
            Err(failure) => self.fail(failure.message()),
        };
        // Known before it loads, so it's closed even if loading fails.
        let id = *self.tab.id.get_or_init(|| id);
        let mut goto = json!({ "url": url, "timeout": millis(test.timeout) });
        locate(&mut goto, &format!("visit {url:?}"));
        self.call("goto", goto);
        self.check_javascript();
        id
    }

    #[track_caller]
    fn call(&self, op: &str, mut arguments: Value) -> Value {
        let id = self.id();
        self.follow_clock(id);
        arguments["page"] = id.into();
        let test = &self.tab.test;
        match test.driver.call(op, arguments, test.timeout + GRACE) {
            Ok(value) => value,
            Err(failure) => self.fail(failure.message()),
        }
    }

    /// Move the window's clock to the application's, when the test has
    /// traveled since the window last heard: `Date` in the page then agrees
    /// with the server. Timers keep running, as the server's work does.
    #[track_caller]
    fn follow_clock(&self, id: u64) {
        let test = &self.tab.test;
        let time = test.stopped_at();
        {
            let mut clock = self.tab.clock.lock().unwrap_or_else(PoisonError::into_inner);
            if *clock == time {
                return;
            }
            *clock = time;
        }
        if let Err(failure) = test.driver.call("clock", json!({ "page": id, "time": time }), GRACE) {
            self.fail(failure.message());
        }
    }

    /// Fail the test for JavaScript errors since the last step.
    #[track_caller]
    fn check_javascript(&self) {
        if let Some(errors) = self.tab.javascript_errors() {
            self.fail(&errors);
        }
    }

    /// Fail the test, saying where the page was, and what went wrong in the
    /// application meanwhile.
    #[track_caller]
    pub(super) fn fail(&self, message: &str) -> ! {
        let mut message = message.to_owned();
        self.tab.describe(&mut message);
        panic!("{message}");
    }
}

/// How long the inspector may keep a test paused.
const PAUSE_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

/// Mark where the test took a step, for its trace and messages: the test's
/// line, and the step as the test wrote it, such as `uncheck "Remember me"`.
#[track_caller]
fn locate(arguments: &mut Value, title: &str) {
    let at = std::panic::Location::caller();
    // Absolute, so the trace viewer can show the test's source.
    let file = std::env::current_dir().map_or_else(|_| at.file().into(), |directory| directory.join(at.file()));
    arguments["at"] = json!({ "file": file, "line": at.line(), "column": at.column() });
    arguments["step"] = title.into();
}

impl Tab {
    /// Add what a failure's message says about the tab: where it was, its
    /// recent console lines, what the application reported meanwhile, and
    /// the screenshot and trace it leaves.
    fn describe(&self, message: &mut String) {
        let test = &self.test;
        if let Some(&id) = self.id.get() {
            if let Ok(Value::String(url)) = test.driver.call("url", json!({ "page": id }), GRACE) {
                let _ = write!(message, "\n  page: {url}");
            }
            if let Ok(Value::Array(lines)) = test.driver.call("console", json!({ "page": id }), GRACE)
                && !lines.is_empty()
            {
                message.push_str("\n  console:");
                for line in lines.iter().filter_map(Value::as_str) {
                    let _ = write!(message, "\n    {line}");
                }
            }
        }
        test.errors.describe(message);
        if let Some(screenshot) = self.capture() {
            let _ = write!(message, "\n  screenshot: {}", display(&screenshot));
        }
        if let Some(trace) = &self.settings().trace {
            let _ = write!(message, "\n  trace: {}", display(trace));
        }
    }

    /// Take a failure's screenshot of the tab, once.
    fn capture(&self) -> Option<PathBuf> {
        let id = self.id.get()?;
        if self.captured.swap(true, Ordering::Relaxed) {
            return None;
        }
        let path = self.test.artifacts.failure()?;
        let taken = self
            .test
            .driver
            .call("screenshot", json!({ "page": id, "path": path }), GRACE);
        taken.is_ok().then_some(path)
    }

    fn settings(&self) -> MutexGuard<'_, Settings> {
        self.settings.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The JavaScript errors since they were last read, as a failure's
    /// message, unless they're allowed.
    fn javascript_errors(&self) -> Option<String> {
        let id = self.id.get()?;
        let errors = self.test.driver.call("errors", json!({ "page": id }), GRACE).ok()?;
        let settings = self.settings();
        if settings.allow_javascript_errors {
            return None;
        }

        let errors: Vec<&str> = errors
            .as_array()?
            .iter()
            .filter_map(Value::as_str)
            .filter(|error| {
                !settings
                    .allowed_console
                    .iter()
                    .any(|allowed| error.contains(allowed.as_str()))
            })
            .collect();
        if errors.is_empty() {
            return None;
        }

        let mut message = "The page had JavaScript errors:".to_owned();
        for error in errors {
            let _ = write!(message, "\n    {error}");
        }
        message.push_str("\n  Allow them with `.allow_javascript_errors()` or `.allow_console(\"…\")`.");
        Some(message)
    }
}

impl Drop for Tab {
    fn drop(&mut self) {
        let Some(&id) = self.id.get() else {
            return;
        };
        // Errors after the last step still fail the test. A test failing
        // otherwise, such as by `assert_eq!`, gets the page's screenshot.
        let failure = if std::thread::panicking() {
            self.capture();
            None
        } else {
            // Described while the tab is still open.
            self.javascript_errors().map(|errors| {
                let mut message = format!("{errors}\n  They happened after the page's last step.");
                self.describe(&mut message);
                message
            })
        };
        let _ = self.test.driver.call("close", json!({ "page": id }), GRACE);
        if let Some(message) = failure {
            panic!("{message}");
        }
    }
}
