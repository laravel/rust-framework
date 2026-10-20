//! The cache: helpers, named stores, the memory and null drivers, locks, and the cache commands.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use laravel::Application;
use laravel::cache::{self, CacheManager, LockTimeout, MemoryStore, Store};
use laravel::config::Env;
use laravel::config::cache::StoreConfig;
use laravel::container::Inject;
use laravel::testing::{MakesConsoleRequests, MakesHttpRequests};
use serde::{Deserialize, Serialize};

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct User {
    id: u64,
    name: String,
}

fn taylor() -> User {
    User {
        id: 42,
        name: "Taylor".into(),
    }
}

fn app() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.cache.add_store("other", StoreConfig::Memory);
        })
        .create()
}

#[tokio::test]
async fn helpers_keep_typed_values_in_the_default_store() -> laravel::Result<()> {
    let app = app();

    app.scope(async {
        assert_eq!(cache::manager().default_store_name(), "memory");
        assert_eq!(cache::get::<User>("user:42").await?, None);

        cache::put("user:42", taylor(), MINUTE).await?;
        assert_eq!(cache::get("user:42").await?, Some(taylor()));
        assert!(cache::has("user:42").await?);
        assert!(
            cache::get::<Vec<String>>("user:42").await.is_err(),
            "another type is an error"
        );

        assert_eq!(cache::pull("user:42").await?, Some(taylor()));
        assert!(!cache::has("user:42").await?);
        assert!(!cache::forget("user:42").await?);

        cache::put("greeting", "Hello", MINUTE).await?;
        assert!(cache::forget("greeting").await?);

        Ok(())
    })
    .await
}

#[tokio::test]
async fn null_values_are_cached_rather_than_missing() -> laravel::Result<()> {
    app()
        .scope(async {
            cache::put("nobody", None::<User>, MINUTE).await?;

            assert_eq!(cache::get::<Option<User>>("nobody").await?, Some(None));
            assert!(cache::has("nobody").await?);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn values_expire_on_the_applications_clock() -> laravel::Result<()> {
    let app = app();
    app.freeze_time();

    app.scope(async {
        cache::put("short", 1, MINUTE).await?;
        cache::put("long", 2, HOUR).await
    })
    .await?;

    app.travel(Duration::from_secs(59));
    assert_eq!(app.scope(cache::get::<i64>("short")).await?, Some(1));

    app.travel(Duration::from_secs(1));
    assert_eq!(app.scope(cache::get::<i64>("short")).await?, None);

    assert_eq!(app.scope(cache::get::<i64>("long")).await?, Some(2));

    Ok(())
}

#[tokio::test]
async fn zero_ttls_store_nothing() -> laravel::Result<()> {
    app()
        .scope(async {
            cache::put("key", 1, MINUTE).await?;
            cache::put("key", 2, Duration::ZERO).await?;
            assert!(!cache::has("key").await?);

            assert!(!cache::add("key", 3, Duration::ZERO).await?);
            assert!(!cache::has("key").await?);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn add_only_stores_a_missing_or_expired_value() -> laravel::Result<()> {
    let app = app();
    app.freeze_time();

    app.scope(async {
        assert!(cache::add("claim", "first", MINUTE).await?);
        assert!(!cache::add("claim", "second", MINUTE).await?);
        assert_eq!(cache::get::<String>("claim").await?.as_deref(), Some("first"));
        Ok::<_, laravel::Error>(())
    })
    .await?;

    app.travel(MINUTE);
    app.scope(async {
        assert!(cache::add("claim", "third", MINUTE).await?);
        assert_eq!(cache::get::<String>("claim").await?.as_deref(), Some("third"));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn counters_change_existing_integers_and_keep_their_expiry() -> laravel::Result<()> {
    let app = app();
    app.freeze_time();

    app.scope(async {
        assert_eq!(cache::increment("visits", 1).await?, None);
        assert!(!cache::has("visits").await?, "a missing counter stays missing");

        cache::add("visits", 0, MINUTE).await?;
        assert_eq!(cache::increment("visits", 5).await?, Some(5));
        assert_eq!(cache::decrement("visits", 2).await?, Some(3));
        assert_eq!(cache::get::<i64>("visits").await?, Some(3));

        cache::put("name", "Taylor", MINUTE).await?;
        assert!(cache::increment("name", 1).await.is_err());

        cache::put("max", i64::MAX, MINUTE).await?;
        assert!(cache::increment("max", 1).await.is_err());
        assert!(cache::decrement("max", i64::MIN).await.is_err());
        assert_eq!(cache::get::<i64>("max").await?, Some(i64::MAX));
        Ok::<_, laravel::Error>(())
    })
    .await?;

    app.travel(MINUTE);
    assert_eq!(app.scope(cache::increment("visits", 1)).await?, None);

    Ok(())
}

#[tokio::test]
async fn remember_stores_what_the_callback_returns() -> laravel::Result<()> {
    let calls = AtomicUsize::new(0);
    let compute = || async {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(taylor())
    };

    app()
        .scope(async {
            assert_eq!(cache::remember("user", MINUTE, compute).await?, taylor());
            assert_eq!(cache::remember("user", MINUTE, compute).await?, taylor());
            assert_eq!(calls.load(Ordering::SeqCst), 1);

            let failed = cache::remember("failing", MINUTE, || async {
                Err::<User, _>(laravel::Error::msg(503, "unavailable"))
            })
            .await;
            assert_eq!(failed.unwrap_err().status(), 503);
            assert!(!cache::has("failing").await?, "errors aren't cached");

            Ok(())
        })
        .await
}

#[tokio::test]
async fn named_stores_are_created_once_and_kept_apart() -> laravel::Result<()> {
    app()
        .scope(async {
            let manager = cache::manager();
            assert_eq!(
                manager.store_names(),
                ["database", "failover", "memory", "null", "other", "redis"]
            );
            manager.store("memory")?.put("key", "default", MINUTE).await?;
            manager.store("other")?.put("key", "other", MINUTE).await?;

            assert_eq!(
                manager.store("memory")?.get::<String>("key").await?.as_deref(),
                Some("default")
            );
            assert_eq!(
                manager.store("other")?.get::<String>("key").await?.as_deref(),
                Some("other")
            );
            assert_eq!(manager.store("other")?.name(), "other");

            let missing = manager.store("dynamodb").unwrap_err();
            assert!(missing.to_string().contains("Cache store `dynamodb` is not defined"));

            Ok(())
        })
        .await
}

#[tokio::test]
async fn an_undefined_default_store_stops_the_application_booting() {
    async fn boot_error(store: &str) -> String {
        let app = Application::configure()
            .replace_env(Env::from_iter([("CACHE_STORE", store)]))
            .create();

        app.boot().await.unwrap_err().to_string()
    }

    let file = boot_error("file").await;
    assert!(file.contains("The default cache store `file` isn't defined"), "{file}");

    let array = boot_error("array").await;
    assert!(
        array.contains("The default cache store `array` isn't defined: the in-memory store is `memory`"),
        "{array}"
    );
}

#[tokio::test]
async fn the_default_store_may_be_added_while_booting() -> laravel::Result<()> {
    let shared = MemoryStore::default();
    let app = Application::configure()
        .replace_env(Env::from_iter([("CACHE_STORE", "shared")]))
        .booted({
            let shared = shared.clone();
            move |app| async move {
                app.resolve::<CacheManager>().await?.add_store("shared", shared);
                Ok(())
            }
        })
        .create();

    app.scope(cache::put("key", "value", MINUTE)).await?;

    assert_eq!(
        Store::get(&shared, "laravel_cache_key").await?.as_deref(),
        Some("\"value\"")
    );
    Ok(())
}

#[tokio::test]
async fn the_null_store_keeps_nothing() -> laravel::Result<()> {
    app()
        .scope(async {
            let null = cache::store("null")?;

            null.put("key", 1, MINUTE).await?;
            assert_eq!(null.get::<i64>("key").await?, None);
            assert!(!null.add("key", 1, MINUTE).await?);
            assert_eq!(null.increment("key", 1).await?, None);
            assert_eq!(null.increment_or_add("key", 1, MINUTE).await?, 1);
            assert!(!null.forget("key").await?);
            assert_eq!(null.remember("key", MINUTE, || async { Ok(7) }).await?, 7);

            Ok(())
        })
        .await
}

#[tokio::test]
async fn each_application_has_its_own_memory_store() -> laravel::Result<()> {
    let (first, second) = (app(), app());

    first.scope(cache::put("key", 1, MINUTE)).await?;

    assert_eq!(second.scope(cache::get::<i64>("key")).await?, None);
    Ok(())
}

#[tokio::test]
async fn keys_carry_the_prefix_and_stores_can_be_added_at_runtime() -> laravel::Result<()> {
    let shared = MemoryStore::default();
    let app = Application::configure()
        .replace_env(Env::from_iter([("APP_NAME", "My App")]))
        .booted({
            let shared = shared.clone();
            move |app| async move {
                app.resolve::<CacheManager>().await?.add_store("shared", shared);
                Ok(())
            }
        })
        .create();
    app.scope(async { cache::store("shared")?.put("key", "value", MINUTE).await })
        .await?;

    assert_eq!(
        Store::get(&shared, "my_app_cache_key").await?.as_deref(),
        Some("\"value\"")
    );
    assert_eq!(Store::get(&shared, "key").await?, None);
    Ok(())
}

#[tokio::test]
async fn handlers_use_the_cache_through_the_manager_or_the_helpers() {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.post("/visits", |cache: Inject<CacheManager>| async move {
                    let cache = cache.default_store()?;
                    cache.add("visits", 0, MINUTE).await?;
                    Ok::<_, laravel::Error>(cache.increment("visits", 1).await?.unwrap_or_default().to_string())
                });
                route.get("/visits", || async {
                    Ok::<_, laravel::Error>(cache::get::<i64>("visits").await?.unwrap_or_default().to_string())
                });
            });
        })
        .create();

    app.post("/visits").await.assert_ok().assert_see("1");
    app.post("/visits").await.assert_ok().assert_see("2");
    app.get("/visits").await.assert_ok().assert_see("2");
}

#[tokio::test]
async fn cache_clear_flushes_the_default_or_a_named_store() -> laravel::Result<()> {
    let app = app();
    app.scope(async {
        cache::store("memory")?.put("key", 1, MINUTE).await?;
        cache::store("other")?.put("key", 1, MINUTE).await
    })
    .await?;

    app.command("cache:clear")
        .await
        .assert_successful()
        .assert_error_output_contains("Cache cleared [memory].");
    assert!(!app.scope(cache::has("key")).await?);
    assert!(app.scope(async { cache::store("other")?.has("key").await }).await?);

    let cleared = app.command("cache:clear other").await;
    cleared.assert_successful();
    assert_eq!(cleared.output(), "");
    assert_eq!(cleared.error_output(), "Cache cleared [other].\n");
    assert!(!app.scope(async { cache::store("other")?.has("key").await }).await?);

    app.command("cache:clear redis").await.assert_failed();
    Ok(())
}

#[tokio::test]
async fn concurrent_counters_and_claims_are_atomic() -> laravel::Result<()> {
    app()
        .scope(async {
            cache::put("counter", 0, MINUTE).await?;

            let tasks: Vec<_> = (0..50)
                .map(|_| {
                    laravel::task::spawn(async {
                        cache::increment("counter", 1).await?;
                        cache::add("claim", "mine", MINUTE).await
                    })
                })
                .collect();
            let mut claimed = 0;
            for task in tasks {
                claimed += usize::from(task.await.expect("the task doesn't panic")?);
            }

            assert_eq!(cache::get::<i64>("counter").await?, Some(50));
            assert_eq!(claimed, 1);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn many_values_are_read_and_written_together() -> laravel::Result<()> {
    let app = app();
    app.freeze_time();

    app.scope(async {
        cache::put_many([("user:1", "Taylor"), ("user:2", "Abigail")], MINUTE).await?;

        let users: Vec<Option<String>> = cache::many(["user:1", "missing", "user:2"]).await?;
        assert_eq!(users, [Some("Taylor".into()), None, Some("Abigail".into())]);

        cache::put_many([("user:1", "Taylor")], Duration::ZERO).await?;
        assert!(!cache::has("user:1").await?);
        Ok::<_, laravel::Error>(())
    })
    .await?;

    app.travel(MINUTE);
    assert_eq!(app.scope(cache::many::<String>(["user:2"])).await?, [None]);
    Ok(())
}

#[tokio::test]
async fn flexible_values_are_served_stale_while_they_refresh() -> laravel::Result<()> {
    let app = app();
    app.freeze_time();
    let calls = Arc::new(AtomicUsize::new(0));
    let flexible = || {
        let calls = Arc::clone(&calls);
        cache::flexible(
            "stats",
            Duration::from_secs(5),
            Duration::from_secs(10),
            move || async move { Ok(calls.fetch_add(1, Ordering::SeqCst) + 1) },
        )
    };

    assert_eq!(app.scope(flexible()).await?, 1, "a miss computes the value");
    app.travel(Duration::from_secs(4));
    assert_eq!(app.scope(flexible()).await?, 1, "a fresh value is served");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    app.travel(Duration::from_secs(2));
    assert_eq!(
        app.scope(flexible()).await?,
        1,
        "a stale value is served while it refreshes"
    );
    for _ in 0..100 {
        if calls.load(Ordering::SeqCst) == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(app.scope(cache::get::<usize>("stats")).await?, Some(2));
    assert_eq!(app.scope(flexible()).await?, 2, "the refreshed value is fresh again");

    app.travel(Duration::from_secs(11));
    assert_eq!(
        app.scope(flexible()).await?,
        3,
        "an expired value is computed before returning"
    );
    Ok(())
}

#[tokio::test]
async fn locks_exclude_other_owners_until_released_or_expired() -> laravel::Result<()> {
    let app = app();
    app.freeze_time();
    let store = app.resolve::<CacheManager>().await.default_store()?;
    let first = store.lock("reports", Duration::from_secs(10));
    let second = store.lock("reports", Duration::from_secs(10));
    assert_ne!(first.owner(), second.owner());

    app.scope(async {
        assert!(first.acquire().await?);
        assert!(!second.acquire().await?);
        assert!(
            !first.acquire().await?,
            "a held lock isn't taken again, even by its owner"
        );
        assert!(first.is_owned().await? && !second.is_owned().await?);
        assert!(second.is_locked().await?);
        assert!(!second.release().await?, "only the owner releases a lock");

        assert!(first.release().await?);
        assert!(!first.is_locked().await?);
        assert!(second.acquire().await?);
        Ok::<_, laravel::Error>(())
    })
    .await?;

    app.travel(Duration::from_secs(9));
    assert!(app.scope(second.refresh()).await?);
    app.travel(Duration::from_secs(9));
    assert!(!app.scope(first.acquire()).await?, "a refreshed lock is still held");

    app.travel(Duration::from_secs(1));
    app.scope(async {
        assert!(first.acquire().await?, "an expired lock can be taken");
        assert!(!second.refresh().await?, "an expired lock can't be refreshed");

        store.put("value", 1, MINUTE).await?;
        store.flush().await?;
        assert!(first.is_owned().await?, "flushing keeps locks");

        second.force_release().await?;
        assert!(!first.is_locked().await?);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn get_runs_the_callback_holding_the_lock_and_releases_it() -> laravel::Result<()> {
    app()
        .scope(async {
            let lock = cache::lock("invoices", MINUTE)?;
            let other = cache::lock("invoices", MINUTE)?;

            let sent = lock
                .get(|| async {
                    assert_eq!(other.get(|| async { Ok(()) }).await?, None, "a held lock doesn't run");
                    Ok(3)
                })
                .await?;
            assert_eq!(sent, Some(3));
            assert!(!lock.is_locked().await?);

            let failed = lock
                .get(|| async { Err::<(), _>(laravel::Error::msg(503, "unavailable")) })
                .await;
            assert_eq!(failed.unwrap_err().status(), 503);
            assert!(!lock.is_locked().await?, "a failing callback still releases the lock");
            Ok(())
        })
        .await
}

#[tokio::test]
async fn block_waits_for_the_lock_or_times_out() -> laravel::Result<()> {
    app()
        .scope(async {
            let store = cache::manager().default_store()?;
            let holder = store.lock("reports", MINUTE);
            let waiter = store.lock("reports", MINUTE).between_attempts(Duration::from_millis(5));
            assert!(holder.acquire().await?);

            let timeout = waiter.block(Duration::from_millis(20)).await.unwrap_err();
            assert!(timeout.is::<LockTimeout>());
            assert_eq!(timeout.status(), 423);
            assert_eq!(timeout.to_string(), "This resource is busy. Please try again.");
            let details = timeout.downcast_ref::<LockTimeout>().expect("a lock timeout");
            assert_eq!((details.name(), details.wait()), ("reports", Duration::from_millis(20)));

            let release = async {
                tokio::time::sleep(Duration::from_millis(20)).await;
                holder.release().await
            };
            let (released, report) = tokio::join!(
                release,
                waiter.block(Duration::from_secs(5)).get(|| async { Ok("generated") })
            );

            assert!(released?);
            assert_eq!(report?, "generated");
            assert!(!waiter.is_locked().await?);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn restored_locks_are_released_by_their_owner_token() -> laravel::Result<()> {
    app()
        .scope(async {
            let lock = cache::lock("processing", MINUTE)?;
            assert!(lock.acquire().await?);

            let restored = cache::restore_lock("processing", lock.owner())?;
            assert!(restored.is_owned().await?);
            assert!(
                restored.acquire().await.is_err(),
                "a restored lock has no duration to take it for"
            );
            assert!(restored.refresh().await.is_err());
            assert!(restored.refresh_for(MINUTE).await?);

            assert!(restored.release().await?);
            assert!(!lock.is_locked().await?);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn null_store_locks_exclude_nothing() -> laravel::Result<()> {
    app()
        .scope(async {
            let null = cache::store("null")?;
            let lock = null.lock("reports", MINUTE);

            assert!(lock.acquire().await?);
            assert!(null.lock("reports", MINUTE).acquire().await?);
            assert!(!lock.is_locked().await?);
            assert!(lock.release().await?);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn lock_names_carry_the_prefix_and_stores_without_locks_fail() -> laravel::Result<()> {
    struct Plain(MemoryStore);

    impl Store for Plain {
        async fn get(&self, key: &str) -> laravel::Result<Option<String>> {
            self.0.get(key).await
        }
        async fn put(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<()> {
            self.0.put(key, value, ttl).await
        }
        async fn add(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<bool> {
            self.0.add(key, value, ttl).await
        }
        async fn increment(&self, key: &str, by: i64) -> laravel::Result<Option<i64>> {
            self.0.increment(key, by).await
        }
        async fn forget(&self, key: &str) -> laravel::Result<bool> {
            self.0.forget(key).await
        }
        async fn flush(&self) -> laravel::Result<()> {
            self.0.flush().await
        }
    }

    let shared = MemoryStore::default();
    let app = app();
    let manager = app.resolve::<CacheManager>().await;
    manager.add_store("shared", shared.clone());
    manager.add_store("plain", Plain(MemoryStore::default()));

    app.scope(async {
        let lock = cache::store("shared")?.lock("reports", MINUTE);
        assert!(lock.acquire().await?);
        assert_eq!(
            Store::lock_owner(&shared, "laravel_cache_reports").await?.as_deref(),
            Some(lock.owner())
        );

        let plain = cache::store("plain")?;
        plain.put_many([("a", 1), ("b", 2)], MINUTE).await?;
        assert_eq!(
            plain.many::<i64>(["a", "b"]).await?,
            [Some(1), Some(2)],
            "many works key by key"
        );
        assert!(
            plain.touch("a", MINUTE).await?,
            "touch works by storing the value again"
        );
        assert!(!plain.touch("missing", MINUTE).await?);
        assert_eq!(plain.increment_or_add("count", 2, MINUTE).await?, 2);
        assert_eq!(plain.increment_or_add("count", 2, MINUTE).await?, 4);
        let unsupported = plain.lock("reports", MINUTE).acquire().await.unwrap_err();
        assert!(unsupported.to_string().contains("doesn't support locks"));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn locks_need_a_duration() {
    let error = app()
        .scope(async { cache::lock("reports", Duration::ZERO)?.acquire().await })
        .await
        .unwrap_err();

    assert!(error.to_string().contains("needs a duration longer than zero"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_one_concurrent_caller_takes_a_lock() -> laravel::Result<()> {
    app()
        .scope(async {
            let tasks: Vec<_> = (0..50)
                .map(|_| {
                    let lock = cache::lock("reports", MINUTE)?;
                    Ok(laravel::task::spawn(async move { lock.acquire().await }))
                })
                .collect::<laravel::Result<_>>()?;
            let mut acquired = 0;
            for task in tasks {
                acquired += usize::from(task.await.expect("the task doesn't panic")?);
            }

            assert_eq!(acquired, 1);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn outside_the_application_a_store_panics_before_changing_anything() -> laravel::Result<()> {
    let app = app();
    let store = app
        .scope(async {
            cache::put("count", 1, MINUTE).await?;
            cache::store("memory")
        })
        .await?;

    let panicked = tokio::spawn(async move { store.increment("count", 1).await })
        .await
        .expect_err("a task spawned without the context has no application");
    let message = panicked.into_panic();
    let message = message.downcast_ref::<String>().expect("a formatted message");
    assert!(
        message.contains("`laravel::cache` can only be used inside the application"),
        "{message}"
    );

    assert_eq!(app.scope(cache::get::<i64>("count")).await?, Some(1));
    Ok(())
}

#[tokio::test]
async fn outside_the_application_a_lock_panics_before_taking_it() -> laravel::Result<()> {
    let app = app();
    let lock = app.scope(async { cache::lock("reports", MINUTE) }).await?;

    let panicked = tokio::spawn(async move { lock.acquire().await })
        .await
        .expect_err("a task spawned without the context has no application");
    let message = panicked.into_panic();
    let message = message.downcast_ref::<String>().expect("a formatted message");
    assert!(
        message.contains("`laravel::cache` can only be used inside the application"),
        "{message}"
    );

    assert!(
        !app.scope(async { cache::lock("reports", MINUTE)?.is_locked().await })
            .await?,
        "the lock wasn't taken"
    );
    Ok(())
}

#[tokio::test]
async fn lifetimes_can_be_spans() -> laravel::Result<()> {
    use laravel::time::ToSpan;

    let app = app();
    app.freeze_time();

    app.scope(async {
        cache::put("daily", 1, 1.day()).await?;
        cache::put("past", 1, (-5).seconds()).await?;
        assert!(!cache::has("past").await?, "a negative lifetime stores nothing");

        let lock = cache::lock("reports", 10.seconds())?.between_attempts(5.milliseconds());
        assert!(lock.acquire().await?);
        assert!(lock.refresh_for(1.minute()).await?);
        let waiting = cache::lock("reports", 10.seconds())?.between_attempts(5.milliseconds());
        assert!(waiting.block(20.milliseconds()).await.unwrap_err().is::<LockTimeout>());
        Ok::<_, laravel::Error>(())
    })
    .await?;

    app.travel(Duration::from_secs(24 * 60 * 60 - 1));
    assert!(app.scope(cache::has("daily")).await?);
    app.travel(Duration::from_secs(1));
    assert!(!app.scope(cache::has("daily")).await?);
    Ok(())
}

#[tokio::test]
async fn touch_gives_a_value_a_new_lifetime() -> laravel::Result<()> {
    let app = app();
    app.freeze_time();
    app.scope(cache::put("report", "ready", MINUTE)).await?;

    app.travel(Duration::from_secs(50));
    assert!(app.scope(cache::touch("report", MINUTE)).await?);
    app.travel(Duration::from_secs(50));
    assert_eq!(
        app.scope(cache::get::<String>("report")).await?.as_deref(),
        Some("ready"),
        "the value outlives its first lifetime"
    );

    app.travel(Duration::from_secs(10));
    app.scope(async {
        assert!(!cache::has("report").await?);
        assert!(!cache::touch("report", MINUTE).await?, "an expired value isn't revived");
        assert!(!cache::touch("missing", MINUTE).await?);

        cache::put("removed", 1, MINUTE).await?;
        assert!(cache::touch("removed", Duration::ZERO).await?);
        assert!(!cache::has("removed").await?, "a zero lifetime removes the key");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn increment_or_add_creates_missing_counters() -> laravel::Result<()> {
    let app = app();
    app.freeze_time();

    app.scope(async {
        assert_eq!(cache::increment_or_add("hits", 1, MINUTE).await?, 1);
        assert_eq!(cache::increment_or_add("hits", 2, HOUR).await?, 3);
        assert_eq!(cache::increment_or_add("stock", -1, MINUTE).await?, -1);
        assert_eq!(cache::increment_or_add("zero", 1, Duration::ZERO).await?, 1);
        assert!(!cache::has("zero").await?, "a zero lifetime adds nothing");

        cache::put("name", "Taylor", MINUTE).await?;
        assert!(cache::increment_or_add("name", 1, MINUTE).await.is_err());
        Ok::<_, laravel::Error>(())
    })
    .await?;

    app.travel(MINUTE);
    assert_eq!(
        app.scope(cache::increment_or_add("hits", 1, MINUTE)).await?,
        1,
        "the counter kept its first lifetime, then started again"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_first_hits_are_all_counted() -> laravel::Result<()> {
    app()
        .scope(async {
            let tasks: Vec<_> = (0..50)
                .map(|_| laravel::task::spawn(cache::increment_or_add("hits", 1, MINUTE)))
                .collect();
            for task in tasks {
                task.await.expect("the task doesn't panic")?;
            }

            assert_eq!(cache::get::<i64>("hits").await?, Some(50));
            Ok(())
        })
        .await
}

#[tokio::test]
async fn handlers_that_time_out_on_a_lock_respond_423() -> laravel::Result<()> {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get("/reports", || async {
                    cache::lock("reports", MINUTE)?
                        .between_attempts(Duration::from_millis(5))
                        .block(Duration::from_millis(20))
                        .get(|| async { Ok("generated") })
                        .await
                });
            });
        })
        .create();
    let holder = app.scope(async { cache::lock("reports", MINUTE) }).await?;
    assert!(app.scope(holder.acquire()).await?);

    app.get("/reports")
        .await
        .assert_status(423)
        .assert_see("This resource is busy. Please try again.")
        .assert_dont_see("reports`");

    app.scope(holder.release()).await?;
    app.get("/reports").await.assert_ok().assert_see("generated");
    Ok(())
}

#[tokio::test]
async fn cache_prune_runs_on_any_store() -> laravel::Result<()> {
    let app = app();
    app.freeze_time();
    app.scope(async {
        cache::put("old", 1, Duration::from_secs(1)).await?;
        cache::put("kept", 1, MINUTE).await
    })
    .await?;
    app.travel(Duration::from_secs(2));

    app.command("cache:prune")
        .await
        .assert_successful()
        .assert_error_output_contains("Expired cache entries pruned [memory].");
    let pruned = app.command("cache:prune null").await;
    pruned.assert_successful();
    assert_eq!(pruned.output(), "");
    assert_eq!(pruned.error_output(), "Expired cache entries pruned [null].\n");
    assert_eq!(app.scope(cache::get::<i64>("kept")).await?, Some(1));
    Ok(())
}
