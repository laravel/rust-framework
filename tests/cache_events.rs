//! Events the cache dispatches as values are read, written and removed.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use laravel::Application;
use laravel::cache::events::{CacheFlushed, CacheHit, CacheMissed, KeyForgotten, KeyWritten};
use laravel::cache::{self, CacheManager};
use laravel::config::Env;
use laravel::event::{self, Event, EventFake};

const MINUTE: Duration = Duration::from_secs(60);

fn app() -> Application {
    Application::configure().with_env(Env::default()).create()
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

            assert_eq!(
                keys(&events, |forgotten: &KeyForgotten| &forgotten.key),
                ["a", "missing", "b", "c"]
            );
            let _ = events.assert_dispatched_times::<CacheFlushed>(1);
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
            let _ = events.assert_not_dispatched::<KeyForgotten>();
            Ok(())
        })
        .await
}

#[tokio::test]
async fn listeners_receive_events_and_their_errors_fail_the_operation() -> laravel::Result<()> {
    let writes = Arc::new(AtomicUsize::new(0));
    let app = Application::configure()
        .with_env(Env::default())
        .with_events({
            let writes = Arc::clone(&writes);
            move |events, _| {
                events.listen(move |written: Event<KeyWritten>| {
                    let writes = Arc::clone(&writes);
                    async move {
                        writes.fetch_add(1, Ordering::SeqCst);
                        if written.key == "rejected" {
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

        let rejected = cache::put("rejected", 1, MINUTE).await.unwrap_err();
        assert!(rejected.to_string().contains("listener failed"));
        assert!(
            cache::has("rejected").await?,
            "the value was stored before the listener ran"
        );
        Ok::<_, laravel::Error>(())
    })
    .await?;

    assert_eq!(writes.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn outside_the_application_nothing_is_announced() -> laravel::Result<()> {
    let writes = Arc::new(AtomicUsize::new(0));
    let app = Application::configure()
        .with_env(Env::default())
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

    store.put("user", "Taylor", MINUTE).await?;
    assert_eq!(store.get::<String>("user").await?.as_deref(), Some("Taylor"));
    assert_eq!(writes.load(Ordering::SeqCst), 0);

    app.scope(store.put("user", "Abigail", MINUTE)).await?;
    assert_eq!(
        writes.load(Ordering::SeqCst),
        1,
        "inside the application, writes are announced"
    );
    Ok(())
}
