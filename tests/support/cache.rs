//! The behaviors every cache store shares, as tests each store's suite runs.
//!
//! None of them move the application's clock: a store such as Redis expires
//! keys on its own clock, so each suite tests expiry in its own way.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use laravel::cache;

pub const MINUTE: Duration = Duration::from_secs(60);

/// Remember `key` from `callers` at once, each computing after `delay` with
/// `compute`, and count the computations.
pub async fn remember_at_once(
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

/// The store-agnostic cache tests, as a `contract` module. Each runs in an
/// application from `$app`, a function in the calling module returning
/// `Option<impl Deref<Target = Application>>`; a test with no application
/// is skipped.
#[macro_export]
macro_rules! cache_contract {
    ($app:ident) => {
        mod contract {
            use std::sync::atomic::{AtomicUsize, Ordering};
            use std::time::Duration;

            use laravel::cache::{self, LockTimeout, NotAnInteger, Overflow};
            use laravel::time::ToSpan;

            use $crate::support::cache::{MINUTE, remember_at_once};

            #[tokio::test]
            async fn values_round_trip_through_the_default_store() {
                let Some(app) = super::$app() else { return };
                app.scope(async {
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

                let Some(app) = super::$app() else { return };
                app.scope(async {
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
                let Some(app) = super::$app() else { return };
                app.scope(async {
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
            async fn ttls_with_no_time_left_forget_the_value() {
                let Some(app) = super::$app() else { return };
                app.scope(async {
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
            async fn sub_millisecond_ttls_keep_the_value_briefly() {
                let Some(app) = super::$app() else { return };
                app.scope(async {
                    assert!(cache::put("brief", &1, Duration::from_micros(500)).await.unwrap());
                    assert!(cache::add("added", &1, Duration::from_micros(500)).await.unwrap());

                    tokio::time::sleep(Duration::from_millis(50)).await;
                    assert!(cache::missing("brief").await.unwrap());
                    assert!(cache::missing("added").await.unwrap());
                })
                .await;
            }

            #[tokio::test]
            async fn ttls_too_long_to_hold_are_kept_forever() {
                let Some(app) = super::$app() else { return };
                app.scope(async {
                    assert!(cache::put("long", &1, Duration::MAX).await.unwrap());
                    assert_eq!(cache::get::<i32>("long").await.unwrap(), Some(1));
                })
                .await;
            }

            #[tokio::test]
            async fn remember_computes_a_missing_value_once() {
                let Some(app) = super::$app() else { return };
                app.scope(async {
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
                let Some(app) = super::$app() else { return };
                app.scope(async {
                    let failed =
                        cache::remember::<i32, _, _>("flaky", MINUTE, || async { laravel::abort!(503) }).await;

                    assert_eq!(failed.unwrap_err().status(), 503);
                    assert!(cache::missing("flaky").await.unwrap());
                })
                .await;
            }

            #[tokio::test]
            async fn add_only_keeps_missing_values() {
                let Some(app) = super::$app() else { return };
                app.scope(async {
                    assert!(cache::add("first", &1, MINUTE).await.unwrap());
                    assert!(!cache::add("first", &2, MINUTE).await.unwrap());
                    assert_eq!(cache::get::<i32>("first").await.unwrap(), Some(1));
                })
                .await;
            }

            #[tokio::test]
            async fn counters_increment_and_decrement() {
                let Some(app) = super::$app() else { return };
                app.scope(async {
                    assert_eq!(cache::increment("visits", 1).await.unwrap(), 1);
                    assert_eq!(cache::increment("visits", 5).await.unwrap(), 6);
                    assert_eq!(cache::decrement("visits", 2).await.unwrap(), 4);
                    assert_eq!(cache::get::<i64>("visits").await.unwrap(), Some(4));

                    cache::put("expiring", &10, MINUTE).await.unwrap();
                    assert_eq!(cache::increment("expiring", 1).await.unwrap(), 11);
                })
                .await;
            }

            #[tokio::test]
            async fn incrementing_a_non_integer_is_an_error() {
                let Some(app) = super::$app() else { return };
                app.scope(async {
                    cache::forever("name", "Taylor").await.unwrap();

                    let error = cache::increment("name", 1).await.unwrap_err();
                    assert!(error.is::<NotAnInteger>());
                })
                .await;
            }

            #[tokio::test]
            async fn counters_that_would_overflow_are_errors() {
                let Some(app) = super::$app() else { return };
                app.scope(async {
                    cache::forever("big", &i64::MAX).await.unwrap();
                    assert!(cache::increment("big", 1).await.unwrap_err().is::<Overflow>());

                    assert!(cache::decrement("small", i64::MIN).await.unwrap_err().is::<Overflow>());
                })
                .await;
            }

            #[tokio::test]
            async fn several_values_are_read_and_written_at_once() {
                let Some(app) = super::$app() else { return };
                app.scope(async {
                    cache::put_many([("a", 1), ("b", 2)], MINUTE).await.unwrap();

                    assert_eq!(
                        cache::many::<i32>(&["a", "missing", "b"]).await.unwrap(),
                        [Some(1), None, Some(2)]
                    );
                })
                .await;
            }

            #[tokio::test]
            async fn values_are_pulled_and_forgotten() {
                let Some(app) = super::$app() else { return };
                app.scope(async {
                    cache::forever("once", &1).await.unwrap();
                    assert_eq!(cache::pull::<i32>("once").await.unwrap(), Some(1));
                    assert!(cache::missing("once").await.unwrap());
                    assert_eq!(cache::pull::<i32>("once").await.unwrap(), None);

                    cache::forever("gone", &1).await.unwrap();
                    assert!(cache::forget("gone").await.unwrap());
                    assert!(!cache::forget("gone").await.unwrap());
                })
                .await;
            }

            #[tokio::test]
            async fn locks_are_held_by_one_owner_at_a_time() {
                let Some(app) = super::$app() else { return };
                app.scope(async {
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
            async fn locks_dont_touch_values_of_the_same_name() {
                let Some(app) = super::$app() else { return };
                app.scope(async {
                    cache::put("report", "cached", MINUTE).await.unwrap();

                    let guard = cache::lock("report", MINUTE).acquire().await.unwrap();
                    assert!(guard.is_some(), "a value doesn't hold the lock");
                    assert_eq!(
                        cache::get::<String>("report").await.unwrap().as_deref(),
                        Some("cached")
                    );

                    cache::forget("report").await.unwrap();
                    assert!(cache::lock("report", MINUTE).acquire().await.unwrap().is_none());
                })
                .await;
            }

            #[tokio::test]
            async fn dropping_a_guard_releases_the_lock() {
                let Some(app) = super::$app() else { return };
                app.scope(async {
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
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    assert!(!lock.is_owned().await.unwrap(), "an early return released it");
                })
                .await;
            }

            #[tokio::test]
            async fn kept_locks_stay_held_for_another_owner() {
                let Some(app) = super::$app() else { return };
                app.scope(async {
                    let lock = cache::lock("job", MINUTE).acquire().await.unwrap().unwrap().keep();
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    assert!(lock.is_owned().await.unwrap());

                    assert!(cache::restore_lock("job", lock.owner()).release().await.unwrap());
                    assert!(!lock.is_owned().await.unwrap());
                })
                .await;
            }

            #[tokio::test]
            async fn touching_a_value_kept_forever_gives_it_a_ttl() {
                let Some(app) = super::$app() else { return };
                app.scope(async {
                    cache::forever("kept", &1).await.unwrap();
                    assert!(cache::touch("kept", Duration::from_millis(80)).await.unwrap());
                    assert_eq!(cache::get::<i32>("kept").await.unwrap(), Some(1));

                    tokio::time::sleep(Duration::from_millis(150)).await;
                    assert!(cache::missing("kept").await.unwrap());
                })
                .await;
            }

            #[tokio::test]
            async fn a_lock_without_a_ttl_refreshes() {
                let Some(app) = super::$app() else { return };
                app.scope(async {
                    let guard = cache::lock("job", None).acquire().await.unwrap().unwrap();

                    assert!(guard.refresh().await.unwrap());
                    let lock = guard.keep();
                    assert!(lock.is_owned().await.unwrap());
                    lock.release().await.unwrap();
                })
                .await;
            }

            #[tokio::test]
            async fn only_the_owner_refreshes_a_lock() {
                let Some(app) = super::$app() else { return };
                app.scope(async {
                    let guard = cache::lock("report", MINUTE).acquire().await.unwrap().unwrap();

                    assert!(guard.refresh().await.unwrap());
                    assert!(!cache::restore_lock("report", "someone-else").refresh().await.unwrap());

                    guard.release().await.unwrap();
                    assert!(!cache::restore_lock("report", "someone-else").refresh().await.unwrap());
                })
                .await;
            }

            #[tokio::test]
            async fn running_with_a_lock_releases_it() {
                let Some(app) = super::$app() else { return };
                app.scope(async {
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
                let Some(app) = super::$app() else { return };
                app.scope(async {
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
            async fn callers_missing_a_key_at_once_share_one_computation() {
                let Some(app) = super::$app() else { return };
                app.scope(async {
                    let (results, calls) = remember_at_once(50, Duration::from_millis(20), Ok).await;

                    assert_eq!(calls, 1);
                    assert!(results.into_iter().all(|result| result.unwrap() == 0));
                })
                .await;
            }

            #[tokio::test]
            async fn when_the_first_computation_fails_the_others_compute_their_own() {
                let Some(app) = super::$app() else { return };
                app.scope(async {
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
                let Some(app) = super::$app() else { return };
                app.scope(async {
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

            #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
            struct PlanV2 {
                name: String,
                seats: u32,
            }

            #[tokio::test]
            async fn values_cached_as_another_type_are_computed_again() {
                let Some(app) = super::$app() else { return };
                app.scope(async {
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
                let Some(app) = super::$app() else { return };
                app.scope(async {
                    let window = (Duration::from_secs(5), Duration::from_secs(10));
                    cache::flexible("stats", window, || async { Ok("old shape".to_owned()) })
                        .await
                        .unwrap();

                    let stats = cache::flexible("stats", window, || async { Ok(42_u32) }).await.unwrap();

                    assert_eq!(stats, 42);
                })
                .await;
            }

            #[tokio::test]
            async fn helpers_find_the_application_when_awaited() {
                let Some(app) = super::$app() else { return };
                let get = cache::get::<i32>("key");

                assert_eq!(app.scope(get).await.unwrap(), None);
            }
        }
    };
}
