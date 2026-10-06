//! `laravel::rate_limiter`: attempts counted in the cache, within a decay time.

use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::rate_limiter;
use laravel::time::ToSpan;

const MINUTE: Duration = Duration::from_secs(60);

fn app() -> Application {
    let app = Application::configure()
        .with_env(Env::from_iter([("CACHE_STORE", "array")]))
        .create();
    app.freeze_time();
    app
}

#[tokio::test]
async fn hits_are_counted() {
    app()
        .scope(async {
            assert_eq!(rate_limiter::attempts("k").await.unwrap(), 0);
            assert_eq!(rate_limiter::hit("k", MINUTE).await.unwrap(), 1);
            assert_eq!(rate_limiter::hit("k", MINUTE).await.unwrap(), 2);
            assert_eq!(rate_limiter::attempts("k").await.unwrap(), 2);
            assert_eq!(rate_limiter::attempts("other").await.unwrap(), 0);
        })
        .await;
}

#[tokio::test]
async fn a_key_is_limited_at_its_maximum() {
    app()
        .scope(async {
            for _ in 0..2 {
                rate_limiter::hit("k", MINUTE).await.unwrap();
            }
            assert!(!rate_limiter::too_many_attempts("k", 3).await.unwrap());
            assert_eq!(rate_limiter::remaining("k", 3).await.unwrap(), 1);

            rate_limiter::hit("k", MINUTE).await.unwrap();
            assert!(rate_limiter::too_many_attempts("k", 3).await.unwrap());
            assert_eq!(rate_limiter::remaining("k", 3).await.unwrap(), 0);

            rate_limiter::hit("k", MINUTE).await.unwrap();
            assert_eq!(rate_limiter::remaining("k", 3).await.unwrap(), 0);
        })
        .await;
}

#[tokio::test]
async fn attempts_start_over_when_the_decay_time_passes() {
    let app = app();

    app.scope(async {
        rate_limiter::hit("k", MINUTE).await.unwrap();
        rate_limiter::hit("k", MINUTE).await.unwrap();
        assert!(rate_limiter::too_many_attempts("k", 2).await.unwrap());
        assert_eq!(rate_limiter::available_in("k").await.unwrap(), MINUTE);
    })
    .await;

    app.travel(30.seconds());
    app.scope(async {
        assert_eq!(rate_limiter::available_in("k").await.unwrap(), Duration::from_secs(30));
        assert!(rate_limiter::too_many_attempts("k", 2).await.unwrap());
    })
    .await;

    app.travel(31.seconds());
    app.scope(async {
        assert_eq!(rate_limiter::available_in("k").await.unwrap(), Duration::ZERO);
        assert!(!rate_limiter::too_many_attempts("k", 2).await.unwrap());
        assert_eq!(rate_limiter::attempts("k").await.unwrap(), 0);
        assert_eq!(rate_limiter::hit("k", MINUTE).await.unwrap(), 1);
    })
    .await;
}

#[tokio::test]
async fn the_decay_time_starts_with_the_first_hit() {
    let app = app();

    app.scope(async { rate_limiter::hit("k", MINUTE).await.unwrap() }).await;
    app.travel(40.seconds());
    app.scope(async {
        rate_limiter::hit("k", MINUTE).await.unwrap();
        assert_eq!(rate_limiter::available_in("k").await.unwrap(), Duration::from_secs(20));
    })
    .await;
}

#[tokio::test]
async fn clearing_forgets_attempts_and_the_lockout() {
    app()
        .scope(async {
            rate_limiter::hit("k", MINUTE).await.unwrap();
            rate_limiter::clear("k").await.unwrap();

            assert_eq!(rate_limiter::attempts("k").await.unwrap(), 0);
            assert_eq!(rate_limiter::available_in("k").await.unwrap(), Duration::ZERO);
        })
        .await;
}

#[tokio::test]
async fn attempt_runs_the_callback_until_the_limit() {
    app()
        .scope(async {
            let ran = |n: i32| async move {
                rate_limiter::attempt("k", 2, MINUTE, || async move { n })
                    .await
                    .unwrap()
            };

            assert_eq!(ran(1).await, Some(1));
            assert_eq!(ran(2).await, Some(2));
            assert_eq!(ran(3).await, None);
            assert_eq!(
                rate_limiter::attempts("k").await.unwrap(),
                3,
                "refused attempts count too"
            );
        })
        .await;
}

#[tokio::test]
async fn partial_seconds_never_say_to_retry_now_while_limited() {
    let app = app();
    let decay = Duration::from_millis(1500);
    app.scope(async {
        rate_limiter::hit("k", decay).await.unwrap();
        rate_limiter::hit("k", decay).await.unwrap();
    })
    .await;
    app.travel(1.second());

    app.scope(async {
        assert!(rate_limiter::too_many_attempts("k", 2).await.unwrap());
        assert_eq!(
            rate_limiter::available_in("k").await.unwrap(),
            Duration::from_millis(500)
        );
    })
    .await;
}

#[tokio::test]
async fn concurrent_hits_are_counted_exactly() {
    app()
        .scope(async {
            let hits = futures_util::future::join_all((0..50).map(|_| rate_limiter::hit("k", MINUTE))).await;

            let mut counts: Vec<u64> = hits.into_iter().map(Result::unwrap).collect();
            counts.sort_unstable();
            assert_eq!(counts, (1..=50).collect::<Vec<u64>>());
        })
        .await;
}

#[tokio::test]
async fn concurrent_attempts_run_at_most_max_times() {
    app()
        .scope(async {
            let ran = futures_util::future::join_all(
                (0..20).map(|_| rate_limiter::attempt("k", 3, MINUTE, || async { tokio::task::yield_now().await })),
            )
            .await;

            assert_eq!(ran.into_iter().filter(|ran| matches!(ran, Ok(Some(())))).count(), 3);
        })
        .await;
}

#[tokio::test]
async fn hits_are_kept_as_the_value_at_the_key() {
    app()
        .scope(async {
            rate_limiter::hit("k", MINUTE).await.unwrap();
            rate_limiter::hit("k", MINUTE).await.unwrap();

            assert_eq!(laravel::cache::get::<u64>("k").await.unwrap(), Some(2));
            assert!(laravel::cache::missing("k:timer").await.unwrap(), "one key, no timer");
        })
        .await;
}
