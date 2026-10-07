//! Inertia in the browser, against a page that acts as Inertia's client:
//! the Kitchen Sink port and the skeleton test the real one.

#![cfg(feature = "inertia")]

use laravel::Application;
use laravel::http::StatusCode;
use laravel::testing::browser::{VisitsPages, css, text};

use super::{app, failure, impatient};

#[laravel::test(browser, app = app)]
async fn the_clients_page_is_read_once_its_visits_finish(app: Application) {
    let page = app.visit("/inertia.html");
    page.inertia().component("Dashboard").equals("stats", 1);

    page.press("Reload stats");
    page.inertia().equals("user", "Taylor").equals("stats", 2);
    page.assert_see("Stats: 2");
}

#[laravel::test(browser, app = app)]
async fn visits_started_before_an_action_arent_its_own(app: Application) {
    let page = app.visit("/inertia.html");

    // Answered after the next action, which it didn't make.
    page.press("Load users slowly");
    page.press("Reload stats");

    let visits = page.inertia_visits();
    assert_eq!(visits.len(), 1);
    visits[0].assert_partial(&["stats"]);
}

#[laravel::test(browser, app = app)]
async fn the_last_actions_visits_are_the_servers_answers(app: Application) {
    let page = app.visit("/inertia.html");
    page.press("Reload stats");

    let visit = page.inertia_visit();
    assert_eq!((visit.method(), visit.status()), ("GET", StatusCode::OK));
    visit.assert_status(StatusCode::OK);
    assert!(visit.url().ends_with("/dashboard"), "{}", visit.url());
    visit.assert_partial(&["stats"]).page().has("stats").missing("user");
    assert_eq!(page.inertia_visits().len(), 1);

    let message = failure(|| {
        visit.assert_partial(&["user"]);
    });
    assert!(
        message.contains(r#"to be a partial reload of only ["user"], but its `X-Inertia-Partial-Data` was "stats""#),
        "{message}"
    );
}

#[laravel::test(browser, app = impatient)]
async fn pages_without_inertia_or_visits_say_so(app: Application) {
    let message = failure(|| {
        let _ = app.visit("/elements.html").inertia();
    });
    assert!(
        message.contains("The page didn't start an Inertia app within 300ms."),
        "{message}"
    );

    let page = app.visit("/inertia.html");
    page.click(text("Stats: 1"));
    let message = failure(|| {
        let _ = page.inertia_visit();
    });
    assert!(
        message.contains(r#"click text("Stats: 1") started no Inertia visit within 300ms."#),
        "{message}"
    );
}

#[laravel::test(browser, app = app)]
async fn pages_closing_mid_visit_leave_the_browser_running(app: Application) {
    for _ in 0..5 {
        let page = app.visit("/inertia.html");
        page.press("Reload stats");
    }

    app.visit("/inertia.html").assert_see("Stats: 1");
}

#[laravel::test(browser, app = impatient)]
async fn messages_name_the_step_as_the_test_wrote_it(app: Application) {
    let page = app.visit("/form.html");

    page.uncheck("Subscribe");
    let message = failure(|| {
        let _ = page.inertia_visit();
    });
    assert!(
        message.contains(r#"uncheck "Subscribe" started no Inertia visit"#),
        "{message}"
    );

    page.radio("size", "large");
    let message = failure(|| {
        let _ = page.inertia_visit();
    });
    assert!(
        message.contains(r#"radio "size" "large" started no Inertia visit"#),
        "{message}"
    );
}

#[laravel::test(browser, app = app)]
async fn a_redirected_post_is_one_visit_with_the_posts_method(app: Application) {
    let page = app.visit("/inertia.html");
    page.press("Save stats").assert_see("Stats: 2");

    let visits = page.inertia_visits();
    assert_eq!(visits.len(), 1);
    assert_eq!(visits[0].method(), "POST");
    assert!(visits[0].url().ends_with("/dashboard"), "{}", visits[0].url());
    visits[0].page().equals("stats", 2);
}

#[laravel::test(browser, app = app)]
async fn a_redirect_to_a_fragment_is_followed_by_its_visit(app: Application) {
    let page = app.visit("/inertia.html");
    page.press("Comment");

    // The 409 is followed by a visit, which `inertia_visit` waits for.
    let visit = page.inertia_visit();
    assert_eq!(visit.method(), "GET");
    visit.page().equals("stats", 2);
}

#[laravel::test(browser, app = app)]
async fn frames_leave_the_pages_inertia_app_alone(app: Application) {
    let page = app.visit("/inertia.html");
    page.press("Add a frame").assert_visible(css("iframe"));
    // Time for the frame's document to load, which used to reset the page's state.
    page.script::<()>("new Promise((resolve) => setTimeout(resolve, 200))");

    page.inertia().component("Dashboard");
}

#[laravel::test(browser, app = app)]
async fn locations_match_by_path(app: Application) {
    let page = app.visit("/inertia.html");
    page.press("Leave");

    // The server sends an absolute URL, with the test server's port.
    page.inertia_visit().assert_location("/elements.html");
}
