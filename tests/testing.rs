//! The test client: requests sent as a browser sends them, and assertions
//! that fail when they should, saying why.

use std::panic::AssertUnwindSafe;

use laravel::config::Env;
use laravel::crypt::{Cipher, Encrypter};
use laravel::http::{Json, Response};
use laravel::testing::MakesHttpRequests;
use laravel::{Application, Redirect, Request};
use rstest::rstest;
use serde_json::{Value, json};

async fn home() -> &'static str {
    "home"
}

fn app() -> Application {
    Application::configure()
        .with_env(Env::from_iter([("APP_ENV", "testing")]))
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
        })
        .with_routing(|routing, _| {
            routing
                .web(|route| {
                    route.get("/", home);
                    route.get("/redirect/route", || async { Redirect::route(home, ()) });
                    route.get("/redirect/slash", || async { Redirect::to("/") });
                    route.get("/redirect/url", || async {
                        Redirect::to(laravel::url::to("/dashboard"))
                    });
                    route.get("/redirect/login", || async {
                        Redirect::to(laravel::url::to("/login?next=http://localhost/dashboard"))
                    });
                    route.get("/redirect/relative", || async { Redirect::to("edit") });
                    route.get("/redirect/away", || async {
                        Redirect::to("https://payments.example.com/")
                    });
                    route.post("/invalid", || async {
                        Redirect::to("/").with("errors", json!({ "title": ["The title field is required."] }))
                    });
                    route.domain("admin.example.com").group(|route| {
                        route.get("/admin", || async { "admin" });
                    });
                })
                .api(|route| {
                    route.get("/list", || async { Json(json!({ "items": [2, 1], "tags": ["rust"] })) });
                    route.get("/cookies/set", || async {
                        Response::new("set").with_cookie(("theme", "dark"))
                    });
                    route.get("/cookies/forget", || async {
                        Response::new("forgotten").without_cookie("theme")
                    });
                    route.get("/cookies/theme", |request: Request| async move {
                        request.cookie("theme").unwrap_or_else(|| "none".to_owned())
                    });
                });
        })
        .with_middleware(|middleware, _| {
            middleware.trust_proxies(["10.0.0.0/8"]);
        })
        .create()
}

/// The message an assertion fails with.
#[track_caller]
fn failure(assertion: impl FnOnce()) -> String {
    let panic = std::panic::catch_unwind(AssertUnwindSafe(assertion)).expect_err("the assertion should fail");

    panic
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| panic.downcast_ref::<&str>().map(ToString::to_string))
        .unwrap_or_default()
}

#[rstest]
#[case::reordered(json!({ "items": [1, 2] }))]
#[case::missing_items(json!({ "items": [] }))]
#[case::fewer_items(json!({ "items": [2] }))]
#[case::repeated_items(json!({ "items": [2, 2] }))]
#[tokio::test]
async fn json_lists_match_in_order_and_in_full(#[case] expected: Value) {
    let response = app().get("/api/list").await;

    response.assert_json(json!({ "items": [2, 1] }));
    let message = failure(|| {
        response.assert_json(expected);
    });

    assert!(message.contains("expected the JSON response to contain"), "{message}");
}

#[tokio::test]
async fn json_failures_point_at_the_difference() {
    let response = app().get("/api/list").await;

    let reordered = failure(|| {
        response.assert_json(json!({ "items": [1, 2] }));
    });
    let missing = failure(|| {
        response.assert_json(json!({ "name": "Taylor" }));
    });
    let shorter = failure(|| {
        response.assert_json(json!({ "tags": [] }));
    });

    assert!(reordered.contains("but `items.0` is 2, in:"), "{reordered}");
    assert!(reordered.ends_with("200 OK"), "{reordered}");
    assert!(missing.contains("but `name` is missing"), "{missing}");
    assert!(shorter.contains("but `tags` has 1 item, not 0"), "{shorter}");
}

#[tokio::test]
async fn json_failures_on_other_responses_show_the_response() {
    let response = app().get("/redirect/slash").await;

    let message = failure(|| {
        response.json();
    });

    assert!(message.starts_with("expected a JSON response"), "{message}");
    assert!(message.contains("302 Found, redirecting to /"), "{message}");
}

#[rstest]
#[case::route_to_path("/redirect/route", "/")]
#[case::path_to_url("/redirect/slash", "http://localhost")]
#[case::query_holding_a_url("/redirect/login", "/login?next=http://localhost/dashboard")]
#[case::relative_to_the_page("/redirect/relative", "/redirect/edit")]
#[tokio::test]
async fn redirects_match_however_the_url_is_written(#[case] uri: &str, #[case] expected: &str) {
    app().get(uri).await.assert_redirect_to(expected);
}

#[tokio::test]
async fn redirects_to_the_root_route_match_paths_to_it() {
    app().get("/redirect/slash").await.assert_redirect_to_route(home, ());
}

#[rstest]
#[case::another_host("https://example.com/dashboard")]
#[case::another_scheme("https://localhost/dashboard")]
#[case::another_port("http://localhost:8080/dashboard")]
#[case::another_path("/home")]
#[tokio::test]
async fn redirects_elsewhere_dont_match(#[case] expected: &str) {
    let response = app().get("/redirect/url").await;

    let message = failure(|| {
        response.assert_redirect_to(expected);
    });

    assert!(
        message.contains("but it redirects to http://localhost/dashboard"),
        "{message}"
    );
}

#[tokio::test]
async fn redirects_to_another_host_dont_match_paths() {
    let response = app().get("/redirect/away").await;

    let message = failure(|| {
        response.assert_redirect_to("/");
    });

    assert!(
        message.starts_with(
            "expected a redirect to http://localhost/, but it redirects to https://payments.example.com/."
        ),
        "{message}"
    );
}

#[tokio::test]
async fn redirect_paths_are_where_the_application_saw_the_request() {
    let app = app();

    // An untrusted client's forwarded host is ignored, so a path is still at the request's own host...
    app.get("/redirect/url")
        .header("x-forwarded-host", "evil.example.com")
        .await
        .assert_redirect_to("/dashboard")
        .assert_redirect_to("http://localhost/dashboard");
    // A trusted proxy's forwarded scheme and host are where the browser is...
    app.get("/redirect/url")
        .with_ip([10, 0, 0, 1])
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", "app.example.com")
        .await
        .assert_redirect_to("/dashboard")
        .assert_redirect_to("https://app.example.com/dashboard");
}

#[tokio::test]
async fn absolute_urls_are_requested_at_their_host() {
    let app = app();

    app.get("http://admin.example.com/admin")
        .await
        .assert_ok()
        .assert_see("admin");
    app.get("/admin").await.assert_not_found();
}

#[tokio::test]
async fn removed_cookies_arent_sent_back() {
    let app = app();
    let set = app.get("/api/cookies/set").await;
    let forget = app.get("/api/cookies/forget").await;

    app.get("/api/cookies/theme")
        .with_cookies_from(&set)
        .await
        .assert_see("dark");
    app.get("/api/cookies/theme")
        .with_cookies_from(&set)
        .with_cookies_from(&forget)
        .await
        .assert_see("none");
}

#[tokio::test]
async fn session_validation_failures_show_the_errors() {
    let response = app().post("/invalid").await;

    response
        .assert_invalid(&["title"])
        .assert_session_has_errors(&["title"]);
    let invalid = failure(|| {
        response.assert_invalid(&["body"]);
    });
    let session = failure(|| {
        response.assert_session_has_errors(&["body"]);
    });
    let valid = failure(|| {
        response.assert_valid(&[]);
    });

    for message in [invalid, session, valid] {
        assert!(message.contains("The title field is required."), "{message}");
    }
}

#[tokio::test]
async fn failures_show_the_page_rather_than_its_head() {
    let response = app().get("/missing").await;

    let message = failure(|| {
        response.assert_ok();
    });

    assert!(
        message.starts_with("expected status 200 OK, got 404 Not Found."),
        "{message}"
    );
    assert!(message.contains("\n<body"), "{message}");
    assert!(!message.contains("<style"), "{message}");
    assert!(
        message.ends_with("The error: Not Found (laravel::error::HttpError)"),
        "{message}"
    );
}

#[tokio::test]
async fn header_failures_show_the_response() {
    let response = app().get("/").await;

    let message = failure(|| {
        response.assert_header("x-missing", "1");
    });

    assert!(
        message.starts_with("expected the `x-missing` header to be `1`, but it's missing.\n\n200 OK"),
        "{message}"
    );
}

#[cfg(feature = "inertia")]
#[tokio::test]
async fn inertia_assertions_on_other_responses_show_the_response() {
    let response = app().get("/redirect/url").await;

    let message = failure(|| {
        response.assert_inertia();
    });

    assert!(
        message.starts_with("expected an Inertia page.\n\n302 Found, redirecting to http://localhost/dashboard"),
        "{message}"
    );
}
