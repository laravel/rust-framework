use std::sync::{Arc, Mutex};
use std::time::Duration;

use laravel::Application;
use laravel::cache;
use laravel::cache::events::{CacheHit, CacheMissed, KeyForgotten, KeyWritten};
use laravel::config::Env;
use laravel::container::Inject;
use laravel::event::{self, Event};
use laravel::foundation::ApplicationBuilder;

const MINUTE: Duration = Duration::from_secs(60);

#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<String>>>);

impl Seen {
    fn push(&self, value: String) {
        self.0.lock().unwrap().push(value);
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

fn listening(seen: &Seen) -> ApplicationBuilder {
    let seen = seen.clone();

    Application::configure()
        .replace_env(Env::default())
        .with_services(move |services| {
            services.instance(seen);
        })
        .with_events(|events, _| {
            events.listen(|event: Event<CacheHit>, seen: Inject<Seen>| async move {
                seen.push(format!("hit {} in {}", event.key, event.store));
            });
            events.listen(|event: Event<CacheMissed>, seen: Inject<Seen>| async move {
                seen.push(format!("missed {} in {}", event.key, event.store));
            });
            events.listen(|event: Event<KeyWritten>, seen: Inject<Seen>| async move {
                seen.push(format!(
                    "wrote {} in {} for {}s",
                    event.key,
                    event.store,
                    event.ttl.as_secs()
                ));
            });
            events.listen(|event: Event<KeyForgotten>, seen: Inject<Seen>| async move {
                seen.push(format!("forgot {} in {}", event.key, event.store));
            });
        })
}

#[tokio::test]
async fn listeners_receive_reads_writes_and_removals() -> laravel::Result<()> {
    let seen = Seen::default();
    listening(&seen)
        .create()
        .scope(async || {
            cache::get::<String>("user").await?;
            cache::put("user", "Taylor", MINUTE).await?;
            cache::get::<String>("user").await?;
            cache::has("user").await?;
            cache::many::<String>(["user", "missing"]).await?;
            cache::put_many([("a", 1), ("b", 2)], MINUTE * 2).await?;
            assert!(cache::add("claim", true, MINUTE).await?);
            assert!(!cache::add("claim", false, MINUTE).await?);
            cache::increment("a", 1).await?;
            cache::touch("a", MINUTE).await?;
            assert!(cache::forget("a").await?);
            assert!(!cache::forget("missing").await?);
            assert_eq!(cache::pull::<i64>("b").await?, Some(2));
            cache::put("claim", false, Duration::ZERO).await?;
            cache::flush().await
        })
        .await?;

    assert_eq!(
        seen.take(),
        [
            "missed user in memory",
            "wrote user in memory for 60s",
            "hit user in memory",
            "hit user in memory",
            "hit user in memory",
            "missed missing in memory",
            "wrote a in memory for 120s",
            "wrote b in memory for 120s",
            "wrote claim in memory for 60s",
            "forgot a in memory",
            "hit b in memory",
            "forgot b in memory",
            "forgot claim in memory",
        ]
    );
    Ok(())
}

#[tokio::test]
async fn memoized_reads_and_framework_keys_dispatch_nothing() -> laravel::Result<()> {
    let seen = Seen::default();
    listening(&seen)
        .create()
        .scope(async || {
            let memo = cache::memo()?;
            memo.get::<String>("settings").await?;
            memo.get::<String>("settings").await?;
            cache::remember("users", MINUTE, || async { Ok(1) }).await?;
            cache::remember("users", MINUTE, || async { Ok(2) }).await?;
            cache::flexible("stats", MINUTE, MINUTE * 2, || async { Ok(1) }).await?;
            cache::flexible("stats", MINUTE, MINUTE * 2, || async { Ok(2) }).await?;
            cache::lock("reports", MINUTE)?.get(|| async { Ok(()) }).await?;
            Ok::<_, laravel::Error>(())
        })
        .await?;

    assert_eq!(
        seen.take(),
        [
            "missed settings in memory",
            "missed users in memory",
            "wrote users in memory for 60s",
            "hit users in memory",
            "missed stats in memory",
            "wrote stats in memory for 120s",
            "hit stats in memory",
        ]
    );
    Ok(())
}

async fn panicking(_: Event<CacheHit>) {
    panic!("listener panicked");
}

#[tokio::test]
async fn a_failing_listener_is_reported_without_failing_the_cache() -> laravel::Result<()> {
    let reported = Seen::default();
    let app = Application::configure()
        .replace_env(Env::default())
        .with_errors({
            let reported = reported.clone();
            move |errors, _| {
                errors.report_all(move |error| reported.push(error.to_string()));
            }
        })
        .with_events(|events, _| {
            events.listen(|_: Event<CacheMissed>| async { Err::<(), _>(laravel::abort_with(500, "listener broke")) });
            events.listen(panicking);
        })
        .create();

    let value = app
        .scope(async || {
            assert_eq!(cache::get::<String>("user").await?, None);
            cache::put("user", "Taylor", MINUTE).await?;
            cache::get::<String>("user").await
        })
        .await?;

    assert_eq!(value.as_deref(), Some("Taylor"));
    let reported = reported.take();
    assert_eq!(reported.len(), 2, "{reported:?}");
    assert!(reported[0].contains("listener broke"), "{reported:?}");
    assert!(reported[1].contains("listener panicked"), "{reported:?}");
    Ok(())
}

#[tokio::test]
async fn without_listeners_the_cache_dispatches_nothing() -> laravel::Result<()> {
    let app = Application::configure().replace_env(Env::default()).create();

    app.scope(async || {
        let events = event::fake().only::<laravel::queue::events::JobQueued>();
        cache::put("user", "Taylor", MINUTE).await?;
        assert_eq!(cache::get::<String>("user").await?.as_deref(), Some("Taylor"));
        assert!(cache::forget("user").await?);
        events.assert_nothing_dispatched();

        let events = event::fake();
        cache::get::<String>("user").await?;
        cache::put("user", "Abigail", MINUTE).await?;
        events.assert_dispatched_where::<CacheMissed>(|event| event.key == "user" && event.store == "memory");
        events.assert_dispatched_where::<KeyWritten>(|event| event.key == "user" && event.ttl.as_secs() == 60);
        Ok(())
    })
    .await
}

#[cfg(feature = "database-sqlite")]
#[tokio::test]
async fn listeners_run_at_once_inside_a_database_transaction() -> laravel::Result<()> {
    use laravel::config::database::ConnectionConfig;
    use laravel::db;

    let seen = Seen::default();
    let app = listening(&seen)
        .with_config(|config, _| {
            let mut connection = ConnectionConfig::new("sqlite::memory:");
            connection.max_connections = 1;
            config.database.default = "primary".into();
            config.database.connections.insert("primary".into(), connection);
        })
        .create();

    app.scope(async || {
        let rolled_back = db::transaction(async |_| {
            cache::put("user", "Taylor", MINUTE).await?;
            assert_eq!(seen.take(), ["wrote user in memory for 60s"]);
            Err::<(), _>(laravel::abort_with(500, "roll back"))
        })
        .await;
        assert!(rolled_back.is_err());
        assert_eq!(cache::get::<String>("user").await?.as_deref(), Some("Taylor"));
        assert_eq!(seen.take(), ["hit user in memory"]);
        Ok(())
    })
    .await
}
