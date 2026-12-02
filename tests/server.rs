use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::container::Container;
use laravel::foundation::ServiceProvider;
use laravel::testing::MakesHttpRequests;
use tower::ServiceExt;

struct Broken;

impl ServiceProvider for Broken {
    async fn boot(&self, _app: &Container) -> laravel::Result<()> {
        Err(laravel::abort_with(500, "the database is unreachable"))
    }
}

fn app(providers: impl FnOnce(&mut laravel::foundation::Providers)) -> Application {
    Application::configure()
        .replace_env(Env::from_iter([
            ("APP_ENV", "production"),
            ("APP_URL", "https://example.com"),
        ]))
        .with_providers(providers)
        .with_routing(|routing, _| {
            routing.health("/up");
        })
        .create()
}

#[tokio::test]
async fn health_checks_are_answered_once_the_app_is_up() {
    let app = app(|_| {});

    app.get("/up").await.assert_ok().assert_see("Application up");
    app.request(http::Method::HEAD, "/up").await.assert_ok();
    app.get("/up").header("host", "10.0.0.5:8000").await.assert_ok();
}

#[tokio::test]
async fn an_app_that_cant_boot_is_down() {
    let app = app(|providers| {
        providers.add(Broken);
    });

    let request = http::Request::get("/up")
        .header("host", "example.com")
        .body(laravel::axum::body::Body::empty())
        .unwrap();
    let response = app.into_router().oneshot(request).await.unwrap();

    assert_eq!(response.status(), 503);
}

#[test]
fn the_server_is_configured_from_the_environment() {
    let env = Env::from_iter([
        ("SERVER_HOST", "0.0.0.0"),
        ("SERVER_PORT", "8080"),
        ("SERVER_SHUTDOWN_TIMEOUT", "5"),
    ]);
    let server = laravel::config::server::Server::from_env(&env);

    assert_eq!(server.host, "0.0.0.0");
    assert_eq!(server.port, 8080);
    assert_eq!(server.shutdown_timeout, Duration::from_secs(5));
}

#[test]
fn invalid_ports_stop_the_application() {
    let error = Application::configure()
        .replace_env(Env::from_iter([("SERVER_PORT", "eighty")]))
        .try_create()
        .expect_err("the port should be invalid");

    assert!(
        error.to_string().contains("`SERVER_PORT` is set to `eighty`"),
        "{error}"
    );
}

#[test]
fn invalid_request_id_header_settings_stop_the_application() {
    let error = Application::configure()
        .replace_env(Env::from_iter([("SERVER_REQUEST_ID_HEADER", "maybe")]))
        .try_create()
        .expect_err("the header setting should be invalid");

    assert!(
        error
            .to_string()
            .contains("`SERVER_REQUEST_ID_HEADER` is set to `maybe`"),
        "{error}"
    );
}

#[rstest::rstest]
#[case::default(None, true)]
#[case::enabled(Some("true"), true)]
#[case::disabled(Some("false"), false)]
#[tokio::test(start_paused = true)]
async fn request_id_header_settings_cover_kernel_responses(#[case] setting: Option<&str>, #[case] enabled: bool) {
    use laravel::http::middleware::{LimitBody, TimedOut, Timeout};
    use laravel::routing::Router;

    let env = Env::from_iter(setting.map(|value| ("SERVER_REQUEST_ID_HEADER", value)));
    let app = Application::configure()
        .replace_env(env)
        .with_routing(|routing, _| {
            routing.health("/up").api(|route: &mut Router| {
                route.get("/ok", || async { "ok" });
                route.get("/broken", || async { Err::<String, _>(laravel::abort(500)) });
                route
                    .post(
                        "/tiny",
                        |body: laravel::http::Json<serde_json::Value>| async move { body },
                    )
                    .middleware(LimitBody::bytes(8));
                route
                    .get("/slow", std::future::pending::<&'static str>)
                    .middleware(Timeout::after(Duration::from_secs(1)));
            });
        })
        .create();

    let ok = app.get("/api/ok").await;
    ok.assert_ok().assert_see("ok");
    let missing = app.get("/api/missing").await;
    missing.assert_not_found();
    let method = app.post("/api/ok").await;
    method.assert_status(405).assert_header("allow", "GET,HEAD");
    let preflight = app
        .request(laravel::http::Method::OPTIONS, "/api/ok")
        .header("origin", "https://spa.example.com")
        .header("access-control-request-method", "GET")
        .await;
    preflight
        .assert_ok()
        .assert_header("access-control-allow-origin", "*")
        .assert_header("access-control-allow-methods", "GET");
    let large = app
        .post("/api/tiny")
        .json(serde_json::json!({ "body": "too large" }))
        .await;
    large
        .assert_status(413)
        .assert_header("content-type", "application/json");
    let timeout = app.get("/api/slow").await;
    timeout.assert_status(503).assert_reported::<TimedOut>();
    let health = app.get("/up").await;
    health.assert_ok().assert_see("Application up");
    let broken = app.get("/api/broken").await;
    broken.assert_status(500);

    for response in [ok, missing, method, preflight, large, timeout, health, broken] {
        assert_eq!(
            response.header("x-request-id").is_some(),
            enabled,
            "unexpected request ID header for status {}",
            response.status()
        );
    }
}

#[rstest::rstest]
#[case::disabled("true", false)]
#[case::enabled("false", true)]
#[tokio::test]
async fn apps_can_configure_request_id_headers_and_set_their_own(#[case] setting: &str, #[case] enabled: bool) {
    let app = Application::configure()
        .replace_env(Env::from_iter([("SERVER_REQUEST_ID_HEADER", setting)]))
        .with_config(move |config, _| config.server.request_id_header = enabled)
        .with_routing(|routing, _| {
            routing.routes(|route: &mut laravel::routing::Router| {
                route.get("/automatic", || async { "ok" });
                route.get("/explicit", || async {
                    laravel::http::Response::new("ok").with_header("x-request-id", "app-42")
                });
            });
        })
        .create();

    let response = app.get("/automatic").header("x-request-id", "upstream-42").await;
    response.assert_ok();
    assert_eq!(response.header("x-request-id"), enabled.then_some("upstream-42"));
    app.get("/explicit")
        .header("x-request-id", "upstream-42")
        .await
        .assert_ok()
        .assert_header("x-request-id", "app-42");
}

async fn client_ip(env: &[(&str, &str)]) -> String {
    let app = Application::configure()
        .replace_env(env.iter().copied().collect())
        .with_routing(|routing, _| {
            routing.api(|route: &mut laravel::routing::Router| {
                route.get("/ip", |request: laravel::http::Request| async move {
                    request.ip().to_string()
                });
            });
        })
        .create();

    app.get("/api/ip")
        .with_ip([10, 0, 0, 1])
        .header("x-forwarded-for", "203.0.113.7")
        .await
        .text()
}

#[tokio::test]
async fn load_balancers_are_trusted_on_laravel_cloud() {
    assert_eq!(client_ip(&[("APP_ENV", "local")]).await, "10.0.0.1");
    assert_eq!(
        client_ip(&[("APP_ENV", "local"), ("LARAVEL_CLOUD", "1")]).await,
        "203.0.113.7"
    );
}
