//! Events the cache dispatches as values are read, written and removed.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use laravel::Application;
use laravel::cache::events::{
    CacheFlushFailed, CacheFlushed, CacheFlushing, CacheHit, CacheMissed, ForgettingKey, KeyForgetFailed, KeyForgotten,
    KeyWriteFailed, KeyWritten, RetrievingKey, RetrievingManyKeys, WritingKey, WritingManyKeys,
};
use laravel::cache::{self, CacheManager};
use laravel::config::Env;
use laravel::event::{self, Event, EventFake};

const MINUTE: Duration = Duration::from_secs(60);

fn app() -> Application {
    Application::configure().replace_env(Env::default()).create()
}

fn keys<E: Send + Sync + 'static>(events: &EventFake, key: impl Fn(&E) -> &str) -> Vec<String> {
    events
        .dispatched::<E>()
        .iter()
        .map(|event| key(event).to_owned())
        .collect()
}

#[tokio::test]
async fn reads_announce_hits_and_misses() -> laravel::Result<()> {
    app()
        .scope(async {
            let events = event::fake();

            cache::get::<String>("user").await?;
            cache::put("user", "Taylor", MINUTE).await?;
            cache::get::<String>("user").await?;
            cache::has("user").await?;
            cache::many::<String>(["user", "missing"]).await?;

            assert_eq!(keys(&events, |hit: &CacheHit| &hit.key), ["user", "user", "user"]);
            assert_eq!(keys(&events, |miss: &CacheMissed| &miss.key), ["user", "missing"]);
            events.assert_dispatched_where::<CacheHit>(|hit| {
                hit.store == "memory" && hit.value == "\"Taylor\"" && hit.duration < MINUTE
            });
            assert_eq!(
                keys(&events, |event: &RetrievingKey| &event.key),
                ["user", "user", "user"]
            );
            events.assert_dispatched_where::<RetrievingManyKeys>(|event| event.keys == ["user", "missing"]);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn writes_announce_each_key_written() -> laravel::Result<()> {
    app()
        .scope(async {
            let events = event::fake();

            cache::put("user", "Taylor", MINUTE).await?;
            cache::put_many([("a", 1), ("b", 2)], MINUTE).await?;
            assert!(cache::add("claim", true, MINUTE).await?);
            assert!(
                !cache::add("claim", false, MINUTE).await?,
                "a value that isn't added isn't announced"
            );
            cache::increment("a", 1).await?;
            cache::touch("a", MINUTE).await?;

            assert_eq!(
                keys(&events, |written: &KeyWritten| &written.key),
                ["user", "a", "b", "claim"]
            );
            events.assert_dispatched_where::<KeyWritten>(|written| {
                written.key == "b" && written.value == "2" && written.ttl == MINUTE && written.store == "memory"
            });
            assert_eq!(
                keys(&events, |event: &WritingKey| &event.key),
                ["user", "claim", "claim"]
            );
            events.assert_dispatched_where::<WritingManyKeys>(|event| {
                event.values == [("a".to_owned(), "1".to_owned()), ("b".to_owned(), "2".to_owned())]
                    && event.ttl == MINUTE
            });
            events.assert_not_dispatched::<KeyWriteFailed>();
            Ok(())
        })
        .await
}

#[tokio::test]
async fn removals_and_flushes_are_announced() -> laravel::Result<()> {
    app()
        .scope(async {
            let events = event::fake();

            cache::put("a", 1, MINUTE).await?;
            cache::forget("a").await?;
            cache::forget("missing").await?;
            cache::put("b", 1, MINUTE).await?;
            cache::pull::<i64>("b").await?;
            cache::put("c", 1, Duration::ZERO).await?;
            cache::flush().await?;

            assert_eq!(keys(&events, |forgotten: &KeyForgotten| &forgotten.key), ["a", "b"]);
            assert_eq!(
                keys(&events, |event: &ForgettingKey| &event.key),
                ["a", "missing", "b", "c"]
            );
            assert_eq!(keys(&events, |event: &KeyForgetFailed| &event.key), ["missing", "c"]);
            events.assert_dispatched_where::<KeyForgetFailed>(|event| event.key == "missing" && event.error.is_none());
            events.assert_dispatched_times::<CacheFlushing>(1);
            events.assert_dispatched_times::<CacheFlushed>(1);
            events.assert_dispatched_where::<CacheFlushed>(|flushed| flushed.store == "memory");
            Ok(())
        })
        .await
}

#[tokio::test]
async fn remember_and_flexible_announce_only_the_applications_keys() -> laravel::Result<()> {
    app()
        .scope(async {
            let events = event::fake();

            cache::remember("users", MINUTE, || async { Ok(vec!["Taylor".to_owned()]) }).await?;
            cache::remember("users", MINUTE, || async { Ok(vec!["Abigail".to_owned()]) }).await?;
            cache::flexible("stats", MINUTE, MINUTE * 2, || async { Ok(1) }).await?;
            cache::flexible("stats", MINUTE, MINUTE * 2, || async { Ok(2) }).await?;
            cache::lock("reports", MINUTE)?.get(|| async { Ok(()) }).await?;

            assert_eq!(keys(&events, |miss: &CacheMissed| &miss.key), ["users", "stats"]);
            assert_eq!(keys(&events, |hit: &CacheHit| &hit.key), ["users", "stats"]);
            assert_eq!(keys(&events, |written: &KeyWritten| &written.key), ["users", "stats"]);
            events.assert_not_dispatched::<KeyForgotten>();
            Ok(())
        })
        .await
}

#[tokio::test]
async fn listener_failures_do_not_change_successful_writes() -> laravel::Result<()> {
    let writes = Arc::new(AtomicUsize::new(0));
    let app = Application::configure()
        .replace_env(Env::default())
        .with_events({
            let writes = Arc::clone(&writes);
            move |events, _| {
                events.listen(move |written: Event<KeyWritten>| {
                    let writes = Arc::clone(&writes);
                    async move {
                        writes.fetch_add(1, Ordering::SeqCst);
                        if written.key == "reported" {
                            return Err(laravel::Error::msg(500, "listener failed"));
                        }
                        Ok(())
                    }
                });
            }
        })
        .create();

    app.scope(async {
        cache::put("accepted", 1, MINUTE).await?;

        cache::put("reported", 1, MINUTE).await?;
        assert_eq!(cache::get::<i32>("reported").await?, Some(1));
        Ok::<_, laravel::Error>(())
    })
    .await?;

    assert_eq!(writes.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn writes_through_a_store_are_announced() -> laravel::Result<()> {
    let writes = Arc::new(AtomicUsize::new(0));
    let app = Application::configure()
        .replace_env(Env::default())
        .with_events({
            let writes = Arc::clone(&writes);
            move |events, _| {
                events.listen(move |_written: Event<KeyWritten>| {
                    writes.fetch_add(1, Ordering::SeqCst);
                    async { Ok(()) }
                });
            }
        })
        .create();
    let store = app.resolve::<CacheManager>().await.default_store()?;

    app.scope(store.put("user", "Abigail", MINUTE)).await?;
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    Ok(())
}

#[derive(Clone)]
struct BrokenStore;

impl laravel::cache::Store for BrokenStore {
    async fn get(&self, _: &str) -> laravel::Result<Option<String>> {
        Err(storage_error())
    }
    async fn put(&self, _: &str, _: String, _: Duration) -> laravel::Result<()> {
        Err(storage_error())
    }
    async fn add(&self, _: &str, _: String, _: Duration) -> laravel::Result<bool> {
        Err(storage_error())
    }
    async fn increment(&self, _: &str, _: i64) -> laravel::Result<Option<i64>> {
        Err(storage_error())
    }
    async fn forget(&self, _: &str) -> laravel::Result<bool> {
        Err(storage_error())
    }
    async fn flush(&self) -> laravel::Result<()> {
        Err(storage_error())
    }
}

fn storage_error() -> laravel::Error {
    laravel::Error::msg(503, "storage unavailable")
}

fn broken_app() -> laravel::foundation::ApplicationBuilder {
    Application::configure()
        .replace_env(Env::from_iter([("CACHE_STORE", "broken")]))
        .with_config(|config, _| {
            config
                .cache
                .add_store("broken", laravel::config::cache::StoreConfig::custom("broken"));
        })
        .with_cache(|cache, _| {
            cache.extend("broken", |_, _| async { Ok(BrokenStore) });
        })
}

#[tokio::test]
async fn storage_errors_emit_failure_payloads_not_success_events() -> laravel::Result<()> {
    broken_app()
        .create()
        .scope(async {
            let events = event::fake();
            assert_eq!(cache::put("a", 1, MINUTE).await.unwrap_err().status(), 503);
            assert_eq!(
                cache::put_many([("b", 2), ("c", 3)], MINUTE)
                    .await
                    .unwrap_err()
                    .status(),
                503
            );
            assert_eq!(cache::add("d", 4, MINUTE).await.unwrap_err().status(), 503);
            assert_eq!(cache::forget("a").await.unwrap_err().status(), 503);
            assert_eq!(cache::flush().await.unwrap_err().status(), 503);
            assert_eq!(keys(&events, |event: &KeyWriteFailed| &event.key), ["a", "b", "c", "d"]);
            events.assert_dispatched_where::<KeyWriteFailed>(|event| {
                event.key == "c"
                    && event.value == "3"
                    && event.ttl == MINUTE
                    && event.store == "broken"
                    && event.error.contains("storage unavailable")
            });
            events.assert_dispatched_where::<KeyForgetFailed>(|event| {
                event
                    .error
                    .as_deref()
                    .is_some_and(|error| error.contains("storage unavailable"))
            });
            events.assert_dispatched_times::<CacheFlushFailed>(1);
            events.assert_not_dispatched::<KeyWritten>();
            events.assert_not_dispatched::<KeyForgotten>();
            events.assert_not_dispatched::<CacheFlushed>();
            Ok(())
        })
        .await
}

#[tokio::test]
async fn failure_listener_errors_do_not_replace_storage_errors() -> laravel::Result<()> {
    let app = broken_app()
        .with_events(|events, _| {
            events
                .listen(|_: Event<KeyWriteFailed>| async { Err::<(), _>(laravel::Error::msg(500, "listener failed")) });
            events.listen(|_: Event<KeyForgetFailed>| async {
                Err::<(), _>(laravel::Error::msg(500, "listener failed"))
            });
            events.listen(|_: Event<CacheFlushFailed>| async {
                Err::<(), _>(laravel::Error::msg(500, "listener failed"))
            });
        })
        .create();
    app.scope(async {
        let errors = [
            cache::put("a", 1, MINUTE).await.unwrap_err(),
            cache::put_many([("a", 1)], MINUTE).await.unwrap_err(),
            cache::add("a", 1, MINUTE).await.unwrap_err(),
            cache::forget("a").await.unwrap_err(),
            cache::flush().await.unwrap_err(),
        ];
        for error in errors {
            assert_eq!(error.status(), 503);
            assert!(error.to_string().contains("storage unavailable"));
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn before_listener_errors_and_panics_are_reported_without_preventing_storage() -> laravel::Result<()> {
    let reports = Arc::new(std::sync::Mutex::new(Vec::new()));
    let observed = Arc::new(AtomicUsize::new(0));
    let app = Application::configure()
        .replace_env(Env::default())
        .with_events({
            let observed = Arc::clone(&observed);
            move |events, _| {
                events
                    .listen(|_: Event<WritingKey>| async { Err::<(), _>(laravel::Error::msg(500, "observer error")) });
                events.listen(|event: Event<WritingKey>| async move { assert_ne!(event.key, "a", "observer panic") });
                events.listen(move |_: Event<WritingKey>| {
                    observed.fetch_add(1, Ordering::SeqCst);
                    async {}
                });
            }
        })
        .with_exceptions({
            let reports = Arc::clone(&reports);
            move |exceptions, _| {
                exceptions.report_all(move |error| reports.lock().unwrap().push(error.to_string()));
            }
        })
        .create();
    app.scope(async {
        cache::put("a", 17, MINUTE).await?;
        assert_eq!(cache::get::<i32>("a").await?, Some(17));
        Ok::<(), laravel::Error>(())
    })
    .await?;
    assert_eq!(observed.load(Ordering::SeqCst), 1);
    let reports = reports.lock().unwrap();
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[0], "observer error");
    assert!(reports[1].contains("observer panic"));
    Ok(())
}
