//! The cache: helpers, named stores, the array and null drivers, and `cache:clear`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use laravel::Application;
use laravel::cache::{self, ArrayStore, CacheManager, Store};
use laravel::config::Env;
use laravel::config::cache::StoreConfig;
use laravel::container::Inject;
use laravel::testing::{MakesConsoleRequests, MakesHttpRequests};
use serde::{Deserialize, Serialize};

const MINUTE: Duration = Duration::from_secs(60);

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
        .with_env(Env::default())
        .with_config(|config, _| {
            config.cache.stores.insert("other".into(), StoreConfig::Array);
        })
        .create()
}

#[tokio::test]
async fn helpers_keep_typed_values_in_the_default_store() -> laravel::Result<()> {
    let app = app();

    app.scope(async {
        assert_eq!(cache::manager().default_store_name(), "array");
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

        cache::forever("greeting", "Hello").await?;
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
        cache::forever("long", 2).await
    })
    .await?;

    app.travel(Duration::from_secs(59));
    assert_eq!(app.scope(cache::get::<i64>("short")).await?, Some(1));

    app.travel(Duration::from_secs(1));
    assert_eq!(app.scope(cache::get::<i64>("short")).await?, None);

    app.travel(Duration::from_secs(10 * 365 * 24 * 60 * 60));
    assert_eq!(app.scope(cache::get::<i64>("long")).await?, Some(2));

    Ok(())
}

#[tokio::test]
async fn zero_ttls_store_nothing() -> laravel::Result<()> {
    app()
        .scope(async {
            cache::forever("key", 1).await?;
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

        cache::forever("name", "Taylor").await?;
        assert!(cache::increment("name", 1).await.is_err());

        cache::forever("max", i64::MAX).await?;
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
            assert_eq!(cache::remember_forever("forever", compute).await?, taylor());
            assert_eq!(cache::remember_forever("forever", compute).await?, taylor());
            assert_eq!(calls.load(Ordering::SeqCst), 2);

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
    let app = app();
    let manager = app.resolve::<CacheManager>().await;

    assert_eq!(manager.store_names(), ["array", "database", "null", "other"]);
    manager.store("array")?.forever("key", "default").await?;
    manager.store("other")?.forever("key", "other").await?;

    assert_eq!(
        manager.store("array")?.get::<String>("key").await?.as_deref(),
        Some("default")
    );
    assert_eq!(
        manager.store("other")?.get::<String>("key").await?.as_deref(),
        Some("other")
    );
    assert_eq!(manager.store("other")?.name(), "other");

    let missing = manager.store("redis").unwrap_err();
    assert!(missing.to_string().contains("Cache store `redis` is not defined"));

    Ok(())
}

#[tokio::test]
async fn the_null_store_keeps_nothing() -> laravel::Result<()> {
    let null = app().resolve::<CacheManager>().await.store("null")?;

    null.forever("key", 1).await?;
    assert_eq!(null.get::<i64>("key").await?, None);
    assert!(!null.add("key", 1, MINUTE).await?);
    assert_eq!(null.increment("key", 1).await?, None);
    assert!(!null.forget("key").await?);
    assert_eq!(null.remember("key", MINUTE, || async { Ok(7) }).await?, 7);

    Ok(())
}

#[tokio::test]
async fn each_application_has_its_own_array_store() -> laravel::Result<()> {
    let first = app().resolve::<CacheManager>().await.default_store()?;
    let second = app().resolve::<CacheManager>().await.default_store()?;

    first.forever("key", 1).await?;

    assert_eq!(second.get::<i64>("key").await?, None);
    Ok(())
}

#[tokio::test]
async fn keys_carry_the_prefix_and_stores_can_be_added_at_runtime() -> laravel::Result<()> {
    let shared = ArrayStore::default();
    let app = Application::configure()
        .with_env(Env::from_iter([("APP_NAME", "My App")]))
        .booted({
            let shared = shared.clone();
            move |app| app.resolve::<CacheManager>().add_store("shared", shared)
        })
        .create();
    let store = app.resolve::<CacheManager>().await.store("shared")?;

    store.forever("key", "value").await?;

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
        .with_env(Env::default())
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
    let manager = app.resolve::<CacheManager>().await;
    manager.store("array")?.forever("key", 1).await?;
    manager.store("other")?.forever("key", 1).await?;

    app.command("cache:clear")
        .await
        .assert_successful()
        .assert_error_output_contains("The `array` cache store was cleared.");
    assert!(!manager.store("array")?.has("key").await?);
    assert!(manager.store("other")?.has("key").await?);

    app.command("cache:clear other").await.assert_successful();
    assert!(!manager.store("other")?.has("key").await?);

    app.command("cache:clear redis").await.assert_failed();
    Ok(())
}

#[tokio::test]
async fn concurrent_counters_and_claims_are_atomic() -> laravel::Result<()> {
    let cache = Arc::new(app().resolve::<CacheManager>().await.default_store()?);
    cache.forever("counter", 0).await?;

    let tasks = (0..50).map(|_| {
        let cache = Arc::clone(&cache);
        tokio::spawn(async move {
            cache.increment("counter", 1).await?;
            cache.add("claim", "mine", MINUTE).await
        })
    });
    let mut claimed = 0;
    for task in tasks {
        claimed += usize::from(task.await.expect("the task doesn't panic")?);
    }

    assert_eq!(cache.get::<i64>("counter").await?, Some(50));
    assert_eq!(claimed, 1);
    Ok(())
}
