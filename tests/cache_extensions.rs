//! Custom cache drivers registered by name, and memoized repositories.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use laravel::Application;
use laravel::cache::events::CacheHit;
use laravel::cache::{self, MemoryStore, Store};
use laravel::config::Env;
use laravel::config::cache::{CustomStore, StoreConfig};
use laravel::container::Registrar;
use laravel::event;
use laravel::foundation::{ApplicationBuilder, ServiceProvider, StartupError};

const MINUTE: Duration = Duration::from_secs(60);

/// A stand-in for a package's driver: values in memory, with every read that reaches it recorded.
#[derive(Clone, Default)]
struct StubStore {
    values: MemoryStore,
    reads: Arc<Mutex<Vec<String>>>,
}

impl StubStore {
    fn reads(&self) -> Vec<String> {
        self.reads.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn record(&self, keys: &[String]) {
        self.reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(keys.iter().cloned());
    }
}

impl Store for StubStore {
    async fn get(&self, key: &str) -> laravel::Result<Option<String>> {
        self.record(&[key.to_owned()]);
        self.values.get(key).await
    }
    async fn many(&self, keys: &[String]) -> laravel::Result<Vec<Option<String>>> {
        self.record(keys);
        self.values.many(keys).await
    }
    async fn put(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<()> {
        self.values.put(key, value, ttl).await
    }
    async fn add(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<bool> {
        self.values.add(key, value, ttl).await
    }
    async fn increment(&self, key: &str, by: i64) -> laravel::Result<Option<i64>> {
        self.values.increment(key, by).await
    }
    async fn forget(&self, key: &str) -> laravel::Result<bool> {
        self.values.forget(key).await
    }
    async fn flush(&self) -> laravel::Result<()> {
        self.values.flush().await
    }
}

#[derive(Debug)]
struct StubSettings {
    label: &'static str,
}

#[tokio::test]
async fn stores_use_drivers_registered_by_name() -> laravel::Result<()> {
    let created = Arc::new(Mutex::new(Vec::new()));
    let app = Application::configure()
        .replace_env(Env::from_iter([("CACHE_STORE", "stub")]))
        .with_config(|config, _| {
            config
                .cache
                .add_store(
                    "stub",
                    StoreConfig::custom("stub").settings(StubSettings { label: "first" }),
                )
                .add_store(
                    "other",
                    StoreConfig::custom("Stub").settings(StubSettings { label: "second" }),
                );
        })
        .with_cache({
            let created = Arc::clone(&created);
            move |cache, _| {
                cache.extend("STUB", move |_app, definition| {
                    let created = Arc::clone(&created);
                    async move {
                        let label = definition.settings::<StubSettings>()?.label;
                        created
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push((definition.name().to_owned(), label));
                        Ok(StubStore::default())
                    }
                });
            }
        })
        .create();

    app.scope(async {
        cache::put("user", "Taylor", MINUTE).await?;
        assert_eq!(cache::get::<String>("user").await?.as_deref(), Some("Taylor"));
        assert_eq!(
            cache::store("other")?.get::<String>("user").await?,
            None,
            "each store is its own"
        );
        Ok::<_, laravel::Error>(())
    })
    .await?;

    let mut created = created.lock().unwrap_or_else(PoisonError::into_inner).clone();
    created.sort();
    assert_eq!(
        created,
        [("other".to_owned(), "second"), ("stub".to_owned(), "first")],
        "each store is created once, on first use, with its own settings, whatever the driver name's case"
    );
    Ok(())
}

#[test]
fn stores_with_unregistered_drivers_stop_the_application_from_starting() {
    let error = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.cache.add_store("dynamodb", StoreConfig::custom("dynamodb"));
        })
        .try_create()
        .unwrap_err();

    assert!(matches!(error, StartupError::Cache(_)));
    assert!(
        error
            .to_string()
            .contains("The cache store `dynamodb` uses the driver `dynamodb`, which isn't registered")
    );
}

/// The error using an application's `stub` store, which reads `StubSettings`, fails with.
async fn first_use_error(store: CustomStore) -> String {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.cache.add_store("stub", store);
        })
        .with_cache(|cache, _| {
            cache.extend("stub", |_app, definition| async move {
                definition.settings::<StubSettings>()?;
                Ok(StubStore::default())
            });
        })
        .create();

    app.boot().await.unwrap();
    app.scope(async { cache::store("stub")?.get::<i64>("key").await })
        .await
        .unwrap_err()
        .to_string()
}

#[tokio::test]
async fn missing_settings_or_settings_of_another_type_fail_the_first_operation() {
    let wrong = first_use_error(StoreConfig::custom("stub").settings("not the settings")).await;
    assert!(wrong.contains("Failed to create the cache store `stub`"), "{wrong}");
    assert!(wrong.contains("has settings of type `&str`"), "{wrong}");

    let missing = first_use_error(StoreConfig::custom("stub")).await;
    assert!(missing.contains("The cache store `stub` has no settings"), "{missing}");
}

#[tokio::test]
async fn failing_drivers_fail_their_operations_and_are_tried_again() -> laravel::Result<()> {
    let attempts = Arc::new(Mutex::new(0));
    let app = Application::configure()
        .replace_env(Env::from_iter([("CACHE_STORE", "flaky")]))
        .with_config(|config, _| {
            config.cache.add_store("flaky", StoreConfig::custom("flaky"));
        })
        .with_cache({
            let attempts = Arc::clone(&attempts);
            move |cache, _| {
                cache.extend("flaky", move |_app, _definition| {
                    let attempt = {
                        let mut attempts = attempts.lock().unwrap_or_else(PoisonError::into_inner);
                        *attempts += 1;
                        *attempts
                    };
                    async move {
                        if attempt == 1 {
                            return Err(std::io::Error::other("the cache server is unreachable").into());
                        }
                        Ok(MemoryStore::default())
                    }
                });
            }
        })
        .create();

    app.boot().await?;
    assert_eq!(
        *attempts.lock().unwrap_or_else(PoisonError::into_inner),
        0,
        "booting creates no store"
    );

    app.scope(async {
        let store = cache::store("flaky")?;
        let error = store.put("key", 1, MINUTE).await.unwrap_err();
        assert!(error.is::<std::io::Error>(), "{error}");
        assert!(
            error.to_string().contains("Failed to create the cache store `flaky`"),
            "{error}"
        );

        store.put("key", 1, MINUTE).await?;
        assert_eq!(cache::get::<i64>("key").await?, Some(1));
        assert!(
            cache::lock("report", MINUTE)?.acquire().await?,
            "locks reach the created store"
        );
        Ok::<_, laravel::Error>(())
    })
    .await?;

    assert_eq!(
        *attempts.lock().unwrap_or_else(PoisonError::into_inner),
        2,
        "created once it succeeds"
    );
    Ok(())
}

/// An application whose default store, `stub`, uses the `stub` driver the test registers.
fn with_stub_store() -> ApplicationBuilder {
    Application::configure()
        .replace_env(Env::from_iter([("CACHE_STORE", "stub")]))
        .with_config(|config, _| {
            config.cache.add_store("stub", StoreConfig::custom("stub"));
        })
}

#[tokio::test]
async fn panicking_drivers_fail_their_operations_and_are_tried_again() -> laravel::Result<()> {
    let attempts = Arc::new(AtomicUsize::new(0));
    let app = with_stub_store()
        .with_cache({
            let attempts = Arc::clone(&attempts);
            move |cache, _| {
                cache.extend("stub", move |_app, _definition| {
                    let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                    async move {
                        if attempt == 0 {
                            panic!("the cache server is unreachable");
                        }
                        Ok(MemoryStore::default())
                    }
                });
            }
        })
        .create();

    app.scope(async {
        let error = cache::put("key", 1, MINUTE).await.unwrap_err().to_string();
        assert!(error.contains("Failed to create the cache store `stub`"), "{error}");
        assert!(error.contains("Panic at tests/cache_extensions.rs:"), "{error}");
        assert!(error.ends_with(": the cache server is unreachable"), "{error}");

        cache::put("key", 1, MINUTE).await?;
        assert_eq!(cache::get::<i64>("key").await?, Some(1));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_operation_that_stops_waiting_doesnt_cancel_its_stores_creation() -> laravel::Result<()> {
    let attempts = Arc::new(AtomicUsize::new(0));
    let app = with_stub_store()
        .with_cache({
            let attempts = Arc::clone(&attempts);
            move |cache, _| {
                cache.extend("stub", move |_app, _definition| {
                    attempts.fetch_add(1, Ordering::SeqCst);
                    async {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        Ok(MemoryStore::default())
                    }
                });
            }
        })
        .create();

    app.scope(async {
        let abandoned = tokio::time::timeout(Duration::from_millis(20), cache::put("key", 1, MINUTE)).await;
        assert!(
            abandoned.is_err(),
            "the first operation stopped waiting while its store was created"
        );

        cache::put("key", 1, MINUTE).await?;
        Ok::<_, laravel::Error>(())
    })
    .await?;

    assert_eq!(
        attempts.load(Ordering::SeqCst),
        1,
        "the next operation finished the creation rather than starting another"
    );
    Ok(())
}

/// A service whose factory uses the cache, while the cache's driver needs the service.
struct Warmed;

#[tokio::test]
async fn a_driver_and_transient_service_cycle_fails_rather_than_hangs() {
    let app = with_stub_store()
        .with_services(|services| {
            services.bind(|_| async {
                cache::get::<i64>("warm").await?;
                Ok(Warmed)
            });
        })
        .with_cache(|cache, _| {
            cache.extend("stub", |app, _definition| async move {
                app.resolve::<Warmed>().await?;
                Ok(MemoryStore::default())
            });
        })
        .create();

    let error = tokio::time::timeout(
        Duration::from_secs(5),
        app.scope(async { laravel::resolve::<Warmed>().await.map(drop) }),
    )
    .await
    .expect("the cycle through the shared store must fail rather than hang")
    .unwrap_err()
    .to_string();
    assert!(error.contains("the cache store `stub` depends on itself"), "{error}");
}

#[tokio::test]
async fn a_driver_needing_a_service_that_uses_its_store_fails_rather_than_hangs() {
    let app = with_stub_store()
        .with_services(|services| {
            services.singleton(|_| async {
                cache::get::<i64>("warm").await?;
                Ok(Warmed)
            });
        })
        .with_cache(|cache, _| {
            cache.extend("stub", |app, _definition| async move {
                app.resolve::<Warmed>().await?;
                Ok(MemoryStore::default())
            });
        })
        .create();
    let cycle = "`integration::cache_extensions::Warmed` depends on itself: integration::cache_extensions::Warmed \
                 → the cache store `stub` → integration::cache_extensions::Warmed";

    let from_the_service = app.scope(async { laravel::resolve::<Warmed>().await.map(drop) });
    let error = tokio::time::timeout(Duration::from_secs(5), from_the_service)
        .await
        .expect("the cycle is found when the service's factory creates the store")
        .unwrap_err()
        .to_string();
    assert!(error.contains(cycle), "{error}");

    let from_the_store = app.scope(cache::get::<i64>("key"));
    let error = tokio::time::timeout(Duration::from_secs(5), from_the_store)
        .await
        .expect("the cycle is found when the store's creation builds the service")
        .unwrap_err()
        .to_string();
    assert!(error.contains(cycle), "{error}");
}

struct StubPackage;

impl ServiceProvider for StubPackage {
    fn register(&self, app: &mut Registrar) {
        app.singleton(|_| async { Ok(StubStore::default()) });
        app.cache().extend(
            "memory",
            |app, _definition| async move { app.resolve::<StubStore>().await },
        );
    }
}

#[tokio::test]
async fn packages_register_drivers_and_the_application_replaces_them() -> laravel::Result<()> {
    let packaged = Application::configure()
        .replace_env(Env::default())
        .with_providers(|providers| {
            providers.add(StubPackage);
        })
        .create();
    let store = packaged.resolve::<StubStore>().await;
    packaged.scope(cache::get::<i64>("key")).await?;
    assert_eq!(
        store.reads(),
        ["laravel_cache_key"],
        "the package's factory replaced the built-in memory driver"
    );

    let replaced = Application::configure()
        .replace_env(Env::default())
        .with_providers(|providers| {
            providers.add(StubPackage);
        })
        .with_cache(|cache, _| {
            cache.extend("memory", |_app, definition| async move {
                assert_eq!(definition.config(), &StoreConfig::Memory);
                Ok(MemoryStore::default())
            });
        })
        .create();
    let store = replaced.resolve::<StubStore>().await;
    replaced.scope(cache::get::<i64>("key")).await?;
    assert!(store.reads().is_empty(), "the application's registration won");
    Ok(())
}

/// An application whose default store is a stub, to see which reads reach it.
async fn memo_app() -> laravel::Result<(Application, StubStore)> {
    let stub = StubStore::default();
    let app = Application::configure()
        .replace_env(Env::from_iter([("CACHE_STORE", "stub")]))
        .with_config(|config, _| {
            config.cache.add_store("stub", StoreConfig::custom("stub"));
        })
        .with_cache({
            let stub = stub.clone();
            move |cache, _| {
                cache.extend("stub", move |_app, _definition| {
                    let stub = stub.clone();
                    async move { Ok(stub) }
                });
            }
        })
        .create();

    Ok((app, stub))
}

#[tokio::test]
async fn memoized_reads_reach_the_store_once_per_scope() -> laravel::Result<()> {
    let (app, stub) = memo_app().await?;
    app.scope(cache::put("user", "Taylor", MINUTE)).await?;

    app.scope(async {
        let memo = cache::memo()?;
        assert_eq!(memo.get::<String>("user").await?.as_deref(), Some("Taylor"));
        assert_eq!(memo.get::<String>("user").await?.as_deref(), Some("Taylor"));
        assert!(memo.has("user").await?);
        assert_eq!(memo.get::<String>("missing").await?, None);
        assert_eq!(memo.get::<String>("missing").await?, None, "misses are remembered too");
        Ok::<_, laravel::Error>(())
    })
    .await?;
    assert_eq!(stub.reads(), ["laravel_cache_user", "laravel_cache_missing"]);

    app.scope(async { cache::memo()?.get::<String>("user").await }).await?;
    assert_eq!(stub.reads().len(), 3, "another scope reads the store again");
    Ok(())
}

#[tokio::test]
async fn writes_through_any_repository_forget_memoized_values() -> laravel::Result<()> {
    let (app, stub) = memo_app().await?;

    app.scope(async {
        let memo = cache::memo()?;
        assert_eq!(memo.get::<i64>("count").await?, None);

        cache::put("count", 1, MINUTE).await?;
        assert_eq!(memo.get::<i64>("count").await?, Some(1), "a write elsewhere is seen");

        cache::increment("count", 1).await?;
        assert_eq!(memo.get::<i64>("count").await?, Some(2));

        memo.forget("count").await?;
        assert_eq!(memo.get::<i64>("count").await?, None);

        cache::put("count", 3, MINUTE).await?;
        memo.get::<i64>("count").await?;
        cache::flush().await?;
        assert_eq!(memo.get::<i64>("count").await?, None, "flushing forgets everything");
        Ok::<_, laravel::Error>(())
    })
    .await?;

    assert_eq!(stub.reads().len(), 6, "every read after a write went to the store");
    Ok(())
}

#[tokio::test]
async fn memoized_many_reads_only_what_it_hasnt_seen() -> laravel::Result<()> {
    let (app, stub) = memo_app().await?;

    app.scope(async {
        cache::put_many([("a", 1), ("b", 2)], MINUTE).await?;
        let memo = cache::memo()?;
        memo.get::<i64>("a").await?;

        assert_eq!(memo.many::<i64>(["a", "b", "c"]).await?, [Some(1), Some(2), None]);
        assert_eq!(memo.many::<i64>(["a", "b", "c"]).await?, [Some(1), Some(2), None]);
        Ok::<_, laravel::Error>(())
    })
    .await?;

    assert_eq!(stub.reads(), ["laravel_cache_a", "laravel_cache_b", "laravel_cache_c"]);
    Ok(())
}

#[tokio::test]
async fn memoized_values_are_announced_when_read_from_the_store() -> laravel::Result<()> {
    let (app, _stub) = memo_app().await?;

    app.scope(async {
        cache::put("user", "Taylor", MINUTE).await?;
        let events = event::fake();
        let memo = cache::memo()?;

        memo.get::<String>("user").await?;
        memo.get::<String>("user").await?;

        events.assert_dispatched_times::<CacheHit>(1);
        Ok(())
    })
    .await
}
