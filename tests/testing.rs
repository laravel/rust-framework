use crate::support::received_cookie;

use std::panic::AssertUnwindSafe;

use bytes::Bytes;
use laravel::Application;
use laravel::axum::body::Body;
use laravel::config::Env;
use laravel::cookie::{Cookie, EncryptCookies};
use laravel::crypt::{Cipher, Encrypter};
use laravel::http::client::Attachment;
use laravel::http::{Json, MiddlewareConfig, Redirect, Request, Response};
use laravel::testing::MakesHttpRequests;
use laravel::time::{Timestamp, ToSpan};
use laravel::validation::InvalidInput;
use rstest::rstest;
use serde_json::{Value, json};

async fn home() -> &'static str {
    "home"
}

async fn echo(request: Request) -> String {
    format!("{} {}", request.method(), request.string("title").unwrap_or_default())
}

async fn created(request: Request) -> laravel::Result<String> {
    Ok(request.session()?.get::<String>("status").unwrap_or_default())
}

async fn broken() -> Body {
    Body::from_stream(futures_util::stream::iter([
        Ok(Bytes::from_static(b"first chunk")),
        Err(std::io::Error::other("the disk is gone")),
    ]))
}

async fn theme(request: Request) -> String {
    request.cookie("theme").unwrap_or_else(|| "none".to_owned())
}

fn app() -> Application {
    Application::configure()
        .replace_env(Env::from_iter([("APP_ENV", "testing")]))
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
                    route.get("/redirect/loop", || async { Redirect::to("/redirect/loop") });
                    route.post("/posts", || async {
                        Redirect::to("/posts/1").with("status", "Post created!")
                    });
                    route.get("/posts/1", created);
                    route.post("/posts/temporary", || async { Redirect::to("/echo").status(307) });
                    route.post("/echo", echo);
                    route.get("/redirect/reporting", || async {
                        laravel::report(std::io::Error::other("the mail server is down"));
                        Redirect::to("/")
                    });
                    route.post("/invalid", || async {
                        Redirect::to("/").with_errors(InvalidInput::new().with("title", "The title field is required."))
                    });
                    route.get("/cookies/set", || async {
                        Response::new("set").with_cookie(("theme", "dark"))
                    });
                    route.get("/cookies/theme", theme);
                    route.post("/cookies/login", || async {
                        Redirect::to("/cookies/welcome")
                            .with_cookie(("remember", "1"))
                            .with_cookie(("theme", "light"))
                            .with_cookie(("tour", "new"))
                    });
                    route.get("/cookies/welcome", || async {
                        Response::new("welcome")
                            .with_cookie(("theme", "dark"))
                            .without_cookie("tour")
                    });
                    route.get("/cookies/all", |request: Request| async move {
                        ["remember", "theme", "tour"]
                            .map(|name| format!("{name}={}", request.cookie(name).unwrap_or_default()))
                            .join(" ")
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
                    route.get("/cookies/until-tomorrow", || async {
                        Response::new("set").with_cookie(Cookie::new("theme", "dark").expires(laravel::now() + 1.day()))
                    });
                    route.get("/cookies/theme", theme);
                    route.get("/broken", broken);
                    route.post("/invalid", || async {
                        let errors = json!({ "email": ["The email field must be a valid email address."] });
                        (
                            http::StatusCode::UNPROCESSABLE_ENTITY,
                            Json(json!({ "errors": errors })),
                        )
                    });
                })
                .routes(|route| {
                    route.get("/plain/cookies/theme", theme);
                });
        })
        .with_middleware(|middleware, _| {
            middleware.trust_proxies(["10.0.0.0/8"]);
        })
        .create()
}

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
#[case::in_order(json!({ "items": [2, 1] }), true)]
#[case::leading_items(json!({ "items": [2] }), true)]
#[case::any_list(json!({ "items": [] }), true)]
#[case::reordered(json!({ "items": [1, 2] }), false)]
#[case::repeated(json!({ "items": [2, 2] }), false)]
#[case::more_items(json!({ "items": [2, 1, 0] }), false)]
#[tokio::test]
async fn json_lists_match_item_by_item_from_the_first(#[case] expected: Value, #[case] matches: bool) {
    let response = app().get("/api/list").await;

    if matches {
        response.assert_json(expected);
    } else {
        let message = failure(|| {
            response.assert_json(expected);
        });
        assert!(message.contains("expected the JSON response to contain"), "{message}");
    }
}

#[tokio::test]
async fn exact_json_has_nothing_more_or_less() {
    let response = app().get("/api/list").await;

    response.assert_exact_json(json!({ "tags": ["rust"], "items": [2, 1] }));
    let extra_key = failure(|| {
        response.assert_exact_json(json!({ "items": [2, 1] }));
    });
    let fewer_items = failure(|| {
        response.assert_exact_json(json!({ "items": [2], "tags": ["rust"] }));
    });
    let reordered = failure(|| {
        response.assert_exact_json(json!({ "items": [1, 2], "tags": ["rust"] }));
    });

    assert!(extra_key.contains("but it has `tags` too"), "{extra_key}");
    assert!(fewer_items.contains("but `items` has 2 items, not 1"), "{fewer_items}");
    assert!(reordered.contains("but `items.0` is 2"), "{reordered}");
}

#[tokio::test]
async fn similar_json_has_lists_in_any_order() {
    let response = app().get("/api/list").await;

    response.assert_similar_json(json!({ "items": [1, 2], "tags": ["rust"] }));
    let fewer_items = failure(|| {
        response.assert_similar_json(json!({ "items": [1], "tags": ["rust"] }));
    });

    assert!(
        fewer_items.contains("expected the JSON response to be, with lists in any order"),
        "{fewer_items}"
    );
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
    let longer = failure(|| {
        response.assert_json(json!({ "tags": ["rust", "omega"] }));
    });

    assert!(reordered.contains("but `items.0` is 2, in:"), "{reordered}");
    assert!(reordered.ends_with("200 OK"), "{reordered}");
    assert!(missing.contains("but `name` is missing"), "{missing}");
    assert!(longer.contains("but `tags.1` is missing"), "{longer}");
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
            "expected a redirect to http://localhost/, but it redirects to https://payments.example.com/\n"
        ),
        "{message}"
    );
}

#[tokio::test]
async fn redirect_paths_are_where_the_application_saw_the_request() {
    let app = app();

    app.get("/redirect/url")
        .header("x-forwarded-host", "evil.example.com")
        .await
        .assert_redirect_to("/dashboard")
        .assert_redirect_to("http://localhost/dashboard");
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
async fn paths_are_requested_at_the_apps_scheme_host_and_port() {
    let app = Application::configure()
        .replace_env(Env::from_iter([
            ("APP_ENV", "testing"),
            ("APP_URL", "https://example.com:8443"),
        ]))
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get("/where", |request: Request| async move {
                    format!("{} {}", request.is_secure(), request.url())
                });
                route.get("/start", || async { Redirect::to(laravel::url::to("/where")) });
            });
        })
        .create();

    app.get("/where")
        .await
        .assert_see("true https://example.com:8443/where");
    app.get("/start")
        .follow_redirects()
        .await
        .assert_see("true https://example.com:8443/where");
    app.get("http://example.com/where")
        .await
        .assert_see("false http://example.com/where");
}

#[tokio::test]
async fn redirects_are_followed_with_the_session() {
    app()
        .post("/posts")
        .form([("title", "Hello")])
        .follow_redirects()
        .await
        .assert_ok()
        .assert_see("Post created!");
}

#[tokio::test]
async fn temporary_redirects_repeat_the_method_and_body() {
    app()
        .post("/posts/temporary")
        .form([("title", "Hello")])
        .follow_redirects()
        .await
        .assert_see("POST Hello");
}

#[tokio::test]
async fn redirects_elsewhere_arent_followed() {
    app()
        .get("/redirect/away")
        .follow_redirects()
        .await
        .assert_redirect_to("https://payments.example.com/");
}

#[tokio::test]
async fn errors_reported_on_the_way_are_reported() {
    app()
        .get("/redirect/reporting")
        .follow_redirects()
        .await
        .assert_see("home")
        .assert_reported::<std::io::Error>();
}

#[tokio::test]
async fn redirects_are_followed_at_the_scheme_they_go_to() {
    let app = Application::configure()
        .replace_env(Env::from_iter([("APP_ENV", "testing")]))
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get("/start", || async { Redirect::to("/landing") });
                route.get("/landing", || async { laravel::url::to("/") });
            });
        })
        .create();

    app.get("https://localhost/start")
        .follow_redirects()
        .await
        .assert_ok()
        .assert_see("https://localhost");
}

#[tokio::test]
async fn errors_rendered_as_the_redirect_are_reported() {
    let app = Application::configure()
        .replace_env(Env::from_iter([("APP_ENV", "testing")]))
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get("/", home);
                route.get("/checkout", || async {
                    Err::<String, _>(laravel::Error::from(std::io::Error::other("the gateway is down")))
                });
            });
        })
        .with_exceptions(|exceptions, _| {
            exceptions.render(|_: &std::io::Error, _, _| Some(Redirect::to("/")));
        })
        .create();

    app.get("/checkout")
        .follow_redirects()
        .await
        .assert_see("home")
        .assert_reported::<std::io::Error>();
}

#[tokio::test]
async fn uris_without_a_leading_slash_are_paths() {
    let app = app();

    app.get("cookies/theme").await.assert_ok().assert_see("none");
    app.get("api/list?page=2")
        .await
        .assert_ok()
        .assert_json(json!({ "tags": ["rust"] }));
    app.get("").await.assert_ok().assert_see("home");
    app.get("http://localhost/cookies/theme")
        .await
        .assert_ok()
        .assert_see("none");
}

#[test]
#[should_panic(expected = "the test request URI `/search?q=two words` is invalid")]
fn invalid_uris_fail_when_the_request_is_made() {
    let _ = app().get("/search?q=two words");
}

#[tokio::test]
#[should_panic(expected = "followed 10 redirects without arriving at a page")]
async fn redirect_loops_fail() {
    app().get("/redirect/loop").follow_redirects().await;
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

#[rstest]
#[case::web("/cookies/theme")]
#[case::api("/api/cookies/theme")]
#[case::no_group("/plain/cookies/theme")]
#[tokio::test]
async fn cookies_are_read_as_given_whether_the_route_decrypts_them_or_not(#[case] uri: &str) {
    app().get(uri).cookie("theme", "dark").await.assert_see("dark");
}

#[rstest]
#[case::excepted(|middleware: &mut MiddlewareConfig| {
    middleware.replace(EncryptCookies::except(["theme"]));
})]
#[case::not_encrypted(|middleware: &mut MiddlewareConfig| {
    middleware.remove::<EncryptCookies>();
})]
#[tokio::test]
async fn cookies_the_application_doesnt_encrypt_are_read_as_given(#[case] configure: fn(&mut MiddlewareConfig)) {
    let app = Application::configure()
        .replace_env(Env::from_iter([("APP_ENV", "testing")]))
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/cookies/theme", theme);
            });
        })
        .with_middleware(move |middleware, _| configure(middleware))
        .create();

    app.get("/cookies/theme")
        .cookie("theme", "dark")
        .await
        .assert_see("dark");
}

#[tokio::test]
async fn cookies_are_read_as_given_under_global_cookie_encryption() {
    let app = Application::configure()
        .replace_env(Env::from_iter([("APP_ENV", "testing")]))
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
        })
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get("/cookies/theme", theme);
            });
        })
        .with_middleware(|middleware, _| {
            middleware.remove::<EncryptCookies>().append(EncryptCookies::default());
        })
        .create();

    app.get("/cookies/theme")
        .cookie("theme", "dark")
        .await
        .assert_see("dark");
}

#[tokio::test]
async fn followed_redirects_send_back_every_cookie_set_on_the_way() {
    let app = app();
    let welcome = app.post("/cookies/login").follow_redirects().await;

    welcome.assert_see("welcome").assert_cookie("theme", "dark");
    assert!(welcome.cookie("remember").is_none());
    app.get("/cookies/all")
        .with_cookies_from(&welcome)
        .await
        .assert_see("remember=1 theme=dark tour=");
}

#[tokio::test]
async fn given_cookies_win_over_replayed_ones() {
    let app = app();
    let welcome = app.post("/cookies/login").follow_redirects().await;

    app.get("/cookies/all")
        .cookie("theme", "blue")
        .cookie("tour", "seen")
        .with_cookies_from(&welcome)
        .await
        .assert_see("remember=1 theme=blue tour=seen");
    app.get("/cookies/all")
        .with_cookies_from(&welcome)
        .cookie("theme", "blue")
        .await
        .assert_see("remember=1 theme=blue tour=");
}

#[rstest]
#[case::encrypted("/cookies/set", false)]
#[case::plain("/api/cookies/set", true)]
#[tokio::test]
async fn cookies_are_asserted_as_the_application_set_them(#[case] uri: &str, #[case] plain: bool) {
    let response = app().get(uri).await;

    assert_eq!(received_cookie(&response, "theme").as_deref() == Some("dark"), plain);
    assert_eq!(response.cookie("theme").as_deref(), Some("dark"));
    assert!(response.cookies().contains(&("theme".to_owned(), "dark".to_owned())));
    response.assert_cookie("theme", "dark");
    let message = failure(|| {
        response.assert_cookie("theme", "light");
    });

    assert!(
        message.starts_with("expected the `theme` cookie to be `light`, but it's `dark`\n"),
        "{message}"
    );
}

#[tokio::test]
async fn removed_cookies_are_expired() {
    let app = app();
    let forget = app.get("/api/cookies/forget").await;
    let set = app.get("/api/cookies/set").await;

    forget.assert_cookie_expired("theme");
    let removed = failure(|| {
        forget.assert_cookie("theme", "");
    });
    let kept = failure(|| {
        set.assert_cookie_expired("theme");
    });

    assert!(removed.contains("but the response removes it"), "{removed}");
    assert!(kept.contains("but it sets it"), "{kept}");
}

#[tokio::test]
async fn cookies_expire_at_the_applications_time() {
    let app = app();
    app.travel_to(Timestamp::from_second(1_704_067_200).unwrap());

    let set = app.get("/api/cookies/until-tomorrow").await;

    set.assert_cookie("theme", "dark");
    app.get("/api/cookies/theme")
        .with_cookies_from(&set)
        .await
        .assert_see("dark");

    app.travel(2.days());
    set.assert_cookie("theme", "dark");
    app.get("/api/cookies/theme")
        .with_cookies_from(&set)
        .await
        .assert_see("none");
}

#[tokio::test]
#[should_panic(expected = "files can't be attached to a JSON or raw body")]
async fn files_cant_be_attached_to_json_bodies() {
    app()
        .post("/echo")
        .json(json!({ "title": "Hello" }))
        .attach("avatar", Attachment::from_data("GIF89a", "taylor.gif"))
        .await;
}

#[tokio::test]
async fn bodies_that_fail_part_way_can_be_asserted() {
    let response = app().get("/api/broken").await;

    response.assert_ok().assert_body_failed();
    assert_eq!(response.text(), "first chunk");
}

#[tokio::test]
#[should_panic(expected = "the response's body failed: the disk is gone; use `assert_body_failed()`")]
async fn bodies_that_fail_part_way_fail_the_test_unless_asserted() {
    app().get("/api/broken").await.assert_ok().assert_see("first chunk");
}

#[tokio::test]
async fn complete_bodies_havent_failed() {
    let response = app().get("/").await;

    let message = failure(|| {
        response.assert_body_failed();
    });

    assert!(message.starts_with("expected the body to fail part way"), "{message}");
}

#[tokio::test]
async fn validation_messages_are_matched_by_part() {
    app()
        .post("/invalid")
        .await
        .assert_invalid_messages(&[("title", "required"), ("title", "The title field")]);
    app()
        .post("/api/invalid")
        .await
        .assert_invalid_messages(&[("email", "valid email address")]);

    let response = app().post("/invalid").await;
    let other_text = failure(|| {
        response.assert_invalid_messages(&[("title", "at least 3 characters")]);
    });
    let other_field = failure(|| {
        response.assert_invalid_messages(&[("body", "required")]);
    });

    assert!(
        other_text.starts_with("expected a validation error for `title` containing `at least 3 characters`"),
        "{other_text}"
    );
    assert!(other_text.contains("The title field is required."), "{other_text}");
    assert!(
        other_field.starts_with("expected a validation error for `body`"),
        "{other_field}"
    );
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
        message.starts_with("expected status 200 OK, got 404 Not Found\n"),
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
        message.starts_with("expected the `x-missing` header to be `1`, but it's missing\n\n200 OK"),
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
        message.starts_with("expected an Inertia page\n\n302 Found, redirecting to http://localhost/dashboard"),
        "{message}"
    );
}

#[tokio::test]
async fn seen_text_matches_escaped_values_and_a_templates_own_text() {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get("/", || async {
                    laravel::axum::response::Html("<p>O&#039;Reilly &amp; Sons</p><p>Don't wait</p>")
                });
            });
        })
        .create();

    app.get("/")
        .await
        .assert_see("O'Reilly & Sons")
        .assert_see("Don't wait")
        .assert_see_in_order(&["O'Reilly", "Don't"])
        .assert_dont_see("O'Reilly & Daughters")
        .assert_see_html("<p>O&#039;Reilly")
        .assert_dont_see_html("O'Reilly");
}

async fn awaited_failure(future: impl std::future::IntoFuture) -> String {
    use futures_util::FutureExt;

    let panic = AssertUnwindSafe(async { drop(future.await) })
        .catch_unwind()
        .await
        .expect_err("awaiting should fail");

    panic.downcast_ref::<String>().cloned().unwrap_or_default()
}

fn at(line: u32) -> String {
    format!("\n\nat {}:{line}:", file!())
}

#[tokio::test]
async fn awaited_request_failures_name_the_line_that_made_the_request() {
    let app = app();

    let line = line!() + 1;
    let message = awaited_failure(app.get("/redirect/loop").follow_redirects()).await;
    assert!(message.contains(&at(line)), "{message}");

    let line = line!() + 2;
    let message = awaited_failure(
        app.post("/echo")
            .json(json!({ "title": "Hello" }))
            .attach("avatar", Attachment::from_data("GIF89a", "taylor.gif")),
    )
    .await;
    assert!(message.contains(&at(line)), "{message}");

    let line = line!() + 1;
    let message = awaited_failure(app.post("/echo").attach("avatar", Attachment::from_path("missing.gif"))).await;
    assert!(message.contains(&at(line)), "{message}");

    let line = line!() + 1;
    let message = awaited_failure(app.get("/api/broken")).await;
    assert!(message.contains(&at(line)), "{message}");

    let failing = Application::configure()
        .replace_env(Env::default())
        .booted(|_| async { Err(laravel::Error::from(std::io::Error::other("no database"))) })
        .create();
    let line = line!() + 1;
    let message = awaited_failure(failing.get("/")).await;
    assert!(message.contains(&at(line)), "{message}");
}
