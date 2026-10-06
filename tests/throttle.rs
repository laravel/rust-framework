//! `Throttle`: rate limits on routes, and the headers that say where a client stands.

use laravel::Application;
use laravel::config::Env;
use laravel::http::middleware::Throttle;
use laravel::rate_limiter;
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::time::ToSpan;

fn app() -> Application {
    let app = Application::configure()
        .with_env(Env::from_iter([("CACHE_STORE", "array")]))
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route
                    .get("/one", || async { "one" })
                    .middleware(Throttle::per_minute(2));
                route
                    .get("/two", || async { "two" })
                    .middleware(Throttle::per_minute(2));
                route
                    .get("/hourly", || async { "hourly" })
                    .middleware((Throttle::per_minute(5), Throttle::per_hour(3)));
                route
                    .get("/failing", || async { Err::<(), _>(laravel::abort(500)) })
                    .middleware(Throttle::per_minute(1));
                route
                    .get("/by-key", || async { "keyed" })
                    .middleware(Throttle::per_minute(1).by(|request| request.query("who").unwrap_or_default()));
            });
        })
        .create();
    app.freeze_time();
    app
}

#[tokio::test]
async fn responses_say_how_many_requests_are_left() {
    let app = app();

    app.get("/api/one")
        .await
        .assert_ok()
        .assert_header("x-ratelimit-limit", "2")
        .assert_header("x-ratelimit-remaining", "1");
    app.get("/api/one")
        .await
        .assert_ok()
        .assert_header("x-ratelimit-remaining", "0");
}

#[tokio::test]
async fn requests_over_the_limit_are_too_many_attempts() {
    let app = app();
    app.get("/api/one").await;
    app.get("/api/one").await;

    let response = app.get("/api/one").await;

    response
        .assert_status(429)
        .assert_header("retry-after", "60")
        .assert_header("x-ratelimit-limit", "2")
        .assert_header("x-ratelimit-remaining", "0")
        .assert_see("Too Many Attempts.");
    let reset: i64 = response.header("x-ratelimit-reset").unwrap().parse().unwrap();
    assert_eq!(
        reset,
        app.scope(async { laravel::now() }).await.timestamp().as_second() + 60
    );
}

#[tokio::test]
async fn the_limit_resets_when_time_passes() {
    let app = app();
    app.get("/api/one").await;
    app.get("/api/one").await;
    app.get("/api/one").await.assert_status(429);

    app.travel(30.seconds());
    app.get("/api/one")
        .await
        .assert_status(429)
        .assert_header("retry-after", "30");

    app.travel(31.seconds());
    app.get("/api/one")
        .await
        .assert_ok()
        .assert_header("x-ratelimit-remaining", "1");
}

#[tokio::test]
async fn clients_are_counted_apart() {
    let app = app();
    app.get("/api/one").await;
    app.get("/api/one").await;
    app.get("/api/one").await.assert_status(429);

    app.get("/api/one").with_ip([10, 0, 0, 2]).await.assert_ok();
}

#[tokio::test]
async fn routes_with_the_same_limit_share_it() {
    let app = app();
    app.get("/api/one").await;
    app.get("/api/two").await;

    app.get("/api/two").await.assert_status(429);
    app.get("/api/hourly").await.assert_ok();
}

#[tokio::test]
async fn the_error_is_json_for_api_requests() {
    let app = app();
    app.get("/api/one").await;
    app.get("/api/one").await;

    app.get("/api/one")
        .await
        .assert_status(429)
        .assert_json_path("message", "Too Many Attempts.");
}

#[tokio::test]
async fn a_route_with_two_throttles_reports_the_tightest() {
    let app = app();

    app.get("/api/hourly")
        .await
        .assert_ok()
        .assert_header("x-ratelimit-limit", "3")
        .assert_header("x-ratelimit-remaining", "2");
}

#[tokio::test]
async fn failed_requests_count_too() {
    let app = app();

    app.get("/api/failing").await.assert_server_error();
    app.get("/api/failing").await.assert_status(429);
}

#[tokio::test]
async fn requests_can_be_counted_by_a_key_of_your_own() {
    let app = app();

    app.get("/api/by-key?who=ann").await.assert_ok();
    app.get("/api/by-key?who=ann")
        .with_ip([10, 0, 0, 2])
        .await
        .assert_status(429);
    app.get("/api/by-key?who=bob").await.assert_ok();

    app.scope(async { rate_limiter::clear("ann").await.unwrap() }).await;
    app.get("/api/by-key?who=ann").await.assert_ok();
}

#[tokio::test]
async fn concurrent_requests_are_counted_exactly() {
    let app = app();

    let responses = futures_util::future::join_all((0..10).map(|_| app.get("/api/one").send())).await;

    let ok = responses.iter().filter(|response| response.status() == 200).count();
    assert_eq!(ok, 2);
}
