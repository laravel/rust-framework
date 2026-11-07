use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use laravel::Application;
use laravel::config::Env;
use laravel::http::client::{self, Backoff};
use laravel::time::{Timestamp, ToSpan};

use crate::http_client::serve;

async fn server() -> (String, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let (unavailable, limited) = (Arc::clone(&hits), Arc::clone(&hits));
    let router = axum::Router::new()
        .route(
            "/slow",
            get(|| async { tokio::time::sleep(Duration::from_secs(5)).await }),
        )
        .route(
            "/unavailable",
            get(move || async move {
                unavailable.fetch_add(1, Ordering::SeqCst);
                StatusCode::SERVICE_UNAVAILABLE
            }),
        )
        .route(
            "/limited",
            get(move || async move {
                match limited.fetch_add(1, Ordering::SeqCst) {
                    0 => (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "1")]).into_response(),
                    _ => "done".into_response(),
                }
            }),
        );

    (serve(router).await, hits)
}

fn application() -> Application {
    Application::configure().replace_env(Env::default()).create()
}

#[tokio::test]
async fn a_total_timeout_cuts_an_attempt_short() {
    let (url, _) = server().await;
    let app = application();
    app.scope(async || {
        let started = Instant::now();
        let error = client::get(format!("{url}/slow"))
            .timeout(10.seconds())
            .retry(3, Duration::ZERO)
            .total_timeout(200.milliseconds())
            .await
            .unwrap_err();

        assert!(error.is_timeout(), "{error:?}");
        assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    })
    .await;
}

#[tokio::test]
async fn retries_stop_when_the_next_wait_would_outlast_the_total_timeout() {
    let (url, hits) = server().await;
    let app = application();
    app.scope(async || {
        let started = Instant::now();
        let error = client::get(format!("{url}/unavailable"))
            .retry(5, Backoff::exponential(100.milliseconds()))
            .total_timeout(250.milliseconds())
            .await
            .unwrap_err();

        assert_eq!(
            error.response().map(|response| response.status()),
            Some(StatusCode::SERVICE_UNAVAILABLE)
        );
        assert_eq!(hits.load(Ordering::SeqCst), 2, "the second wait of 200ms doesn't fit");
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "{:?}",
            started.elapsed()
        );
    })
    .await;
}

#[tokio::test]
async fn retry_after_replaces_the_backoff() {
    let (url, hits) = server().await;
    let app = application();
    app.scope(async || {
        let started = Instant::now();
        let response = client::get(format!("{url}/limited"))
            .retry(2, 10.milliseconds())
            .await
            .unwrap();

        assert_eq!(response.text(), "done");
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert!(started.elapsed() >= Duration::from_secs(1), "{:?}", started.elapsed());
    })
    .await;
}

#[tokio::test]
async fn retry_after_beyond_the_timeout_returns_the_response_without_a_total_timeout() {
    let app = application();
    app.scope(async || {
        let http = client::fake().with(
            "example.com/*",
            client::sequence()
                .push(client::response().status(429).header("retry-after", "3600"))
                .push("done"),
        );

        let error = client::get("https://example.com/rates")
            .retry(3, 100.milliseconds())
            .timeout(10.seconds())
            .await
            .unwrap_err();

        assert_eq!(error.response().map(|response| response.status().as_u16()), Some(429));
        http.assert_sent_count(1);
    })
    .await;
}

#[tokio::test]
async fn retry_after_beyond_the_total_timeout_returns_the_response() {
    let app = application();
    app.travel_to(Timestamp::from_second(1_445_412_480).unwrap());
    app.scope(async || {
        let http = client::fake().with(
            "example.com/*",
            client::sequence()
                .push(client::response().status(429).header("retry-after", "30"))
                .push(
                    client::response()
                        .status(503)
                        .header("retry-after", "Wed, 21 Oct 2015 07:28:30 GMT"),
                )
                .push("done"),
        );

        for _ in 0..2 {
            let error = client::get("https://example.com/rates")
                .retry(3, 100.milliseconds())
                .total_timeout(5.seconds())
                .await
                .unwrap_err();
            assert!(error.response().is_some(), "{error:?}");
        }

        http.assert_sent_count(2);
    })
    .await;
}
