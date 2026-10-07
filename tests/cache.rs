//! The cache: `laravel::cache`, its stores and locks.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use laravel::Application;
use laravel::cache;
use laravel::config::Env;
use laravel::config::cache::Driver;
use laravel::time::ToSpan;
use support::cache::{MINUTE, remember_at_once};

fn app() -> Application {
    Application::configure()
        .with_env(Env::from_iter([("CACHE_STORE", "array")]))
        .create()
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "the shared tests skip stores that return `None`"
)]
fn store() -> Option<Application> {
    Some(app())
}

cache_contract!(store);

#[tokio::test]
async fn values_expire_with_the_applications_clock() {
    let app = app();
    app.freeze_time();

    app.scope(async { cache::put("short", &1, 10.minutes()).await.unwrap() })
        .await;
    app.travel(9.minutes());
    assert_eq!(app.scope(cache::get::<i32>("short")).await.unwrap(), Some(1));

    app.travel(2.minutes());
    assert_eq!(app.scope(cache::get::<i32>("short")).await.unwrap(), None);
}

#[tokio::test]
async fn expired_values_can_be_added_again() {
    let app = app();
    app.freeze_time();

    app.scope(async { cache::add("slot", &1, MINUTE).await.unwrap() }).await;
    app.travel(2.minutes());

    assert!(app.scope(cache::add("slot", &2, MINUTE)).await.unwrap());
}

#[tokio::test]
async fn counters_keep_their_expiry() {
    let app = app();
    app.freeze_time();

    app.scope(async {
        cache::put("expiring", &10, MINUTE).await.unwrap();
        assert_eq!(cache::increment("expiring", 1).await.unwrap(), 11);
    })
    .await;

    app.travel(2.minutes());
    assert_eq!(app.scope(cache::get::<i64>("expiring")).await.unwrap(), None);
}

#[tokio::test]
async fn values_are_flushed() {
    app()
        .scope(async {
            cache::forever("flushed", &1).await.unwrap();
            assert!(cache::flush().await.unwrap());
            assert!(cache::missing("flushed").await.unwrap());
        })
        .await;
}

#[tokio::test]
async fn touch_extends_a_values_time() {
    let app = app();
    app.freeze_time();

    app.scope(async {
        cache::put("session", &1, MINUTE).await.unwrap();
        assert!(cache::touch("session", 10.minutes()).await.unwrap());
        assert!(!cache::touch("missing", 10.minutes()).await.unwrap());
    })
    .await;
    app.travel(5.minutes());

    assert_eq!(app.scope(cache::get::<i32>("session")).await.unwrap(), Some(1));
}

#[tokio::test]
async fn each_application_has_its_own_array_store() {
    app().scope(cache::forever("mine", &1)).await.unwrap();

    assert!(app().scope(cache::missing("mine")).await.unwrap());
}

#[tokio::test]
async fn the_null_store_keeps_nothing() {
    // `CACHE_STORE=null` is unset, as `env('CACHE_STORE')` is `null` in PHP Laravel.
    let app = Application::configure()
        .with_config(|config, _| config.cache.store = Driver::Null)
        .create();

    app.scope(async {
        assert!(!cache::put("key", &1, MINUTE).await.unwrap());
        assert!(cache::missing("key").await.unwrap());

        let calls = AtomicUsize::new(0);
        for _ in 0..2 {
            cache::remember("key", MINUTE, || async { Ok(calls.fetch_add(1, Ordering::SeqCst)) })
                .await
                .unwrap();
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        assert!(cache::lock("anything", MINUTE).acquire().await.unwrap().is_some());
    })
    .await;
}

#[tokio::test]
async fn other_stores_are_used_by_driver() {
    app()
        .scope(async {
            cache::store(Driver::Null).forever("key", &1).await.unwrap();
            assert!(cache::missing("key").await.unwrap());

            cache::store(Driver::Array).forever("key", &1).await.unwrap();
            assert!(cache::has("key").await.unwrap());
        })
        .await;
}

#[tokio::test]
async fn locks_expire() {
    let app = app();
    app.freeze_time();

    app.scope(async { cache::lock("report", MINUTE).acquire().await.unwrap().unwrap().keep() })
        .await;
    app.travel(2.minutes());

    let acquired = app
        .scope(async {
            cache::lock("report", MINUTE)
                .acquire()
                .await
                .unwrap()
                .map(|guard| guard.keep())
        })
        .await;
    assert!(acquired.is_some());
}

#[tokio::test]
async fn locks_without_a_ttl_never_expire() {
    let app = app();
    app.freeze_time();

    app.scope(async { cache::lock("report", None).acquire().await.unwrap().unwrap().keep() })
        .await;
    app.travel(1.year());

    let acquired = app
        .scope(async {
            cache::lock("report", MINUTE)
                .acquire()
                .await
                .unwrap()
                .map(|guard| guard.keep())
        })
        .await;
    assert!(acquired.is_none());
}

#[tokio::test]
async fn locks_are_refreshed_by_their_owner() {
    let app = app();
    app.freeze_time();
    let guard = app
        .scope(async { cache::lock("report", MINUTE).acquire().await.unwrap().unwrap() })
        .await;

    app.travel(50.seconds());
    app.scope(async { assert!(guard.refresh().await.unwrap()) }).await;
    app.travel(50.seconds());

    let lock = guard.keep();
    assert!(app.scope(lock.is_owned()).await.unwrap());
}

#[tokio::test]
async fn flexible_values_are_refreshed_in_the_background_once_stale() {
    let app = app();
    app.freeze_time();
    let calls = Arc::new(AtomicUsize::new(0));
    let flexible = |calls: Arc<AtomicUsize>| async move {
        cache::flexible(
            "stats",
            (Duration::from_secs(5), Duration::from_secs(10)),
            move || async move { Ok(calls.fetch_add(1, Ordering::SeqCst)) },
        )
        .await
        .unwrap()
    };

    assert_eq!(
        app.scope(flexible(Arc::clone(&calls))).await,
        0,
        "computed when missing"
    );
    app.travel(3.seconds());
    assert_eq!(app.scope(flexible(Arc::clone(&calls))).await, 0, "fresh");

    app.travel(4.seconds());
    assert_eq!(
        app.scope(flexible(Arc::clone(&calls))).await,
        0,
        "stale, while it refreshes"
    );
    for _ in 0..100 {
        if calls.load(Ordering::SeqCst) == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(app.scope(flexible(Arc::clone(&calls))).await, 1, "refreshed");

    app.travel(20.seconds());
    assert_eq!(
        app.scope(flexible(Arc::clone(&calls))).await,
        2,
        "recomputed once expired"
    );
}

#[tokio::test]
#[should_panic(expected = "`laravel::cache::get()` can only be used inside the application")]
async fn helpers_need_the_application() {
    let _ = cache::get::<i32>("key").await;
}

#[tokio::test]
async fn flushing_leaves_locks() {
    app()
        .scope(async {
            let _guard = cache::lock("report", MINUTE).acquire().await.unwrap().unwrap();
            cache::flush().await.unwrap();

            assert!(cache::lock("report", MINUTE).acquire().await.unwrap().is_none());
        })
        .await;
}

#[tokio::test]
async fn a_failed_background_refresh_doesnt_stop_later_ones() {
    let app = app();
    app.freeze_time();
    let calls = Arc::new(AtomicUsize::new(0));
    let flexible = |calls: Arc<AtomicUsize>| async move {
        cache::flexible(
            "stats",
            (Duration::from_secs(5), Duration::from_secs(10)),
            move || async move {
                let call = calls.fetch_add(1, Ordering::SeqCst);
                assert_ne!(call, 1, "the first refresh dies");
                Ok(call)
            },
        )
        .await
        .unwrap()
    };
    let settle = || async { tokio::time::sleep(Duration::from_millis(50)).await };

    app.scope(flexible(Arc::clone(&calls))).await;
    app.travel(6.seconds());
    app.scope(flexible(Arc::clone(&calls))).await;
    settle().await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "the refresh ran, and died holding its lock"
    );

    app.travel(5.seconds());
    assert_eq!(
        app.scope(flexible(Arc::clone(&calls))).await,
        2,
        "recomputed once expired"
    );

    app.travel(6.seconds());
    app.scope(flexible(Arc::clone(&calls))).await;
    for _ in 0..100 {
        if calls.load(Ordering::SeqCst) == 4 {
            break;
        }
        settle().await;
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        4,
        "the lock expired, so it refreshed again"
    );
}

#[tokio::test]
async fn without_a_store_computations_run_side_by_side() {
    let app = Application::configure()
        .with_config(|config, _| config.cache.store = Driver::Null)
        .create();

    app.scope(async {
        let started = std::time::Instant::now();
        let (_, calls) = remember_at_once(10, Duration::from_millis(100), Ok).await;

        assert_eq!(calls, 10);
        assert!(started.elapsed() < Duration::from_millis(500), "not one after another");
    })
    .await;
}

#[cfg(not(feature = "redis"))]
#[test]
fn the_redis_store_says_it_needs_the_feature() {
    let error = Application::configure()
        .with_env(Env::from_iter([("CACHE_STORE", "redis")]))
        .try_create()
        .expect_err("the redis store isn't built in");

    let message = error.to_string();
    assert!(message.contains("`CACHE_STORE` is set to `redis`"), "{message}");
    assert!(message.contains("`redis` feature"), "{message}");
}
