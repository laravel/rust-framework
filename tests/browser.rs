//! Browser tests: serving the test's application to a real browser, and the
//! steps pages take. They skip without Playwright: run `npm install` and
//! `npx playwright install chromium` in the framework's directory first.

use std::panic::AssertUnwindSafe;

use laravel::config::Env;
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
use laravel::http::Html;
use laravel::http::middleware::ValidateSignature;
use laravel::http::sse::{Event, EventStream};
use laravel::routing::Router;
use laravel::stream::{self, StreamExt};
use laravel::testing::browser::{VisitsPages, css, text};
use laravel::time::Timestamp;
use laravel::{Application, Request};

fn app() -> Application {
    Application::configure()
        .with_env(Env::from_iter([("APP_ENV", "testing"), ("APP_DEBUG", "true")]))
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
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
            });
        })
        .create()
}

fn page(body: &str) -> Html {
    Html::raw(format!("<!doctype html><html><body>{body}</body></html>"))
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

/// The message a step panicked with.
fn failure(step: impl FnOnce()) -> String {
    let panic = std::panic::catch_unwind(AssertUnwindSafe(step)).expect_err("the step should fail");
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
        laravel::testing::browser::__run(|| panic!("the factory failed"), |_app| async {});
    });

    assert!(failed.is_err());
    assert_eq!(app().config().app.url, "http://localhost");
}
