//! The cache: `laravel::cache`, its stores and locks.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use laravel::Application;
use laravel::cache::{self, LockTimeout, NotAnInteger, Overflow};
use laravel::config::Env;
use laravel::config::cache::Driver;
use laravel::time::ToSpan;

const MINUTE: Duration = Duration::from_secs(60);

fn app() -> Application {
    Application::configure()
        .with_env(Env::from_iter([("CACHE_STORE", "array")]))
        .create()
}

#[tokio::test]
async fn values_round_trip_through_the_default_store() {
    app()
        .scope(async {
            assert!(cache::put("greeting", "Hello", MINUTE).await.unwrap());
            assert_eq!(
                cache::get::<String>("greeting").await.unwrap().as_deref(),
                Some("Hello")
            );
            assert!(cache::has("greeting").await.unwrap());

            assert_eq!(cache::get::<String>("nothing").await.unwrap(), None);
            assert!(cache::missing("nothing").await.unwrap());
        })
        .await;
}

#[tokio::test]
async fn structured_values_are_kept_as_json() {
    #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
    struct Plan {
        name: String,
        seats: u32,
    }

    app()
        .scope(async {
            let plan = Plan {
                name: "team".to_owned(),
                seats: 5,
            };
            cache::forever("plan", &plan).await.unwrap();

            assert_eq!(cache::get::<Plan>("plan").await.unwrap(), Some(plan));
        })
        .await;
}

#[tokio::test]
async fn values_of_another_type_are_errors() {
    app()
        .scope(async {
            cache::forever("count", &1).await.unwrap();

            let error = cache::get::<String>("count").await.unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("The cached value at `count` isn't a `alloc::string::String`")
            );
        })
        .await;
}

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
async fn ttls_with_no_time_left_forget_the_value() {
    app()
        .scope(async {
            cache::forever("old", &1).await.unwrap();

            assert!(!cache::put("old", &2, Duration::ZERO).await.unwrap());
            assert!(cache::missing("old").await.unwrap());

            assert!(
                !cache::put("past", &1, laravel::now().checked_sub(1.hour()).unwrap())
                    .await
                    .unwrap()
            );
            assert!(cache::missing("past").await.unwrap());
        })
        .await;
}

#[tokio::test]
async fn remember_computes_a_missing_value_once() {
    app()
        .scope(async {
            let calls = AtomicUsize::new(0);
            for _ in 0..3 {
                let value = cache::remember("answer", MINUTE, || async {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(42)
                })
                .await
                .unwrap();
                assert_eq!(value, 42);
            }
            assert_eq!(calls.load(Ordering::SeqCst), 1);

            let value: i32 = cache::remember_forever("forever", || async { Ok(7) }).await.unwrap();
            assert_eq!(value, 7);
            assert_eq!(cache::get::<i32>("forever").await.unwrap(), Some(7));
        })
        .await;
}

#[tokio::test]
async fn remember_doesnt_keep_failures() {
    app()
        .scope(async {
            let failed = cache::remember::<i32, _, _>("flaky", MINUTE, || async { laravel::abort!(503) }).await;

            assert_eq!(failed.unwrap_err().status(), 503);
            assert!(cache::missing("flaky").await.unwrap());
        })
        .await;
}

#[tokio::test]
async fn add_only_keeps_missing_values() {
    app()
        .scope(async {
            assert!(cache::add("first", &1, MINUTE).await.unwrap());
            assert!(!cache::add("first", &2, MINUTE).await.unwrap());
            assert_eq!(cache::get::<i32>("first").await.unwrap(), Some(1));
        })
        .await;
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
async fn counters_increment_and_keep_their_expiry() {
    let app = app();
    app.freeze_time();

    app.scope(async {
        assert_eq!(cache::increment("visits", 1).await.unwrap(), 1);
        assert_eq!(cache::increment("visits", 5).await.unwrap(), 6);
        assert_eq!(cache::decrement("visits", 2).await.unwrap(), 4);
        assert_eq!(cache::get::<i64>("visits").await.unwrap(), Some(4));

        cache::put("expiring", &10, MINUTE).await.unwrap();
        assert_eq!(cache::increment("expiring", 1).await.unwrap(), 11);
    })
    .await;

    app.travel(2.minutes());
    assert_eq!(app.scope(cache::get::<i64>("expiring")).await.unwrap(), None);
}

#[tokio::test]
async fn incrementing_a_non_integer_is_an_error() {
    app()
        .scope(async {
            cache::forever("name", "Taylor").await.unwrap();

            let error = cache::increment("name", 1).await.unwrap_err();
            assert!(error.is::<NotAnInteger>());
        })
        .await;
}

#[tokio::test]
async fn several_values_are_read_and_written_at_once() {
    app()
        .scope(async {
            cache::put_many([("a", 1), ("b", 2)], MINUTE).await.unwrap();

            assert_eq!(
                cache::many::<i32>(&["a", "missing", "b"]).await.unwrap(),
                [Some(1), None, Some(2)]
            );
        })
        .await;
}

#[tokio::test]
async fn values_are_pulled_forgotten_and_flushed() {
    app()
        .scope(async {
            cache::forever("once", &1).await.unwrap();
            assert_eq!(cache::pull::<i32>("once").await.unwrap(), Some(1));
            assert!(cache::missing("once").await.unwrap());

            cache::forever("gone", &1).await.unwrap();
            assert!(cache::forget("gone").await.unwrap());
            assert!(!cache::forget("gone").await.unwrap());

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
async fn locks_are_held_by_one_owner_at_a_time() {
    app()
        .scope(async {
            let first = cache::lock("report", MINUTE);
            let second = cache::lock("report", MINUTE);

            let guard = first.acquire().await.unwrap().expect("acquired");
            assert!(first.is_owned().await.unwrap());
            assert!(second.acquire().await.unwrap().is_none());

            assert!(!second.release().await.unwrap(), "only the owner releases it");
            assert!(guard.release().await.unwrap());
            assert!(second.acquire().await.unwrap().is_some());
        })
        .await;
}

#[tokio::test]
async fn dropping_a_guard_releases_the_lock() {
    app()
        .scope(async {
            let lock = cache::lock("report", MINUTE);

            let result: laravel::Result<()> = async {
                let _guard = lock.acquire().await?.expect("acquired");
                laravel::abort!(500)
            }
            .await;
            assert!(result.is_err());

            for _ in 0..100 {
                if !lock.is_owned().await.unwrap() {
                    break;
                }
                tokio::task::yield_now().await;
            }
            assert!(!lock.is_owned().await.unwrap(), "an early return released it");
        })
        .await;
}

#[tokio::test]
async fn kept_locks_stay_held_for_another_owner() {
    app()
        .scope(async {
            let lock = cache::lock("job", MINUTE).acquire().await.unwrap().unwrap().keep();
            tokio::task::yield_now().await;
            assert!(lock.is_owned().await.unwrap());

            assert!(cache::restore_lock("job", lock.owner()).release().await.unwrap());
            assert!(!lock.is_owned().await.unwrap());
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
async fn running_with_a_lock_releases_it() {
    app()
        .scope(async {
            let lock = cache::lock("task", MINUTE);

            assert_eq!(lock.run(|| async { Ok(1) }).await.unwrap(), Some(1));
            assert!(!lock.is_owned().await.unwrap());

            let held = cache::lock("task", MINUTE).acquire().await.unwrap().unwrap();
            assert_eq!(lock.run(|| async { Ok(2) }).await.unwrap(), None);
            held.release().await.unwrap();

            let failed = lock.run::<(), _, _>(|| async { laravel::abort!(500) }).await;
            assert!(failed.is_err());
            assert!(
                lock.acquire().await.unwrap().is_some(),
                "a failed task releases the lock"
            );
        })
        .await;
}

#[tokio::test]
async fn blocking_waits_for_the_lock() {
    app()
        .scope(async {
            let held = cache::lock("busy", None).acquire().await.unwrap().unwrap();

            let waiting = cache::lock("busy", MINUTE);
            let error = waiting.block(Duration::from_millis(300)).await.unwrap_err();
            assert!(error.is::<LockTimeout>());

            let release = async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                held.release().await.unwrap();
            };
            let (blocked, ()) = tokio::join!(waiting.block(Duration::from_secs(2)), release);
            let _guard = blocked.unwrap();
            assert!(waiting.is_owned().await.unwrap());
        })
        .await;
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
async fn helpers_find_the_application_when_awaited() {
    let get = cache::get::<i32>("key");

    assert_eq!(app().scope(get).await.unwrap(), None);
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
async fn counters_that_would_overflow_are_errors() {
    app()
        .scope(async {
            cache::forever("big", &i64::MAX).await.unwrap();
            assert!(cache::increment("big", 1).await.unwrap_err().is::<Overflow>());

            assert!(cache::decrement("small", i64::MIN).await.unwrap_err().is::<Overflow>());
        })
        .await;
}

#[tokio::test]
async fn ttls_too_long_to_hold_are_kept_forever() {
    app()
        .scope(async {
            assert!(cache::put("long", &1, Duration::MAX).await.unwrap());
            assert_eq!(cache::get::<i32>("long").await.unwrap(), Some(1));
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

/// Remember `key` from `callers` at once, each computing after `delay` with
/// `compute`, and count the computations.
async fn remember_at_once(
    callers: usize,
    delay: Duration,
    compute: impl Fn(usize) -> laravel::Result<usize> + Copy,
) -> (Vec<laravel::Result<usize>>, usize) {
    let calls = AtomicUsize::new(0);
    let results = futures_util::future::join_all((0..callers).map(|_| {
        cache::remember("hot", MINUTE, || async {
            let call = calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(delay).await;
            compute(call)
        })
    }))
    .await;

    (results, calls.load(Ordering::SeqCst))
}

#[tokio::test]
async fn callers_missing_a_key_at_once_share_one_computation() {
    app()
        .scope(async {
            let (results, calls) = remember_at_once(50, Duration::from_millis(20), Ok).await;

            assert_eq!(calls, 1);
            assert!(results.into_iter().all(|result| result.unwrap() == 0));
        })
        .await;
}

#[tokio::test]
async fn when_the_first_computation_fails_the_others_compute_their_own() {
    app()
        .scope(async {
            let (results, calls) = remember_at_once(5, Duration::from_millis(20), |call| {
                if call == 0 { Err(laravel::abort(503)) } else { Ok(call) }
            })
            .await;

            assert_eq!(results.iter().filter(|result| result.is_err()).count(), 1);
            assert_eq!(calls, 5, "the rest ran their own, rather than wait on each other");
        })
        .await;
}

#[tokio::test]
async fn a_cancelled_computation_doesnt_hold_up_later_ones() {
    app()
        .scope(async {
            let stuck = cache::remember("hot", MINUTE, || async {
                std::future::pending::<()>().await;
                Ok(0)
            });
            assert!(tokio::time::timeout(Duration::from_millis(20), stuck).await.is_err());

            let (results, calls) = remember_at_once(10, Duration::from_millis(20), Ok).await;
            assert_eq!(calls, 1, "the next callers share a computation again");
            assert!(results.into_iter().all(|result| result.is_ok()));
        })
        .await;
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

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct PlanV2 {
    name: String,
    seats: u32,
}

#[tokio::test]
async fn values_cached_as_another_type_are_computed_again() {
    app()
        .scope(async {
            // As an earlier release cached it, before `seats` was added.
            cache::forever("plan", &serde_json::json!({ "name": "team" }))
                .await
                .unwrap();
            assert!(cache::get::<PlanV2>("plan").await.is_err(), "get still says so");

            let plan = cache::remember("plan", MINUTE, || async {
                Ok(PlanV2 {
                    name: "team".to_owned(),
                    seats: 5,
                })
            })
            .await
            .unwrap();

            assert_eq!(plan.seats, 5);
            assert_eq!(cache::get::<PlanV2>("plan").await.unwrap(), Some(plan), "and replaced");
        })
        .await;
}

#[tokio::test]
async fn flexible_values_cached_as_another_type_are_computed_again() {
    app()
        .scope(async {
            let window = (Duration::from_secs(5), Duration::from_secs(10));
            cache::flexible("stats", window, || async { Ok("old shape".to_owned()) })
                .await
                .unwrap();

            let stats = cache::flexible("stats", window, || async { Ok(42_u32) }).await.unwrap();

            assert_eq!(stats, 42);
        })
        .await;
}
