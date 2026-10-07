//! Serving: the health route, and the `server` configuration.

use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::container::Container;
use laravel::foundation::ServiceProvider;
use laravel::testing::MakesHttpRequests;
use tower::ServiceExt;

/// A provider whose boot fails, as one with an unreachable database would.
struct Broken;

impl ServiceProvider for Broken {
    fn boot(&self, _app: &mut Container) -> laravel::Result<()> {
        Err(laravel::abort_with(500, "the database is unreachable"))
    }
}

fn app(providers: impl FnOnce(&mut laravel::foundation::Providers)) -> Application {
    Application::configure()
        .with_env(Env::from_iter([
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
    app(|_| {}).get("/up").await.assert_ok().assert_see("Application up");
}

#[tokio::test]
async fn health_checks_answer_head_requests() {
    app(|_| {}).request(http::Method::HEAD, "/up").await.assert_ok();
}

#[tokio::test]
async fn health_checks_are_answered_for_any_host() {
    // Load balancers probe by IP address, which `TrustHosts` would reject.
    app(|_| {}).get("/up").header("host", "10.0.0.5:8000").await.assert_ok();
}

#[tokio::test]
async fn an_app_that_cant_boot_is_down() {
    let app = app(|providers| {
        providers.add(Broken);
    });

    // Straight to the router: the test client boots first, and panics if it can't.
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
    let server = laravel::config::Server::from_env(&env);

    assert_eq!(server.host, "0.0.0.0");
    assert_eq!(server.port, 8080);
    assert_eq!(server.shutdown_timeout, Duration::from_secs(5));
}

#[test]
fn invalid_ports_stop_the_application() {
    let error = Application::configure()
        .with_env(Env::from_iter([("SERVER_PORT", "eighty")]))
        .try_create()
        .expect_err("the port should be invalid");

    assert!(
        error.to_string().contains("`SERVER_PORT` is set to `eighty`"),
        "{error}"
    );
}

/// The server section of an application created with this environment.
fn server(env: &[(&str, &str)]) -> laravel::config::Server {
    Application::configure()
        .with_env(env.iter().copied().collect())
        .create()
        .config()
        .server
        .clone()
}

#[test]
fn laravel_cloud_is_served_on_its_port_on_every_interface() {
    let server = server(&[("LARAVEL_CLOUD", "1"), ("PORT", "3000")]);

    assert_eq!(server.host, "::");
    assert_eq!(server.port, 3000);
}

#[test]
fn the_server_variables_win_on_laravel_cloud() {
    let both = server(&[
        ("LARAVEL_CLOUD", "1"),
        ("PORT", "3000"),
        ("SERVER_HOST", "0.0.0.0"),
        ("SERVER_PORT", "8080"),
    ]);
    assert_eq!((both.host.as_str(), both.port), ("0.0.0.0", 8080));

    let port = server(&[("LARAVEL_CLOUD", "1"), ("PORT", "3000"), ("SERVER_PORT", "8080")]);
    assert_eq!((port.host.as_str(), port.port), ("::", 8080));

    let host = server(&[("LARAVEL_CLOUD", "1"), ("PORT", "3000"), ("SERVER_HOST", "0.0.0.0")]);
    assert_eq!((host.host.as_str(), host.port), ("0.0.0.0", 3000));
}

#[test]
fn port_is_only_read_on_laravel_cloud() {
    let server = server(&[("PORT", "3000")]);

    assert_eq!(server.host, "127.0.0.1");
    assert_eq!(server.port, 8000);

    // Another tool's `PORT` can't stop the application, either.
    Application::configure()
        .with_env(Env::from_iter([("PORT", "auto")]))
        .try_create()
        .expect("`PORT` is ignored");
}

#[test]
fn invalid_cloud_ports_stop_the_application() {
    let error = Application::configure()
        .with_env(Env::from_iter([("LARAVEL_CLOUD", "1"), ("PORT", "eighty")]))
        .try_create()
        .expect_err("the port should be invalid");

    assert!(error.to_string().contains("`PORT` is set to `eighty`"), "{error}");
}

/// The client's IP address, as the application sees a request from a
/// load balancer at 10.0.0.1 that forwards one from 203.0.113.7.
async fn client_ip(env: &[(&str, &str)]) -> String {
    let app = Application::configure()
        .with_env(env.iter().copied().collect())
        .with_routing(|routing, _| {
            routing.api(|route: &mut laravel::routing::Router| {
                route.get("/ip", |request: laravel::Request| async move {
                    request.ip().map(|ip| ip.to_string()).unwrap_or_default()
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
