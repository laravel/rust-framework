use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::body::Bytes;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::routing::{any, get};
use laravel::Application;
use laravel::config::Env;
use laravel::http::Json;
use laravel::http::client::{self, Backoff, Client, Error, Request};
use laravel::testing::MakesHttpRequests;
use laravel::time::ToSpan;
use serde_json::{Value, json};

/// Serve a router on a free local port, returning its URL.
async fn serve(router: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    format!("http://{address}")
}

/// A server that describes each request it receives, and fails on `/flaky` until its third
/// request.
async fn server() -> (String, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let flaky = Arc::clone(&hits);
    let router = axum::Router::new()
        .route(
            "/slow",
            get(|| async { tokio::time::sleep(Duration::from_secs(5)).await }),
        )
        .route("/not-modified", get(|| async { StatusCode::NOT_MODIFIED }))
        .route(
            "/sleepy",
            get(|| async { tokio::time::sleep(Duration::from_millis(300)).await }),
        )
        .route(
            "/flaky",
            get(move || {
                let hits = flaky.fetch_add(1, Ordering::SeqCst) + 1;
                async move {
                    match hits {
                        1 | 2 => (StatusCode::SERVICE_UNAVAILABLE, "try again"),
                        _ => (StatusCode::OK, "finally"),
                    }
                }
            }),
        )
        .route(
            "/missing",
            get(|| async { (StatusCode::NOT_FOUND, Json(json!({ "message": "Not found" }))) }),
        )
        .route("/{*path}", any(echo));

    (serve(router).await, hits)
}

async fn echo(method: Method, uri: Uri, headers: HeaderMap, body: Bytes) -> Json<Value> {
    let header = |name: &str| headers.get(name).map(|value| value.to_str().unwrap().to_owned());

    Json(json!({
        "method": method.as_str(),
        "path": uri.path(),
        "query": uri.query(),
        "content_type": header("content-type"),
        "accept": header("accept"),
        "authorization": header("authorization"),
        "user_agent": header("user-agent"),
        "tenant": header("x-tenant"),
        "body": String::from_utf8_lossy(&body),
    }))
}

fn application() -> Application {
    Application::configure().with_env(Env::default()).create()
}

#[tokio::test]
async fn requests_send_their_json_bodies_query_and_headers() {
    let (url, _) = server().await;
    let app = application();
    app.scope(async {
        let response = client::base_url(format!("{url}/api/"))
            .with_token("secret")
            .accept_json()
            .post("/users?source=test")
            .query([("page", "2"), ("name", "Taylor Otwell")])
            .json(json!({ "name": "Taylor" }))
            .await
            .unwrap();

        assert!(response.successful());
        assert_eq!(response.header("content-type"), Some("application/json"));
        let echoed: Value = response.json().unwrap();
        assert_eq!(echoed["method"], "POST");
        assert_eq!(echoed["path"], "/api/users");
        assert_eq!(echoed["query"], "source=test&page=2&name=Taylor+Otwell");
        assert_eq!(echoed["content_type"], "application/json");
        assert_eq!(echoed["accept"], "application/json");
        assert_eq!(echoed["authorization"], "Bearer secret");
        assert_eq!(echoed["user_agent"], format!("Laravel-Omega/{}", laravel::VERSION));
        assert_eq!(echoed["body"], r#"{"name":"Taylor"}"#);
    })
    .await;
}

#[tokio::test]
async fn requests_send_forms_raw_bodies_and_basic_credentials() {
    let (url, _) = server().await;
    let app = application();
    app.scope(async {
        let form: Value = client::put(format!("{url}/form"))
            .with_basic_auth("taylor@laravel.com", "secret")
            .with_user_agent("Acme/1.0")
            .form([("name", "Sara"), ("role", "Privacy Consultant")])
            .await
            .unwrap()
            .json()
            .unwrap();
        assert_eq!(form["method"], "PUT");
        assert_eq!(form["content_type"], "application/x-www-form-urlencoded");
        assert_eq!(form["body"], "name=Sara&role=Privacy+Consultant");
        assert_eq!(form["authorization"], "Basic dGF5bG9yQGxhcmF2ZWwuY29tOnNlY3JldA==");
        assert_eq!(form["user_agent"], "Acme/1.0");

        let raw: Value = client::patch(format!("{url}/photo"))
            .body("raw bytes", "image/jpeg")
            .await
            .unwrap()
            .json()
            .unwrap();
        assert_eq!(raw["content_type"], "image/jpeg");
        assert_eq!(raw["body"], "raw bytes");
    })
    .await;
}

#[derive(serde::Serialize)]
struct Search {
    q: String,
    page: u32,
    active: bool,
    sort: Option<String>,
    score: serde_json::Value,
}

#[tokio::test]
async fn queries_and_forms_encode_pairs_structs_and_maps() {
    let app = application();
    app.scope(async {
        let http = client::fake();
        let url = "https://example.com/search?existing=1";
        let search = || Search {
            q: "rust lang".into(),
            page: 2,
            active: true,
            sort: None,
            score: json!(1.5),
        };

        client::get(url).query([("page", 2), ("per_page", 50)]).await.unwrap();
        client::get(url).query([("tag", "a"), ("tag", "b")]).await.unwrap();
        client::get(url).query(search()).await.unwrap();
        client::get(url)
            .query(BTreeMap::from([("b", "2"), ("a", "1")]))
            .await
            .unwrap();
        client::get(url).query(json!({ "q": "rust", "page": 2 })).await.unwrap();
        client::post(url).form(search()).await.unwrap();

        let sent = http.sent();
        let urls: Vec<&str> = sent.iter().map(|request| request.url()).collect();
        assert_eq!(
            urls[..5],
            [
                "https://example.com/search?existing=1&page=2&per_page=50",
                "https://example.com/search?existing=1&tag=a&tag=b",
                "https://example.com/search?existing=1&q=rust+lang&page=2&active=true&score=1.5",
                "https://example.com/search?existing=1&a=1&b=2",
                "https://example.com/search?existing=1&q=rust&page=2",
            ]
        );
        assert_eq!(sent[5].body(), b"q=rust+lang&page=2&active=true&score=1.5");
        assert_eq!(sent[5].data()["page"], "2");

        let error = client::get(url)
            .query(json!({ "filter": { "role": "admin" } }))
            .await
            .unwrap_err();
        assert!(
            matches!(&error, Error::Invalid(message) if message.contains("`filter` holds a list or an object")),
            "{error}"
        );

        client::get(url)
            .query([("name", "Taylor")])
            .query([("page", 2)])
            .await
            .unwrap();
        assert_eq!(
            http.sent().last().map(|request| request.url().to_owned()).as_deref(),
            Some("https://example.com/search?existing=1&name=Taylor&page=2"),
            "each call adds to the parameters"
        );
    })
    .await;
}

#[tokio::test]
async fn error_statuses_are_responses_unless_the_request_ensures_success() {
    let (url, _) = server().await;
    let app = application();
    app.scope(async {
        let response = client::get(format!("{url}/missing")).await.unwrap();
        assert_eq!(response.status(), 404);
        assert!(response.failed() && response.client_error() && !response.server_error());

        let error = client::get(format!("{url}/missing?token=secret"))
            .ensure_successful()
            .await
            .unwrap_err();
        let Error::Status(response) = &error else {
            panic!("expected a status error, got {error:?}");
        };
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            error.to_string(),
            format!(r#"The HTTP request to {url}/missing returned 404 Not Found: {{"message":"Not found"}}"#)
        );

        let error = client::get(format!("{url}/missing"))
            .await
            .unwrap()
            .ensure_successful()
            .unwrap_err();
        assert_eq!(
            error.response().map(|response| response.status()),
            Some(StatusCode::NOT_FOUND)
        );

        let not_modified = client::get(format!("{url}/not-modified")).await.unwrap();
        assert!(not_modified.redirect() && !not_modified.failed());
        let error = not_modified.ensure_successful().unwrap_err();
        assert_eq!(
            error.response().map(|response| response.status()),
            Some(StatusCode::NOT_MODIFIED),
            "anything outside 2xx fails"
        );
    })
    .await;
}

#[tokio::test]
async fn decoding_the_wrong_type_names_the_status_and_body() {
    let (url, _) = server().await;
    let app = application();
    app.scope(async {
        let response = client::get(format!("{url}/missing")).await.unwrap();
        let error = response.json::<Vec<u64>>().unwrap_err();

        let Error::Decode(decode) = &error else {
            panic!("expected a decode error, got {error:?}");
        };
        assert_eq!(decode.status(), StatusCode::NOT_FOUND);
        let message = error.to_string();
        assert!(message.starts_with(&format!(
            "The response from {url}/missing (404 Not Found) can't be decoded as `alloc::vec::Vec<u64>`: "
        )));
        assert!(
            message.ends_with(r#". The body starts: {"message":"Not found"}"#),
            "{message}"
        );
    })
    .await;
}

#[tokio::test]
async fn timeouts_and_refused_connections_are_connection_errors() {
    let (url, _) = server().await;
    let app = application();
    app.scope(async {
        let error = client::get(format!("{url}/slow"))
            .timeout(100.milliseconds())
            .await
            .unwrap_err();
        assert!(error.is_timeout(), "{error:?}");

        // A port nothing listens on, once its listener is dropped...
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let error = client::get(format!("http://{address}/users?token=secret"))
            .await
            .unwrap_err();
        let Error::Connection(connection) = &error else {
            panic!("expected a connection error, got {error:?}");
        };
        assert!(!connection.is_timeout());
        assert_eq!(connection.url(), format!("http://{address}/users"));
        assert!(!format!("{error} {error:?}").contains("secret"), "{error:?}");
    })
    .await;
}

#[tokio::test]
async fn retries_wait_between_attempts_until_one_succeeds() {
    let (url, hits) = server().await;
    let app = application();
    app.scope(async {
        let response = client::get(format!("{url}/flaky"))
            .retry(3, 10.milliseconds())
            .await
            .unwrap();

        assert_eq!(response.text(), "finally");
        assert_eq!(hits.load(Ordering::SeqCst), 3);
    })
    .await;
}

#[tokio::test]
async fn exhausted_retries_return_the_last_error() {
    let (url, hits) = server().await;
    let app = application();
    app.scope(async {
        let error = client::get(format!("{url}/flaky"))
            .retry(2, Backoff::exponential(1.millisecond()))
            .await
            .unwrap_err();

        assert_eq!(
            error.response().map(|response| response.status()),
            Some(StatusCode::SERVICE_UNAVAILABLE)
        );
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    })
    .await;
}

#[tokio::test]
async fn retry_when_decides_which_failures_are_retried() {
    let (url, hits) = server().await;
    let app = application();
    app.scope(async {
        let attempts = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&attempts);
        let error = client::get(format!("{url}/flaky"))
            .retry(3, Duration::ZERO)
            .retry_when(move |error, attempt| {
                counted.fetch_add(1, Ordering::SeqCst);
                assert_eq!(attempt, 1);
                matches!(error, Error::Connection(_))
            })
            .await
            .unwrap_err();

        assert!(matches!(error, Error::Status(_)));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    })
    .await;
}

#[tokio::test]
async fn the_applications_client_sets_defaults_and_hooks() {
    let (url, _) = server().await;
    let responses = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&responses);
    let app = Application::configure()
        .with_env(Env::default())
        .with_services(move |app| {
            app.instance(
                Client::new()
                    .user_agent("Acme/1.0")
                    .timeout(100.milliseconds())
                    .before_sending(|request| request.header("x-tenant", "acme"))
                    .after_response(move |_| {
                        counted.fetch_add(1, Ordering::SeqCst);
                    }),
            );
        })
        .create();
    app.scope(async {
        let echoed: Value = client::get(format!("{url}/hooks")).await.unwrap().json().unwrap();
        assert_eq!(echoed["user_agent"], "Acme/1.0");
        assert_eq!(echoed["tenant"], "acme");

        let error = client::get(format!("{url}/slow")).await.unwrap_err();
        assert!(error.is_timeout(), "the client's timeout applies: {error:?}");

        let response = client::get(format!("{url}/sleepy")).timeout(0.seconds()).await;
        assert!(response.is_ok(), "a zero timeout means no limit: {response:?}");

        client::get(format!("{url}/flaky"))
            .retry(3, Duration::ZERO)
            .await
            .unwrap();
        assert_eq!(responses.load(Ordering::SeqCst), 5, "every attempt's response is seen");
    })
    .await;
}

#[tokio::test]
async fn invalid_requests_fail_when_sent_without_panicking() {
    let app = application();
    app.scope(async {
        let error = client::get("https://example.com")
            .header("bad header", "value")
            .await
            .unwrap_err();
        assert!(
            matches!(&error, Error::Invalid(message) if message.contains("`bad header` isn't a valid header name"))
        );

        let error = client::get("/users").await.unwrap_err();
        assert!(
            matches!(&error, Error::Invalid(message) if message.contains("no base URL")),
            "{error}"
        );

        let error = client::base_url("https://example.com").await.unwrap_err();
        assert!(
            matches!(&error, Error::Invalid(message) if message.contains("has no URL")),
            "{error}"
        );
    })
    .await;
}

#[test]
fn debug_output_hides_credentials() {
    let request = client::get("https://example.com")
        .with_token("bearer-secret")
        .with_basic_auth("user", "basic-secret");

    let debug = format!("{request:?}");
    assert!(!debug.contains("secret"), "{debug}");
    assert!(debug.contains("Sensitive"), "{debug}");
}

#[tokio::test]
#[should_panic(
    expected = "`laravel::http::client` can only be used inside the application: while it handles a \
                           request, or in `Application::scope` (called at tests/http_client.rs:"
)]
async fn sending_outside_the_application_panics() {
    let _ = client::get("https://example.com").await;
}

#[tokio::test]
async fn factories_and_boot_hooks_send_requests() {
    struct Settings(Value);
    let (url, _) = server().await;
    let booted = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&booted);
    let settings_url = format!("{url}/settings");
    let hook_url = format!("{url}/warm");
    let app = Application::configure()
        .with_env(Env::default())
        .with_services(move |services| {
            services.singleton(move |_| {
                let url = settings_url.clone();
                async move { Ok(Settings(client::get(url).ensure_successful().await?.json()?)) }
            });
        })
        .booted(move |_| {
            let (url, counted) = (hook_url.clone(), Arc::clone(&counted));
            async move {
                client::get(url).ensure_successful().await?;
                counted.fetch_add(1, Ordering::SeqCst);
                laravel::Result::Ok(())
            }
        })
        .create();

    app.boot().await.unwrap();
    assert_eq!(booted.load(Ordering::SeqCst), 1);
    let settings = app.scope(async { laravel::resolve::<Settings>().await }).await.unwrap();
    assert_eq!(settings.0["path"], "/settings");
}

#[tokio::test]
async fn a_swapped_client_sends_from_then_on_and_fakes_survive_it() {
    let (url, _) = server().await;
    let app = application();
    app.scope(async {
        let http = client::fake().with("*/faked", "faked");
        app.swap(Client::new().user_agent("Swapped/1.0"));

        assert_eq!(client::get(format!("{url}/faked")).await.unwrap().text(), "faked");
        http.assert_sent(|request| request.has_header("user-agent", "Swapped/1.0"));
        drop(http);

        let echoed: Value = client::get(format!("{url}/swapped")).await.unwrap().json().unwrap();
        assert_eq!(echoed["user_agent"], "Swapped/1.0");
    })
    .await;
}

#[tokio::test]
#[should_panic(
    expected = "`laravel::http::client` needs `laravel::http::client::Client` registered with \
                           `app.instance(..)`"
)]
async fn a_client_built_by_a_factory_names_the_registration_to_use() {
    let app = Application::configure()
        .with_env(Env::default())
        .with_services(|services| {
            services.singleton(|_| async { Ok(Client::new()) });
        })
        .create();

    app.scope(async {
        let _http = client::fake();
        let _ = client::get("https://example.com").await;
    })
    .await;
}

/// The handler under test: it calls GitHub's API.
async fn profile() -> laravel::Result<String> {
    let user: Value = client::base_url("https://api.github.com")
        .with_token("github-token")
        .ensure_successful()
        .get("/users/taylor")
        .await?
        .json()?;

    Ok(format!(
        "{} ({})",
        user["name"].as_str().unwrap_or_default(),
        user["login"]
    ))
}

fn github_application() -> Application {
    Application::configure()
        .with_env(Env::default())
        .with_routing(|routing, _| {
            routing.routes(|routes| {
                routes.get("/profile", profile);
            });
        })
        .create()
}

#[tokio::test]
async fn fakes_answer_the_applications_requests_and_record_them() {
    let app = github_application();
    app.scope(async {
        let http = client::fake().with(
            "api.github.com/users/*",
            json!({ "login": "taylor", "name": "Taylor Otwell" }),
        );

        app.get("/profile").await.assert_ok().assert_see("Taylor Otwell");

        http.assert_sent_count(1)
            .assert_sent(|request| {
                request.method() == Method::GET
                    && request.url() == "https://api.github.com/users/taylor"
                    && request.has_header("authorization", "Bearer github-token")
            })
            .assert_not_sent(|request| request.method() == Method::DELETE);
        let recorded = http.recorded();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].1.header("content-type"), Some("application/json"));
    })
    .await;
}

#[tokio::test]
async fn failures_from_fakes_reach_the_exception_handler() {
    let app = github_application();
    app.scope(async {
        let _http = client::fake().with("api.github.com/*", client::response().status(500).body("down"));

        app.get("/profile")
            .await
            .assert_server_error()
            .assert_reported::<Error>();
    })
    .await;
}

#[tokio::test]
async fn an_empty_fake_answers_everything_with_an_empty_ok() {
    let app = application();
    app.scope(async {
        let http = client::fake();
        http.assert_nothing_sent();

        let response = client::post("https://example.com/users")
            .form([("name", "Taylor")])
            .await
            .unwrap();

        assert_eq!(response.status(), 200);
        assert!(response.bytes().is_empty());
        http.assert_sent(|request| request.data()["name"] == "Taylor");
    })
    .await;
}

#[tokio::test]
async fn unmatched_requests_get_an_empty_ok_by_default() {
    let app = application();
    app.scope(async {
        let http = client::fake().with("github.com/*", "ok");

        assert_eq!(client::get("https://github.com/laravel").await.unwrap().text(), "ok");
        let unmatched = client::get("https://laravel.com/docs").await.unwrap();
        assert_eq!(unmatched.status(), 200);
        assert!(unmatched.bytes().is_empty());

        http.assert_sent_count(2);
    })
    .await;
}

#[tokio::test]
async fn prevented_stray_requests_are_refused_unless_allowed() {
    let (url, _) = server().await;
    let app = application();
    app.scope(async {
        let http = client::fake()
            .with("github.com/*", "ok")
            .prevent_stray_requests()
            .allow_stray_requests([format!("{url}/*")]);

        assert_eq!(client::get("https://github.com/laravel").await.unwrap().text(), "ok");

        let error = client::get("https://laravel.com/docs").await.unwrap_err();
        assert!(
            matches!(&error, Error::Invalid(message) if message.contains("No fake matches the request GET https://laravel.com/docs")),
            "{error}"
        );

        let echoed: Value = client::get(format!("{url}/allowed")).await.unwrap().json().unwrap();
        assert_eq!(echoed["path"], "/allowed");

        assert_eq!(http.sent().len(), 2, "stray requests aren't sent");
        assert_eq!(http.recorded()[1].1.status(), 200);
    })
    .await;
}

#[tokio::test]
async fn fakes_give_sequences_callbacks_and_failed_connections() {
    let app = application();
    app.scope(async {
        let http = client::fake()
            .with(
                "example.com/sequence",
                client::sequence().push("first").push(json!({ "n": 2 })).push(404),
            )
            .with("example.com/fallback", client::sequence().push(201).when_empty(204))
            .with("example.com/down", client::failed_connection())
            .with("example.com/echo", |request: &Request| {
                request.data()["reply"].as_str().unwrap_or("none").to_owned()
            });

        let sequence = || client::get("https://example.com/sequence");
        assert_eq!(sequence().await.unwrap().text(), "first");
        assert_eq!(sequence().await.unwrap().json::<Value>().unwrap()["n"], 2);
        assert_eq!(sequence().await.unwrap().status(), 404);
        let error = sequence().await.unwrap_err();
        assert!(
            matches!(&error, Error::Invalid(message) if message.contains("no responses left")),
            "{error}"
        );

        for expected in [201, 204, 204] {
            assert_eq!(
                client::get("https://example.com/fallback").await.unwrap().status(),
                expected
            );
        }

        let error = client::get("https://example.com/down").await.unwrap_err();
        assert!(
            matches!(&error, Error::Connection(connection) if !connection.is_timeout()),
            "{error}"
        );

        let reply = client::post("https://example.com/echo")
            .json(json!({ "reply": "pong" }))
            .await
            .unwrap();
        assert_eq!(reply.text(), "pong");

        http.assert_sent_count(9);
        assert_eq!(http.recorded().len(), 7, "failed connections are sent, not recorded");
    })
    .await;
}

#[tokio::test]
async fn faked_retries_run_without_waiting() {
    let app = application();
    app.scope(async {
        let http = client::fake().with(
            "example.com/*",
            client::sequence()
                .push(client::failed_connection())
                .push(503)
                .push("done"),
        );

        let response = tokio::time::timeout(
            Duration::from_secs(5),
            client::get("https://example.com/flaky").retry(3, Duration::from_secs(60)),
        )
        .await
        .expect("faked retries shouldn't wait")
        .unwrap();

        assert_eq!(response.text(), "done");
        http.assert_sent_count(3);
    })
    .await;
}

#[tokio::test]
async fn nested_fakes_restore_the_enclosing_one_and_dropping_restores_the_network() {
    let (url, _) = server().await;
    let app = application();
    app.scope(async {
        let outer = client::fake().with("*", "outer");
        {
            let inner = client::fake().with("*", "inner");
            assert_eq!(client::get(format!("{url}/a")).await.unwrap().text(), "inner");
            inner.assert_sent_count(1);
        }
        assert_eq!(client::get(format!("{url}/b")).await.unwrap().text(), "outer");
        outer.assert_sent_count(1);
        drop(outer);

        let echoed: Value = client::get(format!("{url}/c")).await.unwrap().json().unwrap();
        assert_eq!(echoed["path"], "/c");
    })
    .await;
}

#[tokio::test]
async fn fakes_belong_to_one_application() {
    let (url, _) = server().await;
    let faked = application();
    let other = application();

    faked
        .scope(async {
            let http = client::fake().with("*", "faked");

            let echoed: Value = other
                .scope(client::get(format!("{url}/other")).send())
                .await
                .unwrap()
                .json()
                .unwrap();
            assert_eq!(echoed["path"], "/other");

            assert_eq!(client::get(format!("{url}/mine")).await.unwrap().text(), "faked");
            http.assert_sent_count(1);
        })
        .await;
}
