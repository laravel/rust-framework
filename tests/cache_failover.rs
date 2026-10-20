//! The failover driver: other stores, in order, using the first that works.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use laravel::Application;
use laravel::cache::events::{CacheFailedOver, CacheHit};
use laravel::cache::{self, MemoryStore, Store};
use laravel::config::Env;
use laravel::config::cache::StoreConfig;
use laravel::event::{self, Event};
use laravel::foundation::{ApplicationBuilder, StartupError};
use tokio::sync::Notify;

const MINUTE: Duration = Duration::from_secs(60);

/// A store that can be taken down: every operation fails while it's down.
#[derive(Clone, Default)]
struct FlakyStore {
    values: MemoryStore,
    down: Arc<AtomicBool>,
}

impl FlakyStore {
    fn set_down(&self, down: bool) {
        self.down.store(down, Ordering::SeqCst);
    }

    fn check(&self) -> laravel::Result<()> {
        if self.down.load(Ordering::SeqCst) {
            return Err(laravel::Error::msg(503, "The flaky store is down"));
        }
        Ok(())
    }
}

impl Store for FlakyStore {
    async fn get(&self, key: &str) -> laravel::Result<Option<String>> {
        self.check()?;
        self.values.get(key).await
    }
    async fn put(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<()> {
        self.check()?;
        self.values.put(key, value, ttl).await
    }
    async fn add(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<bool> {
        self.check()?;
        self.values.add(key, value, ttl).await
    }
    async fn increment(&self, key: &str, by: i64) -> laravel::Result<Option<i64>> {
        self.check()?;
        self.values.increment(key, by).await
    }
    async fn forget(&self, key: &str) -> laravel::Result<bool> {
        self.check()?;
        self.values.forget(key).await
    }
    async fn flush(&self) -> laravel::Result<()> {
        self.check()?;
        self.values.flush().await
    }
    async fn acquire_lock(&self, name: &str, owner: &str, ttl: Duration) -> laravel::Result<bool> {
        self.check()?;
        self.values.acquire_lock(name, owner, ttl).await
    }
    async fn release_lock(&self, name: &str, owner: &str) -> laravel::Result<bool> {
        self.check()?;
        self.values.release_lock(name, owner).await
    }
    async fn force_release_lock(&self, name: &str) -> laravel::Result<()> {
        self.check()?;
        self.values.force_release_lock(name).await
    }
    async fn refresh_lock(&self, name: &str, owner: &str, ttl: Duration) -> laravel::Result<bool> {
        self.check()?;
        self.values.refresh_lock(name, owner, ttl).await
    }
    async fn lock_owner(&self, name: &str) -> laravel::Result<Option<String>> {
        self.check()?;
        self.values.lock_owner(name).await
    }
}

/// An application whose default `failover` store uses a flaky `primary`, then a flaky `backup`.
fn app() -> (Application, FlakyStore, FlakyStore) {
    let (app, primary, backup) = configure();

    (app.create(), primary, backup)
}

fn configure() -> (ApplicationBuilder, FlakyStore, FlakyStore) {
    let (primary, backup) = (FlakyStore::default(), FlakyStore::default());
    let app = Application::configure()
        .replace_env(Env::from_iter([("CACHE_STORE", "failover")]))
        .with_config(|config, _| {
            config
                .cache
                .add_store("primary", StoreConfig::custom("primary"))
                .add_store("backup", StoreConfig::custom("backup"))
                .add_store("failover", StoreConfig::failover(["primary", "backup"]));
        })
        .with_cache({
            let (primary, backup) = (primary.clone(), backup.clone());
            move |cache, _| {
                cache
                    .extend("primary", move |_app, _definition| {
                        let primary = primary.clone();
                        async move { Ok(primary) }
                    })
                    .extend("backup", move |_app, _definition| {
                        let backup = backup.clone();
                        async move { Ok(backup) }
                    });
            }
        });

    (app, primary, backup)
}

#[tokio::test]
async fn the_first_store_that_works_is_used() -> laravel::Result<()> {
    let (app, primary, _backup) = app();

    app.scope(async {
        cache::put("user", "Taylor", MINUTE).await?;
        assert_eq!(
            cache::store("primary")?.get::<String>("user").await?.as_deref(),
            Some("Taylor")
        );
        assert_eq!(cache::store("backup")?.get::<String>("user").await?, None);

        primary.set_down(true);
        cache::put("user", "Abigail", MINUTE).await?;
        assert_eq!(cache::get::<String>("user").await?.as_deref(), Some("Abigail"));
        assert_eq!(
            cache::store("backup")?.get::<String>("user").await?.as_deref(),
            Some("Abigail")
        );

        primary.set_down(false);
        assert_eq!(
            cache::get::<String>("user").await?.as_deref(),
            Some("Taylor"),
            "the first store is used again once it works"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_store_that_starts_failing_is_announced_once() -> laravel::Result<()> {
    let (app, primary, _backup) = app();

    app.scope(async {
        let events = event::fake();

        primary.set_down(true);
        cache::put("a", 1, MINUTE).await?;
        cache::get::<i64>("a").await?;
        cache::forget("a").await?;
        events.assert_dispatched_times::<CacheFailedOver>(1);
        events.assert_dispatched_where::<CacheFailedOver>(|event| {
            event.store == "failover"
                && event.failed_store == "primary"
                && event.fallback_store == "backup"
                && event.error.contains("down")
        });
        events.assert_dispatched_where::<CacheHit>(|hit| hit.store == "failover");

        primary.set_down(false);
        cache::get::<i64>("a").await?;
        primary.set_down(true);
        cache::get::<i64>("a").await?;
        events.assert_dispatched_times::<CacheFailedOver>(2);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn listeners_can_use_the_cache_that_failed_over() -> laravel::Result<()> {
    let announced = Arc::new(AtomicUsize::new(0));
    let completed = Arc::new(Notify::new());
    let (app, primary, backup) = configure();
    let app = app
        .with_events({
            let announced = Arc::clone(&announced);
            let completed = Arc::clone(&completed);
            move |events, _| {
                events.listen(move |_failed: Event<CacheFailedOver>| {
                    let announced = Arc::clone(&announced);
                    let completed = Arc::clone(&completed);
                    async move {
                        // Stopping after a few nested announcements makes a regression fail, not overflow...
                        if announced.fetch_add(1, Ordering::SeqCst) < 3 {
                            assert_eq!(cache::get::<String>("user").await?.as_deref(), Some("Taylor"));
                            cache::add("alerted", true, MINUTE).await?;
                        }
                        completed.notify_one();
                        Ok(())
                    }
                });
            }
        })
        .create();
    primary.set_down(true);

    app.scope(cache::put("user", "Taylor", MINUTE)).await?;
    tokio::time::timeout(Duration::from_secs(5), completed.notified())
        .await
        .expect("the failover listener completes");

    assert_eq!(
        announced.load(Ordering::SeqCst),
        1,
        "the failing store is announced once"
    );
    assert_eq!(
        Store::get(&backup, "laravel_cache_alerted").await?.as_deref(),
        Some("true")
    );
    Ok(())
}

#[tokio::test]
async fn when_every_store_fails_the_last_error_is_returned() -> laravel::Result<()> {
    let (app, primary, backup) = app();
    primary.set_down(true);
    backup.set_down(true);

    app.scope(async {
        let events = event::fake();
        let error = cache::get::<i64>("a").await.unwrap_err();
        assert_eq!(error.status(), 503);
        assert!(error.to_string().contains("The flaky store is down"));
        events.assert_not_dispatched::<CacheFailedOver>();

        backup.set_down(false);
        cache::put("a", 7, MINUTE).await?;
        assert_eq!(cache::get::<i64>("a").await?, Some(7));
        events.assert_dispatched_times::<CacheFailedOver>(1);
        events.assert_dispatched_where::<CacheFailedOver>(|event| {
            event.failed_store == "primary" && event.fallback_store == "backup"
        });

        backup.set_down(true);
        assert!(cache::get::<i64>("a").await.is_err());
        backup.set_down(false);
        assert_eq!(cache::get::<i64>("a").await?, Some(7));
        events.assert_dispatched_times::<CacheFailedOver>(1);

        primary.set_down(false);
        assert_eq!(cache::get::<i64>("a").await?, None);
        primary.set_down(true);
        assert_eq!(cache::get::<i64>("a").await?, Some(7));
        events.assert_dispatched_times::<CacheFailedOver>(2);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn blocked_failover_listeners_do_not_block_protected_work() -> laravel::Result<()> {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let completed = Arc::new(Notify::new());
    let (app, primary, _backup) = configure();
    let app = app
        .with_events({
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            let completed = Arc::clone(&completed);
            move |events, _| {
                events.listen(move |_: Event<CacheFailedOver>| {
                    let entered = Arc::clone(&entered);
                    let release = Arc::clone(&release);
                    let completed = Arc::clone(&completed);
                    async move {
                        entered.notify_one();
                        release.notified().await;
                        completed.notify_one();
                    }
                });
            }
        })
        .create();
    primary.set_down(true);

    let result = tokio::time::timeout(
        Duration::from_secs(5),
        app.scope(async {
            cache::lock("reports", MINUTE)?
                .get(|| async {
                    entered.notified().await;
                    let competing = cache::store("backup")?.lock("reports", MINUTE);
                    Ok((competing.is_locked().await?, competing.acquire().await?))
                })
                .await
        }),
    )
    .await;

    // Open the gate even when acquisition timed out, so a regression leaves no blocked observer...
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), completed.notified())
        .await
        .expect("the released failover listener completes");
    assert_eq!(
        result.expect("protected work must not wait for the failover listener")?,
        Some((true, false)),
        "protected work completes while the observer is blocked and the fallback lock excludes competitors"
    );
    app.scope(async {
        assert!(!cache::store("backup")?.lock("reports", MINUTE).is_locked().await?);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn locks_use_the_first_store_that_works() -> laravel::Result<()> {
    let (app, primary, _backup) = app();
    primary.set_down(true);

    app.scope(async {
        let lock = cache::lock("reports", MINUTE)?;
        assert!(lock.acquire().await?);
        assert!(cache::store("backup")?.lock("reports", MINUTE).is_locked().await?);
        assert!(lock.release().await?);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_default_failover_store_falls_back_to_memory() -> laravel::Result<()> {
    let app = Application::configure()
        .replace_env(Env::from_iter([("CACHE_STORE", "failover")]))
        .create();

    app.scope(async {
        cache::put("user", "Taylor", MINUTE).await?;
        assert_eq!(cache::get::<String>("user").await?.as_deref(), Some("Taylor"));
        assert_eq!(
            cache::store("memory")?.get::<String>("user").await?.as_deref(),
            Some("Taylor"),
            "the database isn't configured, so the memory store was used"
        );
        Ok(())
    })
    .await
}

fn startup_error(stores: &[(&'static str, StoreConfig)]) -> StartupError {
    let stores = stores.to_vec();

    Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            for (name, store) in stores {
                config.cache.add_store(name, store);
            }
        })
        .try_create()
        .unwrap_err()
}

#[test]
fn invalid_failover_stores_stop_the_application_from_starting() {
    let unknown = startup_error(&[("failover", StoreConfig::failover(["missing"]))]);
    assert!(
        unknown
            .to_string()
            .contains("The failover cache store `failover` uses the store `missing`, which isn't defined")
    );

    let cycle = startup_error(&[
        ("a", StoreConfig::failover(["memory", "b"])),
        ("b", StoreConfig::failover(["a"])),
    ]);
    assert!(matches!(cycle, StartupError::Cache(_)));
    assert!(cycle.to_string().contains("fails over to itself"), "{cycle}");

    let empty = startup_error(&[("failover", StoreConfig::failover(Vec::<String>::new()))]);
    assert!(
        empty
            .to_string()
            .contains("The failover cache store `failover` has no stores")
    );
}
