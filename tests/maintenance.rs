use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use laravel::Application;
use laravel::config::cache::StoreConfig;
use laravel::event::Event;
use laravel::foundation::{MaintenanceModeDisabled, MaintenanceModeEnabled};
use laravel::http::middleware::{DownForMaintenance, PreventRequestsDuringMaintenance};
use laravel::http::{Json, header};
use laravel::routing::Router;
use laravel::testing::{MakesConsoleRequests, MakesHttpRequests};
use laravel::time::ToSpan;
use serde_json::json;
use tempfile::TempDir;

fn base_builder(dir: &Path) -> laravel::foundation::ApplicationBuilder {
    Application::configure()
        .for_testing(dir)
        .with_env("APP_URL", "https://example.com")
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/", || async { "welcome home" });
                route.get("/status", || async { "status ok" });
                route.get("/maintenance", || async { "scheduled maintenance page" });
                route.get("/webhooks/stripe", || async { "stripe ok" });
                route.get("/webhooks/github/events", || async { "github ok" });
            });
            routing.api(|route: &mut Router| {
                route.get("/users", || async { Json(json!({ "users": ["taylor"] })) });
            });
        })
}

#[tokio::test]
async fn down_blocks_web_and_json_requests_and_up_restores_service() {
    let dir = TempDir::new().unwrap();
    let app = base_builder(dir.path()).create();

    assert!(!app.is_down_for_maintenance().await.unwrap());
    app.get("/").await.assert_ok().assert_see("welcome home");

    app.command("down")
        .await
        .assert_successful()
        .assert_error_output_contains("Application is now in maintenance mode.");

    assert!(app.is_down_for_maintenance().await.unwrap());
    assert!(
        app.scope(|| async { laravel::foundation::is_down_for_maintenance().await.unwrap() })
            .await
    );
    assert!(dir.path().join("storage/framework/down").exists());

    // Even with APP_DEBUG=true (from for_testing), web and JSON responses render cleanly without stack traces...
    let web = app.get("/").await;
    web.assert_status(503)
        .assert_see("Service Unavailable")
        .assert_dont_see("welcome home")
        .assert_dont_see("DownForMaintenance")
        .assert_header("x-frame-options", "SAMEORIGIN")
        .assert_header("x-content-type-options", "nosniff");

    let api = app.get("/api/users").header("accept", "application/json").await;
    api.assert_status(503)
        .assert_exact_json(json!({ "message": "Service Unavailable" }));

    app.command("up")
        .await
        .assert_successful()
        .assert_error_output_contains("Application is now live.");

    assert!(!app.is_down_for_maintenance().await.unwrap());
    assert!(!dir.path().join("storage/framework/down").exists());

    app.get("/").await.assert_ok().assert_see("welcome home");
    app.get("/api/users")
        .header("accept", "application/json")
        .await
        .assert_ok()
        .assert_json(json!({ "users": ["taylor"] }));
}

#[tokio::test]
async fn retry_refresh_and_custom_status_headers_are_applied() {
    let dir = TempDir::new().unwrap();
    let app = base_builder(dir.path()).create();

    app.command("down --retry=60 --refresh=15 --status=503")
        .await
        .assert_successful();

    app.get("/")
        .await
        .assert_status(503)
        .assert_header("retry-after", "60")
        .assert_header("refresh", "15");

    app.get("/api/users")
        .header("accept", "application/json")
        .await
        .assert_status(503)
        .assert_header("retry-after", "60")
        .assert_header("refresh", "15")
        .assert_exact_json(json!({ "message": "Service Unavailable" }));

    app.command("up").await.assert_successful();

    app.command("down --status=418").await.assert_successful();
    app.get("/").await.assert_status(418);
    app.get("/api/users")
        .header("accept", "application/json")
        .await
        .assert_status(418)
        .assert_exact_json(json!({ "message": "I'm a teapot" }));
}

#[tokio::test]
async fn invalid_down_arguments_are_refused_cleanly() {
    let dir = TempDir::new().unwrap();
    let app = base_builder(dir.path()).create();

    for invalid in [
        "down --status=99",
        "down --status=100",
        "down --status=600",
        "down --status=999",
    ] {
        app.command(invalid)
            .await
            .assert_exit_code(1)
            .assert_error_output_contains("Invalid HTTP status code");
        assert!(!app.is_down_for_maintenance().await.unwrap());
    }

    app.command("down --secret=\"\"")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("--secret");
    app.command("down --redirect=\"\"")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("--redirect");
    assert!(!app.is_down_for_maintenance().await.unwrap());
}

#[tokio::test]
async fn redirect_avoids_infinite_loop_on_target_path() {
    let dir = TempDir::new().unwrap();
    let app = base_builder(dir.path()).create();

    app.command("down --redirect=/maintenance --retry=120 --refresh=30")
        .await
        .assert_successful();

    app.get("/")
        .await
        .assert_redirect_to("/maintenance")
        .assert_header("retry-after", "120")
        .assert_header("refresh", "30");

    // Visiting the redirect target itself must not redirect back to itself...
    app.get("/maintenance")
        .await
        .assert_status(503)
        .assert_header_missing("location")
        .assert_header("retry-after", "120")
        .assert_header("refresh", "30");

    // When the redirect target is excepted, visitors land on the maintenance route cleanly...
    let excepted = base_builder(dir.path())
        .with_middleware(|middleware, _| {
            middleware.replace(PreventRequestsDuringMaintenance::except(["maintenance"]));
        })
        .create();

    excepted.get("/").await.assert_redirect_to("/maintenance");
    excepted
        .get("/maintenance")
        .await
        .assert_ok()
        .assert_see("scheduled maintenance page");

    // External URLs always redirect cleanly...
    app.command("up").await.assert_successful();
    app.command("down --redirect=https://status.example.com")
        .await
        .assert_successful();
    app.get("/").await.assert_redirect_to("https://status.example.com");
}

#[tokio::test]
async fn secret_sets_signed_httponly_bypass_cookie_and_rejects_invalid_cookies() {
    let dir = TempDir::new().unwrap();
    let app = base_builder(dir.path()).create();

    app.command("down --secret=my-secret").await.assert_successful();

    app.get("/").await.assert_status(503);

    // Visiting /<secret> sets a signed HttpOnly cookie and redirects to `/`...
    let bypass = app.get("/my-secret").await;
    bypass.assert_redirect_to("/");

    let set_cookie = bypass
        .headers()
        .get(header::SET_COOKIE)
        .expect("bypass sets cookie")
        .to_str()
        .unwrap();
    assert!(set_cookie.starts_with("laravel_maintenance="), "{set_cookie}");
    assert!(set_cookie.contains("HttpOnly"), "{set_cookie}");
    assert!(set_cookie.contains("Path=/"), "{set_cookie}");

    let cookie_value = bypass.cookie("laravel_maintenance").expect("bypass cookie value");

    // Subsequent web and API requests with the cookie succeed...
    app.get("/")
        .cookie("laravel_maintenance", &cookie_value)
        .await
        .assert_ok()
        .assert_see("welcome home");
    app.get("/api/users")
        .header("accept", "application/json")
        .cookie("laravel_maintenance", &cookie_value)
        .await
        .assert_ok()
        .assert_json(json!({ "users": ["taylor"] }));

    // Tampered or malformed cookies are rejected...
    let mut tampered = cookie_value.clone();
    tampered.push('x');
    app.get("/")
        .cookie("laravel_maintenance", &tampered)
        .await
        .assert_status(503);
    app.get("/")
        .cookie("laravel_maintenance", "not-a-valid-cookie")
        .await
        .assert_status(503);

    // Still valid before 12 hours, rejected once expired...
    app.travel(11.hours());
    app.get("/")
        .cookie("laravel_maintenance", &cookie_value)
        .await
        .assert_ok();
    app.travel(2.hours());
    app.get("/")
        .cookie("laravel_maintenance", &cookie_value)
        .await
        .assert_status(503);
    app.travel_back();

    // A cookie from a previous maintenance secret is rejected when a new secret is active...
    app.command("up").await.assert_successful();
    app.command("down --secret=new-secret").await.assert_successful();
    app.get("/")
        .cookie("laravel_maintenance", &cookie_value)
        .await
        .assert_status(503);

    // And a cookie is rejected when maintenance mode has no secret...
    app.command("up").await.assert_successful();
    app.command("down").await.assert_successful();
    app.get("/")
        .cookie("laravel_maintenance", &cookie_value)
        .await
        .assert_status(503);
}

#[tokio::test]
async fn with_secret_generates_a_usable_bypass_token() {
    let dir = TempDir::new().unwrap();
    let app = base_builder(dir.path()).create();

    let output = app.command("down --with-secret").await;
    output
        .assert_successful()
        .assert_error_output_contains("Application is now in maintenance mode.")
        .assert_error_output_contains("You may bypass maintenance mode via: https://example.com/");

    let secret = output
        .error_output()
        .split("https://example.com/")
        .nth(1)
        .expect("bypass URL printed")
        .split_whitespace()
        .next()
        .expect("secret token present")
        .to_owned();
    assert!(!secret.is_empty());

    app.get("/").await.assert_status(503);

    let bypass = app.get(format!("/{secret}")).await;
    bypass.assert_redirect_to("/");
    app.get("/")
        .with_cookies_from(&bypass)
        .await
        .assert_ok()
        .assert_see("welcome home");
}

#[tokio::test]
async fn except_patterns_allow_matching_routes_during_maintenance() {
    let dir = TempDir::new().unwrap();
    let app = base_builder(dir.path())
        .with_middleware(|middleware, _| {
            middleware.replace(PreventRequestsDuringMaintenance::except(["status", "webhooks/*"]));
        })
        .create();

    app.command("down").await.assert_successful();

    app.get("/status").await.assert_ok().assert_see("status ok");
    app.get("/webhooks/stripe").await.assert_ok().assert_see("stripe ok");
    app.get("/webhooks/github/events")
        .await
        .assert_ok()
        .assert_see("github ok");

    app.get("/").await.assert_status(503);
    app.get("/api/users")
        .header("accept", "application/json")
        .await
        .assert_status(503);
}

#[tokio::test]
async fn cache_driver_works_end_to_end_with_default_and_named_stores() {
    let dir = TempDir::new().unwrap();
    let app = base_builder(dir.path())
        .with_env("APP_MAINTENANCE_DRIVER", "cache")
        .with_env("APP_MAINTENANCE_STORE", "maintenance_store")
        .with_config(|config, _| {
            config.cache.add_store("maintenance_store", StoreConfig::Memory);
        })
        .create();

    assert!(!app.is_down_for_maintenance().await.unwrap());

    app.command("down --secret=cache-secret --retry=45")
        .await
        .assert_successful();

    // Cache driver does not create the local file...
    assert!(!dir.path().join("storage/framework/down").exists());
    assert!(app.is_down_for_maintenance().await.unwrap());

    app.get("/").await.assert_status(503).assert_header("retry-after", "45");

    let bypass = app.get("/cache-secret").await;
    bypass.assert_redirect_to("/");
    app.get("/")
        .with_cookies_from(&bypass)
        .await
        .assert_ok()
        .assert_see("welcome home");

    app.command("up").await.assert_successful();
    assert!(!app.is_down_for_maintenance().await.unwrap());
    app.get("/").await.assert_ok().assert_see("welcome home");
}

#[tokio::test]
async fn health_endpoint_stays_reachable_during_maintenance() {
    let dir = TempDir::new().unwrap();
    let app = base_builder(dir.path())
        .with_routing(|routing, _| {
            routing.health("/up");
        })
        .create();

    app.command("down").await.assert_successful();

    app.get("/up").await.assert_ok();
    app.request(laravel::http::Method::HEAD, "/up").await.assert_ok();
    app.get("/").await.assert_status(503);

    // Custom health path also stays reachable...
    let custom_health = base_builder(dir.path())
        .with_routing(|routing, _| {
            routing.health("/healthz");
        })
        .create();
    custom_health.get("/healthz").await.assert_ok();
    custom_health.get("/").await.assert_status(503);
}

#[tokio::test]
async fn down_and_up_are_idempotent_and_dispatch_events_once_per_transition() {
    let dir = TempDir::new().unwrap();
    let enabled = Arc::new(AtomicUsize::new(0));
    let disabled = Arc::new(AtomicUsize::new(0));
    let reported = Arc::new(AtomicUsize::new(0));

    let enabled_count = Arc::clone(&enabled);
    let disabled_count = Arc::clone(&disabled);
    let reported_count = Arc::clone(&reported);

    let app = base_builder(dir.path())
        .with_events(move |events, _| {
            let enabled = Arc::clone(&enabled_count);
            let disabled = Arc::clone(&disabled_count);
            events.listen(move |_: Event<MaintenanceModeEnabled>| {
                let enabled = Arc::clone(&enabled);
                async move {
                    enabled.fetch_add(1, Ordering::SeqCst);
                }
            });
            events.listen(move |_: Event<MaintenanceModeDisabled>| {
                let disabled = Arc::clone(&disabled);
                async move {
                    disabled.fetch_add(1, Ordering::SeqCst);
                }
            });
        })
        .with_errors(move |errors, _| {
            let reported = Arc::clone(&reported_count);
            errors.report::<DownForMaintenance>(move |_| {
                reported.fetch_add(1, Ordering::SeqCst);
            });
        })
        .create();

    // `up` when already up is idempotent...
    app.command("up")
        .await
        .assert_successful()
        .assert_error_output_contains("Application is already up.");
    assert_eq!(disabled.load(Ordering::SeqCst), 0);

    // First `down` transitions and dispatches event...
    app.command("down --retry=90").await.assert_successful();
    assert_eq!(enabled.load(Ordering::SeqCst), 1);

    // Second `down` is idempotent, preserves existing payload, and doesn't re-dispatch...
    app.command("down --retry=10")
        .await
        .assert_successful()
        .assert_error_output_contains("Application is already down.");
    assert_eq!(enabled.load(Ordering::SeqCst), 1);
    app.get("/").await.assert_status(503).assert_header("retry-after", "90");

    // Maintenance 503 responses are not reported to error reporters...
    assert_eq!(reported.load(Ordering::SeqCst), 0);

    // First `up` transitions and dispatches event...
    app.command("up").await.assert_successful();
    assert_eq!(disabled.load(Ordering::SeqCst), 1);

    // Second `up` is idempotent...
    app.command("up")
        .await
        .assert_successful()
        .assert_error_output_contains("Application is already up.");
    assert_eq!(disabled.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn corrupted_down_file_fails_closed_with_503() {
    let dir = TempDir::new().unwrap();
    let app = base_builder(dir.path()).create();

    let path = dir.path().join("storage/framework/down");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "not valid json").unwrap();

    assert!(app.is_down_for_maintenance().await.unwrap());
    app.get("/").await.assert_status(503).assert_see("Service Unavailable");
}
