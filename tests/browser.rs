//! Browser tests: serving the test's application to a real browser, and the
//! steps pages take. They skip without Playwright: run `npm install` and
//! `npx playwright install chromium` in the framework's directory first.
//! Static pages they visit are in `tests/fixtures/browser/public`.

mod diagnostics;
mod inertia;
mod pages;

use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::time::Duration;

use laravel::config::Env;
use laravel::config::browser::Trace;
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
use laravel::foundation::ApplicationBuilder;
use laravel::http::middleware::ValidateSignature;
use laravel::http::sse::{Event, EventStream};
use laravel::http::{Html, Json, StatusCode};
use laravel::routing::Router;
use laravel::stream::{self, StreamExt};
use laravel::testing::browser::{__run, VisitsPages, css, text};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel::{Application, Redirect, Request, Response};
use serde_json::{Value, json};

fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_env(Env::from_iter([("APP_ENV", "testing"), ("APP_DEBUG", "true")]))
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.app.base_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/browser");
            config.session.driver = Driver::Array;
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/", home);
                route.get("/greet", greet_form);
                route.post("/greet", greet);
                route.get("/later", later);
                route.get("/today", today);
                route.get("/settings", settings);
                route
                    .get("/invitation", invitation)
                    .middleware(ValidateSignature::new());
                route.get("/live", live);
                route.get("/events", events);
                route.get("/screen", screen);
                route.get("/scripts", scripts);
                route.get("/notes", notes_form);
                route.post("/notes", upload_notes);
                route.get("/checkout", checkout);
                route.get("/orders/{order}", order);
                route.get("/dashboard", dashboard);
                route.get("/users", users);
                route.post("/dashboard", save_dashboard);
                route.get("/comments", comments);
                route.get("/leave", leave);
                route.get("/syncing", syncing);
            });
        })
}

fn app() -> Application {
    configure().create()
}

/// An application that keeps the trace of every browser window.
fn traced() -> Application {
    configure()
        .with_config(|config, _| config.browser.trace = Trace::On)
        .create()
}

/// An application whose browser steps give up quickly, for tests of failures.
fn impatient() -> Application {
    configure()
        .with_config(|config, _| config.browser.timeout = Duration::from_millis(300))
        .create()
}

fn page(body: &str) -> Html {
    Html::raw(format!(
        r#"<!DOCTYPE html><html><head><meta name="viewport" content="width=device-width"></head><body>{body}</body></html>"#
    ))
}

async fn home() -> Html {
    page(r#"<h1>Welcome</h1><a href="/greet">Say hello</a>"#)
}

async fn greet_form() -> Html {
    page(
        r#"<form method="post" action="/greet">
            <label for="name">Your name</label><input id="name" name="name">
            <button>Greet</button>
        </form>"#,
    )
}

async fn greet(request: Request) -> String {
    format!("Hello, {}!", request.string("name").unwrap_or_default())
}

async fn later() -> Html {
    page(
        r#"<p>Loading…</p>
        <script>
            setTimeout(() => {
                document.querySelector('p').textContent = 'Loaded';
                const button = document.createElement('button');
                button.textContent = 'Continue';
                button.onclick = () => button.textContent = 'Continued';
                document.body.append(button);
            }, 300);
        </script>"#,
    )
}

async fn today() -> Html {
    page(&format!("<p>The year is {}</p>", laravel::now().year()))
}

async fn settings() -> Html {
    page(
        r#"<section><h2>Profile</h2><button id="profile">Save</button></section>
        <section><h2>Password</h2><button id="password" onclick="this.textContent = 'Saved'">Save</button></section>
        <p>Total: $12</p>"#,
    )
}

async fn invitation() -> Html {
    page("<p>Join the team</p>")
}

async fn live() -> Html {
    page(
        r#"<p id="status">Connecting</p>
        <script>
            new EventSource('/events').onmessage = (event) => document.getElementById('status').textContent = event.data;
        </script>"#,
    )
}

/// A stream that never ends, as a live feed doesn't.
async fn events() -> EventStream {
    EventStream::new(stream::iter([Event::message("Connected")]).chain(stream::once(std::future::pending())))
}

async fn screen() -> Html {
    page(
        r#"<p id="screen"></p>
        <script>
            document.getElementById('screen').textContent = [
                `width ${innerWidth}`,
                matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light',
                navigator.language,
                Intl.DateTimeFormat().resolvedOptions().timeZone,
                navigator.userAgent.includes('iPhone') ? 'iPhone' : 'not an iPhone',
            ].join(', ');
        </script>"#,
    )
}

async fn scripts() -> Html {
    page(r#"<p id="greeting"></p><script src="/greeting.js"></script>"#)
}

async fn notes_form() -> Html {
    page(
        r#"<form method="post" action="/notes" enctype="multipart/form-data">
            <label for="notes">Your notes</label><input type="file" id="notes" name="notes" hidden>
            <button>Upload</button>
        </form>"#,
    )
}

async fn upload_notes(request: Request) -> String {
    match request.file("notes") {
        Some(file) => format!("Uploaded {} ({} bytes)", file.client_name(), file.size()),
        None => "Nothing uploaded".to_owned(),
    }
}

async fn checkout() -> laravel::Result<Html> {
    Err(anyhow::anyhow!("connection refused")
        .context("the payment gateway timed out")
        .into())
}

/// The partial reload `inertia.html` makes, as an Inertia page answers it.
async fn dashboard() -> Json<Value> {
    Json(json!({
        "component": "Dashboard",
        "props": { "stats": 2 },
        "url": "/inertia.html",
        "version": "1",
    }))
}

/// A partial reload the server answers slowly.
async fn users() -> Json<Value> {
    tokio::time::sleep(Duration::from_millis(500)).await;
    Json(json!({
        "component": "Dashboard",
        "props": { "user": "Abigail" },
        "url": "/inertia.html",
        "version": "1",
    }))
}

/// A form post, redirected to the page, as Laravel answers one.
async fn save_dashboard() -> Redirect {
    Redirect::to("/dashboard")
}

/// A redirect to a URL with a fragment, as inertia-omega answers an Inertia
/// request for one: a 409 the client follows with a visit.
async fn comments() -> Response {
    Response::new((StatusCode::CONFLICT, [("x-inertia-redirect", "/dashboard#comments")]))
}

/// An external redirect, as inertia-omega answers an Inertia request for one:
/// a 409 with the absolute location.
async fn leave() -> Response {
    let location = laravel::url::to("/elements.html");
    Response::new((StatusCode::CONFLICT, [("x-inertia-location", location)]))
}

/// A page that reports an error, with its cause, and still renders.
async fn syncing() -> Html {
    laravel::report(anyhow::anyhow!("the warehouse is closed").context("the stock sync failed"));
    page("<p>Synced</p>")
}

async fn order(request: Request) -> String {
    format!("Order {}", request.route("order").unwrap_or_default())
}

/// The message a step panicked with.
fn failure(step: impl FnOnce()) -> String {
    panic_message(&*std::panic::catch_unwind(AssertUnwindSafe(step)).expect_err("the step should fail"))
}

/// A panic's message, as `panic!` formatted it.
fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| panic.downcast_ref::<&str>().map(|message| (*message).to_owned()))
        .unwrap_or_default()
}

#[laravel::test(browser, app = app)]
async fn pages_load_and_links_navigate(app: Application) {
    let page = app.visit("/");
    page.assert_see("Welcome").click("Say hello").assert_see("Your name");

    assert_eq!(page.url(), format!("{}/greet", app.config().app.url));
}

#[laravel::test(browser, app = app)]
async fn forms_submit_with_the_session_and_forgery_protection(app: Application) {
    app.visit("/greet")
        .fill("Your name", "Taylor")
        .click("Greet")
        .assert_see("Hello, Taylor!");
}

#[laravel::test(browser, app = app)]
async fn steps_wait_for_the_page(app: Application) {
    app.visit("/later")
        .assert_see("Loaded")
        .assert_dont_see("Loading")
        .click("Continue")
        .assert_see("Continued");
}

#[laravel::test(browser, app = app)]
async fn the_browser_sees_the_tests_time(app: Application) {
    app.travel_to("2030-06-01T12:00:00Z".parse::<Timestamp>().unwrap());

    app.visit("/today").assert_see("The year is 2030");
}

#[laravel::test(browser, app = app)]
async fn the_browsers_clock_follows_the_tests(app: Application) {
    app.travel_to("2030-06-01T12:00:00Z".parse::<Timestamp>().unwrap());
    let page = app.visit("/clock.html");
    page.assert_see("Year 2030").assert_see("Timers run");

    app.travel_to("2031-01-01T00:00:00Z".parse::<Timestamp>().unwrap());
    page.click("Show the year").assert_see("Year 2031");

    app.travel_back();
    let year = Timestamp::now().to_zoned(TimeZone::UTC).year();
    page.click("Show the year").assert_see(&format!("Year {year}"));
}

#[laravel::test(browser, app = app)]
async fn tabs_of_a_window_share_its_clock(app: Application) {
    let page = app.visit("/clock.html");
    page.assert_see("Year");
    let other = page.open_tab("/clock.html");

    app.travel_to("2031-01-01T00:00:00Z".parse::<Timestamp>().unwrap());
    other.click("Show the year").assert_see("Year 2031");

    // The window's clock moved through `other`, so `page` must move it back.
    app.travel_back();
    let year = Timestamp::now().to_zoned(TimeZone::UTC).year();
    page.click("Show the year").assert_see(&format!("Year {year}"));
}

#[laravel::test(browser, app = app)]
async fn urls_signed_in_the_test_open_in_the_browser(app: Application) {
    let url = laravel::url::signed_route(invitation, ()).unwrap();

    app.visit(&url).assert_see("Join the team");
}

#[laravel::test(browser, app = app)]
async fn explicit_targets_skip_guessing(app: Application) {
    app.visit("/settings")
        .click(css("#password"))
        .assert_see("Saved")
        .assert_see("Total: $12");

    let message = failure(|| {
        app.visit("/settings").click("Total: $12");
    });
    assert!(
        message.contains("was read as CSS: use `text(\"Total: $12\")`"),
        "{message}"
    );

    app.visit("/settings").click(text("Total: $12"));
}

#[laravel::test(browser, app = app)]
async fn ambiguous_names_fail_with_their_matches(app: Application) {
    let page = app.visit("/settings");

    let message = failure(|| {
        page.click("Save");
    });

    assert!(
        message.contains("2 elements match a button or link named \"Save\""),
        "{message}"
    );
    assert!(message.contains(r#"<button id="profile">Save"#), "{message}");
    assert!(message.contains("page: http://127.0.0.1:"), "{message}");
}

#[laravel::test(browser, app = app)]
async fn tests_end_while_pages_hold_streams_open(app: Application) {
    app.visit("/live").assert_see("Connected");
}

#[test]
fn a_failing_factory_leaves_later_applications_alone() {
    let failed = std::panic::catch_unwind(|| {
        __run("factory_test", || panic!("the factory failed"), |_app| async {});
    });

    assert!(failed.is_err());
    assert_eq!(app().config().app.url, "http://localhost");
}

#[laravel::test(browser, app = app)]
async fn pages_open_with_their_options(app: Application) {
    app.visit("/screen")
        .on_mobile()
        .in_dark_mode()
        .with_locale("fr-FR")
        .with_timezone("Asia/Tokyo")
        .assert_see("width 375, dark, fr-FR, Asia/Tokyo");

    app.visit("/screen").on_device("iPhone 15").assert_see("iPhone");
    app.visit("/screen")
        .with_viewport(800, 600)
        .in_light_mode()
        .assert_see("width 800, light");
}

#[laravel::test(browser, app = app)]
async fn options_come_before_the_first_step(app: Application) {
    let message = failure(|| {
        let page = app.visit("/screen");
        page.assert_see("width");
        let _ = page.on_mobile();
    });
    assert!(
        message.contains("`on_mobile` should come before the page's first step"),
        "{message}"
    );

    let message = failure(|| {
        app.visit("/screen").on_device("Nokia 3310").assert_see("width");
    });
    assert!(
        message.contains(r#"Playwright doesn't know the device "Nokia 3310""#),
        "{message}"
    );
}

#[laravel::test(browser, app = app)]
async fn public_files_are_served(app: Application) {
    app.visit("/scripts").assert_see("Hello from public/");
}

#[laravel::test(browser, app = app)]
async fn files_upload_through_the_browser(app: Application) {
    app.visit("/notes")
        .attach("Your notes", "notes.txt")
        .click("Upload")
        .assert_see("Uploaded notes.txt (19 bytes)");
}

#[laravel::test(browser, app = impatient)]
async fn failures_list_what_the_application_reported(app: Application) {
    let page = app.visit("/checkout");

    let message = failure(|| {
        page.assert_see("Thanks for your order");
    });

    assert!(message.contains("didn't appear within 300ms"), "{message}");
    assert!(message.contains("the application reported:"), "{message}");
    assert!(
        message.contains("GET /checkout: the payment gateway timed out"),
        "{message}"
    );
    assert!(message.contains("caused by: connection refused"), "{message}");

    let page = app.visit("/syncing");
    let message = failure(|| {
        page.assert_see("Out of stock");
    });
    assert!(message.contains("the stock sync failed"), "{message}");
    assert!(message.contains("caused by: the warehouse is closed"), "{message}");
}

/// An application whose `public/hot` says Vite is running where nothing is.
fn without_vite() -> Application {
    let closed = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    // Under the target directory, so Playwright is found as for any other.
    let base_path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("browser-without-vite");
    std::fs::create_dir_all(base_path.join("public")).unwrap();
    std::fs::write(base_path.join("public/hot"), format!("http://{closed}")).unwrap();

    configure()
        .with_config(move |config, _| config.app.base_path = base_path)
        .create()
}

/// A Vite application whose assets were never built.
fn unbuilt() -> Application {
    let base_path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("browser-unbuilt-commonjs");
    std::fs::create_dir_all(&base_path).unwrap();
    std::fs::write(base_path.join("vite.config.cjs"), "module.exports = {};").unwrap();

    configure()
        .with_config(move |config, _| config.app.base_path = base_path)
        .create()
}

#[laravel::test(browser, app = unbuilt)]
async fn unbuilt_assets_fail_with_instructions(app: Application) {
    let message = failure(|| {
        let _ = app.visit("/");
    });

    assert!(
        message.contains("There are no assets for pages to load: build them with `npm run build`"),
        "{message}"
    );

    // The address stays reserved, so the next visit fails the same way.
    let again = failure(|| {
        let _ = app.visit("/");
    });
    assert_eq!(again, message);
}

#[laravel::test(browser, app = without_vite)]
async fn a_stale_vite_hot_file_fails_with_instructions(app: Application) {
    let message = failure(|| {
        let _ = app.visit("/");
    });

    assert!(message.contains("Vite isn't running at http://127.0.0.1:"), "{message}");
    assert!(
        message.contains("start it with `npm run dev`, or delete that file"),
        "{message}"
    );
}
