use std::time::Duration;

use laravel::Application;
use laravel::cache;
use laravel::config::Env;
use laravel::config::cache::StoreConfig;
use laravel::container::Inject;
use laravel::queue::{self, Queueable, job};
use laravel::time::ToSpan;
use tokio::sync::Notify;

use crate::queue::Records;

#[derive(Default)]
struct Gate {
    entered: Notify,
    proceed: Notify,
}

#[derive(Queueable)]
struct IndexProduct {
    product_id: u32,
    tag: String,
}

impl IndexProduct {
    fn new(product_id: u32, tag: &str) -> Self {
        Self {
            product_id,
            tag: tag.into(),
        }
    }
}

#[job(unique, unique_for = 1.hours())]
impl IndexProduct {
    fn unique_id(&self) -> u32 {
        self.product_id
    }

    async fn handle(self, records: Inject<Records>) {
        records.push(format!("indexed {} ({})", self.product_id, self.tag));
    }
}

#[derive(Queueable)]
struct RebuildCatalog(String);

#[job(unique)]
impl RebuildCatalog {
    async fn handle(self, records: Inject<Records>) {
        records.push(format!("catalog {}", self.0));
    }
}

#[derive(Queueable)]
struct HoldUnique {
    id: u32,
    tag: String,
    fail: bool,
}

#[job(unique, unique_for = 5.minutes())]
impl HoldUnique {
    fn unique_id(&self) -> u32 {
        self.id
    }

    async fn handle(self, records: Inject<Records>, gate: Inject<Gate>) -> laravel::Result<()> {
        records.push(format!("start {} ({})", self.id, self.tag));
        gate.entered.notify_one();
        gate.proceed.notified().await;
        records.push(format!("end {} ({})", self.id, self.tag));
        if self.fail {
            return Err(laravel::abort_with(500, "boom"));
        }
        Ok(())
    }
}

#[derive(Queueable)]
struct HoldUntilProcessing {
    id: u32,
    tag: String,
}

#[job(unique_until_processing, unique_for = 5.minutes())]
impl HoldUntilProcessing {
    fn unique_id(&self) -> u32 {
        self.id
    }

    async fn handle(self, records: Inject<Records>, gate: Inject<Gate>) {
        records.push(format!("processing {} ({})", self.id, self.tag));
        if self.tag == "first" {
            gate.entered.notify_one();
            gate.proceed.notified().await;
        }
        records.push(format!("done {} ({})", self.id, self.tag));
    }
}

#[derive(Queueable)]
struct CustomStoreJob {
    id: u32,
    tag: String,
}

#[job(unique_for = 10.minutes(), unique_via = "locks")]
impl CustomStoreJob {
    fn unique_id(&self) -> u32 {
        self.id
    }

    async fn handle(self, records: Inject<Records>) {
        records.push(format!("custom {} ({})", self.id, self.tag));
    }
}

#[derive(Queueable)]
struct DynamicUniqueJob {
    id: u32,
    ttl_secs: u64,
    store: Option<String>,
    tag: String,
}

#[job(unique)]
impl DynamicUniqueJob {
    fn unique_id(&self) -> u32 {
        self.id
    }

    fn unique_for(&self) -> Duration {
        Duration::from_secs(self.ttl_secs)
    }

    fn unique_via(&self) -> Option<&str> {
        self.store.as_deref()
    }

    async fn handle(self, records: Inject<Records>) {
        records.push(format!("dynamic {} ({})", self.id, self.tag));
    }
}

fn app_with_sync() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.queue.default = "sync".into();
            config.cache.add_store("locks", StoreConfig::Memory);
        })
        .with_services(|services| {
            services.instance(Records::default());
            services.instance(Gate::default());
        })
        .create()
}

#[tokio::test]
async fn fakes_deduplicate_unique_jobs_and_respect_expiry() {
    let app = app_with_sync();

    app.scope(async || {
        let queue = queue::fake();

        IndexProduct::new(1, "first").dispatch().await?;
        IndexProduct::new(1, "duplicate").dispatch().await?;
        IndexProduct::new(2, "other").dispatch().await?;
        RebuildCatalog("first".into()).dispatch().await?;
        RebuildCatalog("duplicate".into()).dispatch().await?;

        queue.assert_pushed_times::<IndexProduct>(2);
        queue.assert_pushed_where::<IndexProduct>(|job| job.product_id == 1 && job.tag == "first");
        queue.assert_pushed_where::<IndexProduct>(|job| job.product_id == 2 && job.tag == "other");
        queue.assert_not_pushed_where::<IndexProduct>(|job| job.tag == "duplicate");
        queue.assert_pushed_times::<RebuildCatalog>(1);

        // Lock still held before `unique_for` (1 hour) elapses.
        app.travel(59.minutes());
        IndexProduct::new(1, "still-locked").dispatch().await?;
        queue.assert_pushed_times::<IndexProduct>(2);

        // Once `unique_for` elapses, a new dispatch acquires the lock and is recorded.
        app.travel(2.minutes());
        IndexProduct::new(1, "after-expiry").dispatch().await?;
        queue.assert_pushed_times::<IndexProduct>(3);
        queue.assert_pushed_where::<IndexProduct>(|job| job.product_id == 1 && job.tag == "after-expiry");

        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn custom_cache_store_and_dynamic_methods_isolate_locks() {
    let app = app_with_sync();

    app.scope(async || {
        let queue = queue::fake();

        CustomStoreJob {
            id: 7,
            tag: "first".into(),
        }
        .dispatch()
        .await?;
        CustomStoreJob {
            id: 7,
            tag: "dup".into(),
        }
        .dispatch()
        .await?;
        queue.assert_pushed_times::<CustomStoreJob>(1);

        // Lock exists in the custom `locks` store, not the default store.
        let lock_key = format!("laravel:unique:{}:7", <CustomStoreJob as laravel::queue::Job>::NAME);
        assert!(!cache::lock(&lock_key, 10.minutes())?.is_locked().await?);
        assert!(cache::store("locks")?.lock(&lock_key, 10.minutes()).is_locked().await?);

        // Releasing the lock in `locks` lets a new dispatch succeed.
        cache::store("locks")?
            .lock(&lock_key, 10.minutes())
            .force_release()
            .await?;
        CustomStoreJob {
            id: 7,
            tag: "after-release".into(),
        }
        .dispatch()
        .await?;
        queue.assert_pushed_times::<CustomStoreJob>(2);

        // Dynamic `unique_for` and `unique_via` methods.
        DynamicUniqueJob {
            id: 9,
            ttl_secs: 30,
            store: Some("locks".into()),
            tag: "first".into(),
        }
        .dispatch()
        .await?;
        DynamicUniqueJob {
            id: 9,
            ttl_secs: 30,
            store: Some("locks".into()),
            tag: "dup".into(),
        }
        .dispatch()
        .await?;
        queue.assert_pushed_times::<DynamicUniqueJob>(1);

        app.travel(31.seconds());
        DynamicUniqueJob {
            id: 9,
            ttl_secs: 30,
            store: Some("locks".into()),
            tag: "expired".into(),
        }
        .dispatch()
        .await?;
        queue.assert_pushed_times::<DynamicUniqueJob>(2);

        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn sync_driver_holds_lock_while_running_and_releases_on_success_and_failure() {
    let app = app_with_sync();
    let gate = app.resolve::<Gate>().await;

    let running = {
        let app = app.clone();
        tokio::spawn(async move {
            app.scope(async || {
                HoldUnique {
                    id: 1,
                    tag: "first".into(),
                    fail: false,
                }
                .dispatch()
                .await
            })
            .await
        })
    };

    gate.entered.notified().await;

    // While the first sync job is running, a duplicate is dropped.
    app.scope(async || {
        HoldUnique {
            id: 1,
            tag: "duplicate".into(),
            fail: false,
        }
        .dispatch()
        .await
    })
    .await
    .unwrap();

    gate.proceed.notify_one();
    running.await.unwrap().unwrap();

    // After completion, the lock is released and another dispatch runs.
    let failing = {
        let app = app.clone();
        tokio::spawn(async move {
            app.scope(async || {
                HoldUnique {
                    id: 1,
                    tag: "failing".into(),
                    fail: true,
                }
                .dispatch()
                .await
            })
            .await
        })
    };
    gate.entered.notified().await;
    gate.proceed.notify_one();
    assert!(failing.await.unwrap().is_err());

    // After failure, the lock is also released cleanly.
    let third = {
        let app = app.clone();
        tokio::spawn(async move {
            app.scope(async || {
                HoldUnique {
                    id: 1,
                    tag: "after-failure".into(),
                    fail: false,
                }
                .dispatch()
                .await
            })
            .await
        })
    };
    gate.entered.notified().await;
    gate.proceed.notify_one();
    third.await.unwrap().unwrap();

    assert_eq!(
        app.resolve::<Records>().await.all(),
        [
            "start 1 (first)",
            "end 1 (first)",
            "start 1 (failing)",
            "end 1 (failing)",
            "start 1 (after-failure)",
            "end 1 (after-failure)",
        ]
    );
}

#[tokio::test]
async fn sync_unique_until_processing_releases_before_handle() {
    let app = app_with_sync();
    let gate = app.resolve::<Gate>().await;

    let first = {
        let app = app.clone();
        tokio::spawn(async move {
            app.scope(async || {
                HoldUntilProcessing {
                    id: 1,
                    tag: "first".into(),
                }
                .dispatch()
                .await
            })
            .await
        })
    };

    gate.entered.notified().await;

    // Lock was already released right before `handle`, so a concurrent dispatch runs immediately!
    app.scope(async || {
        HoldUntilProcessing {
            id: 1,
            tag: "second".into(),
        }
        .dispatch()
        .await
    })
    .await
    .unwrap();

    gate.proceed.notify_one();
    first.await.unwrap().unwrap();

    assert_eq!(
        app.resolve::<Records>().await.all(),
        [
            "processing 1 (first)",
            "processing 1 (second)",
            "done 1 (second)",
            "done 1 (first)",
        ]
    );
}

#[tokio::test]
async fn discard_connection_does_not_leak_unique_locks() {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.queue.default = "discard".into();
        })
        .with_services(|services| {
            services.instance(Records::default());
        })
        .create();

    app.scope(async || {
        IndexProduct::new(1, "discarded").dispatch().await?;
        let queue = queue::fake();
        IndexProduct::new(1, "recorded").dispatch().await?;
        queue.assert_pushed_times::<IndexProduct>(1);
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn bulk_dispatches_skip_duplicate_unique_jobs() {
    let app = app_with_sync();

    app.scope(async || {
        let queue = queue::fake();
        queue::bulk([
            IndexProduct::new(1, "first"),
            IndexProduct::new(1, "dup"),
            IndexProduct::new(2, "second"),
        ])
        .await?;

        queue.assert_pushed_times::<IndexProduct>(2);
        queue.assert_pushed_where::<IndexProduct>(|job| job.product_id == 1 && job.tag == "first");
        queue.assert_pushed_where::<IndexProduct>(|job| job.product_id == 2 && job.tag == "second");
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn dispatch_sync_runs_immediately_even_when_a_unique_lock_is_held() {
    let app = app_with_sync();

    app.scope(async || {
        let queue = queue::fake();
        IndexProduct::new(1, "queued").dispatch().await?;
        queue.assert_pushed_times::<IndexProduct>(1);
        drop(queue);

        IndexProduct::new(1, "sync").dispatch_sync().await?;
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();

    assert_eq!(app.resolve::<Records>().await.all(), ["indexed 1 (sync)"]);
}

#[cfg(feature = "database-sqlite")]
mod database {
    use laravel::config::database::ConnectionConfig;
    use laravel::config::queue::DatabaseQueue;
    use laravel::db;
    use laravel::queue::Attempt;
    use laravel::testing::{MakesConsoleRequests, TestCommandResult};
    use laravel::time::Timestamp;

    use super::*;
    use crate::queue::database::{create_failed_table, create_table};

    const NOW: i64 = 1_800_000_000;

    #[derive(Queueable)]
    struct FlakyUnique {
        id: u32,
        fail_attempts: u32,
        delete_self: bool,
        redispatch_on_fail: bool,
    }

    #[job(unique, unique_for = 10.minutes(), tries = 2)]
    impl FlakyUnique {
        fn unique_id(&self) -> u32 {
            self.id
        }

        async fn handle(self, records: Inject<Records>, attempt: &Attempt) -> laravel::Result<()> {
            records.push(format!("run {} attempt {}", self.id, attempt.number()));
            if self.delete_self {
                attempt.delete();
                return Ok(());
            }
            if attempt.number() <= self.fail_attempts {
                return Err(laravel::abort_with(500, "transient failure"));
            }
            Ok(())
        }

        async fn failed(self, _error: &laravel::Error, records: Inject<Records>) -> laravel::Result<()> {
            records.push(format!("failed {}", self.id));
            if self.redispatch_on_fail {
                FlakyUnique {
                    id: self.id,
                    fail_attempts: 0,
                    delete_self: false,
                    redispatch_on_fail: false,
                }
                .dispatch()
                .await?;
            }
            Ok(())
        }
    }

    #[derive(Queueable)]
    struct ExpiringUnique {
        id: u32,
        tag: String,
    }

    #[job(unique_for = 1.minutes())]
    impl ExpiringUnique {
        fn unique_id(&self) -> u32 {
            self.id
        }

        async fn handle(self, records: Inject<Records>, gate: Inject<Gate>) {
            records.push(format!("start {} ({})", self.id, self.tag));
            if self.tag == "first" {
                gate.entered.notify_one();
                gate.proceed.notified().await;
            }
            records.push(format!("end {} ({})", self.id, self.tag));
        }
    }

    async fn application(directory: &crate::support::TempDir) -> Application {
        let url = format!("sqlite://{}?mode=rwc", directory.join("queue.sqlite").display());
        let app = Application::configure()
            .replace_env(Env::default())
            .with_config(move |config, _| {
                config.queue.default = "database".into();
                config
                    .queue
                    .add_connection("broken", DatabaseQueue::new().table("missing_jobs"));
                config.cache.add_store("locks", StoreConfig::Memory);
                config.database.default = "primary".into();
                config
                    .database
                    .connections
                    .insert("primary".into(), ConnectionConfig::new(url));
            })
            .with_services(|services| {
                services.instance(Records::default());
                services.instance(Gate::default());
            })
            .with_events(|events, _| {
                events.discover(env!("CARGO_CRATE_NAME"));
            })
            .create();
        app.scope(async || {
            let connection = db::default_connection()?;
            connection.query(create_table(connection.driver())).statement().await?;
            connection
                .query(create_failed_table(connection.driver()))
                .statement()
                .await
        })
        .await
        .unwrap();
        app.travel_to(Timestamp::from_second(NOW).unwrap());

        app
    }

    async fn work(app: &Application) -> TestCommandResult {
        tokio::time::timeout(Duration::from_secs(30), app.command("queue:work --stop-when-empty"))
            .await
            .expect("the worker should stop once no job is available")
    }

    async fn pending_count(app: &Application) -> i64 {
        app.scope(async || {
            db::default_connection()?
                .query("SELECT COUNT(*) FROM jobs")
                .scalar::<i64>()
                .await
        })
        .await
        .unwrap()
        .unwrap_or_default()
    }

    async fn records(app: &Application) -> Vec<String> {
        app.resolve::<Records>().await.all()
    }

    #[tokio::test]
    async fn standard_unique_job_deduplicates_while_queued_and_releases_after_completion() {
        let directory = crate::support::TempDir::new("queue-unique-standard");
        let app = application(&directory).await;

        app.scope(async || {
            IndexProduct::new(1, "first").dispatch().await?;
            IndexProduct::new(1, "duplicate").dispatch().await?;
            IndexProduct::new(2, "independent").dispatch().await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();

        assert_eq!(pending_count(&app).await, 2, "only one job per unique_id is enqueued");

        work(&app).await.assert_successful();
        assert_eq!(records(&app).await, ["indexed 1 (first)", "indexed 2 (independent)"]);

        // Lock was released upon completion, so another dispatch for product 1 now enqueues.
        app.scope(async || IndexProduct::new(1, "after-complete").dispatch().await)
            .await
            .unwrap();
        assert_eq!(pending_count(&app).await, 1);

        work(&app).await.assert_successful();
        assert_eq!(
            records(&app).await,
            [
                "indexed 1 (first)",
                "indexed 2 (independent)",
                "indexed 1 (after-complete)",
            ]
        );
    }

    #[tokio::test]
    async fn standard_unique_job_holds_lock_across_retries_and_releases_on_permanent_failure_or_delete() {
        let directory = crate::support::TempDir::new("queue-unique-retries");
        let app = application(&directory).await;

        // Dispatch a job that fails attempt 1 and will be retried (tries = 2).
        app.scope(async || {
            FlakyUnique {
                id: 10,
                fail_attempts: 2,
                delete_self: false,
                redispatch_on_fail: true,
            }
            .dispatch()
            .await
        })
        .await
        .unwrap();

        // Run attempt 1 only (`--max-jobs=1`): it fails and is released back for retry.
        app.command("queue:work --max-jobs=1 --stop-when-empty")
            .await
            .assert_successful();
        assert_eq!(records(&app).await, ["run 10 attempt 1"]);

        // While waiting for retry, the unique lock is STILL held.
        app.scope(async || {
            FlakyUnique {
                id: 10,
                fail_attempts: 0,
                delete_self: false,
                redispatch_on_fail: false,
            }
            .dispatch()
            .await
        })
        .await
        .unwrap();
        assert_eq!(
            pending_count(&app).await,
            1,
            "duplicate dispatch must be skipped while original job is retrying"
        );

        // Run attempt 2: it fails permanently, releases the lock BEFORE `failed()`, so `failed()`
        // can re-dispatch a fresh job for the same unique ID!
        app.command("queue:work --max-jobs=1 --stop-when-empty")
            .await
            .assert_successful();
        assert_eq!(
            records(&app).await,
            ["run 10 attempt 1", "run 10 attempt 2", "failed 10"]
        );
        assert_eq!(
            pending_count(&app).await,
            1,
            "lock released on permanent failure allows re-dispatch from failed() hook"
        );

        // Process the re-dispatched job.
        work(&app).await.assert_successful();
        assert_eq!(
            records(&app).await,
            ["run 10 attempt 1", "run 10 attempt 2", "failed 10", "run 10 attempt 1",]
        );

        // Self-deleting job also releases its lock.
        app.scope(async || {
            FlakyUnique {
                id: 20,
                fail_attempts: 0,
                delete_self: true,
                redispatch_on_fail: false,
            }
            .dispatch()
            .await
        })
        .await
        .unwrap();
        work(&app).await.assert_successful();
        app.scope(async || {
            FlakyUnique {
                id: 20,
                fail_attempts: 0,
                delete_self: false,
                redispatch_on_fail: false,
            }
            .dispatch()
            .await
        })
        .await
        .unwrap();
        assert_eq!(pending_count(&app).await, 1);
    }

    #[tokio::test]
    async fn unique_until_processing_releases_lock_when_worker_starts_handle() {
        let directory = crate::support::TempDir::new("queue-unique-until-processing");
        let app = application(&directory).await;
        let gate = app.resolve::<Gate>().await;

        app.scope(async || {
            HoldUntilProcessing {
                id: 5,
                tag: "first".into(),
            }
            .dispatch()
            .await?;
            // While still queued (not yet processing), duplicate is dropped.
            HoldUntilProcessing {
                id: 5,
                tag: "queued-dup".into(),
            }
            .dispatch()
            .await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
        assert_eq!(pending_count(&app).await, 1);

        // Start a worker for one job; it will pause inside `handle()`.
        let worker = {
            let app = app.clone();
            tokio::spawn(async move { app.command("queue:work --max-jobs=1 --stop-when-empty").await })
        };

        gate.entered.notified().await;

        // While the first job is STILL running `handle()`, the lock is already released!
        app.scope(async || {
            HoldUntilProcessing {
                id: 5,
                tag: "while-running".into(),
            }
            .dispatch()
            .await
        })
        .await
        .unwrap();
        assert_eq!(
            pending_count(&app).await,
            2,
            "the first job is reserved and the new dispatch is now queued"
        );

        gate.proceed.notify_one();
        worker.await.unwrap().assert_successful();

        // Now process the second dispatch that arrived while the first was running.
        work(&app).await.assert_successful();
        assert_eq!(
            records(&app).await,
            [
                "processing 5 (first)",
                "done 5 (first)",
                "processing 5 (while-running)",
                "done 5 (while-running)",
            ]
        );
    }

    #[tokio::test]
    async fn standard_unique_mode_keeps_lock_while_worker_is_running_handle() {
        let directory = crate::support::TempDir::new("queue-unique-during-run");
        let app = application(&directory).await;
        let gate = app.resolve::<Gate>().await;

        app.scope(async || {
            HoldUnique {
                id: 8,
                tag: "first".into(),
                fail: false,
            }
            .dispatch()
            .await
        })
        .await
        .unwrap();

        let worker = {
            let app = app.clone();
            tokio::spawn(async move { app.command("queue:work --max-jobs=1 --stop-when-empty").await })
        };

        gate.entered.notified().await;

        // While running in standard unique mode, a duplicate MUST be skipped.
        app.scope(async || {
            HoldUnique {
                id: 8,
                tag: "while-running".into(),
                fail: false,
            }
            .dispatch()
            .await
        })
        .await
        .unwrap();
        assert_eq!(
            pending_count(&app).await,
            1,
            "only the currently reserved job exists; duplicate was dropped"
        );

        gate.proceed.notify_one();
        worker.await.unwrap().assert_successful();
        assert_eq!(pending_count(&app).await, 0);

        // Once finished, a subsequent dispatch enqueues.
        app.scope(async || {
            HoldUnique {
                id: 8,
                tag: "after-finish".into(),
                fail: false,
            }
            .dispatch()
            .await
        })
        .await
        .unwrap();
        assert_eq!(pending_count(&app).await, 1);
    }

    #[tokio::test]
    async fn expired_job_finishing_late_does_not_release_newer_jobs_lock() {
        let directory = crate::support::TempDir::new("queue-unique-owner-safety");
        let app = application(&directory).await;
        let gate = app.resolve::<Gate>().await;

        app.scope(async || {
            ExpiringUnique {
                id: 3,
                tag: "first".into(),
            }
            .dispatch()
            .await
        })
        .await
        .unwrap();

        let worker = {
            let app = app.clone();
            tokio::spawn(async move { app.command("queue:work --max-jobs=1 --stop-when-empty").await })
        };

        gate.entered.notified().await;

        // Advance past `unique_for = 1.minutes()` while `first` is still running.
        app.travel(2.minutes());

        // A second dispatch now acquires a fresh lock with a new owner.
        app.scope(async || {
            ExpiringUnique {
                id: 3,
                tag: "second".into(),
            }
            .dispatch()
            .await
        })
        .await
        .unwrap();
        assert_eq!(pending_count(&app).await, 2);

        // Let `first` finish; its release must NOT clear `second`'s lock!
        gate.proceed.notify_one();
        worker.await.unwrap().assert_successful();

        // A third dispatch while `second` is still queued MUST be dropped!
        app.scope(async || {
            ExpiringUnique {
                id: 3,
                tag: "third-dup".into(),
            }
            .dispatch()
            .await
        })
        .await
        .unwrap();
        assert_eq!(pending_count(&app).await, 1);

        work(&app).await.assert_successful();
        assert_eq!(
            records(&app).await,
            ["start 3 (first)", "end 3 (first)", "start 3 (second)", "end 3 (second)",]
        );
    }

    #[tokio::test]
    async fn failed_push_and_rolled_back_transactions_do_not_leave_stuck_locks() {
        let directory = crate::support::TempDir::new("queue-unique-edges");
        let app = application(&directory).await;

        app.scope(async || {
            // Failed push releases its lock immediately.
            let refused = IndexProduct::new(1, "refused").dispatch().on_connection("broken").await;
            assert!(refused.is_err());

            // Rolled-back transaction never acquires the lock.
            let rolled_back = db::default_connection()?
                .transaction(async |_| {
                    IndexProduct::new(1, "rolled-back").dispatch().await?;
                    Err::<(), _>(laravel::abort_with(500, "rolled back"))
                })
                .await;
            assert!(rolled_back.is_err());

            // Committed transaction acquires the lock on commit and pushes the job.
            db::default_connection()?
                .transaction(async |_| {
                    IndexProduct::new(1, "committed").dispatch().await?;
                    // Still uncommitted, so the lock hasn't been acquired yet and jobs table is empty.
                    Ok::<_, laravel::Error>(())
                })
                .await?;

            // Now the lock IS held, so a duplicate is skipped.
            IndexProduct::new(1, "after-commit-dup").dispatch().await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();

        assert_eq!(pending_count(&app).await, 1);
        work(&app).await.assert_successful();
        assert_eq!(records(&app).await, ["indexed 1 (committed)"]);
    }

    #[tokio::test]
    async fn custom_cache_store_works_end_to_end_with_database_worker() {
        let directory = crate::support::TempDir::new("queue-unique-custom-store");
        let app = application(&directory).await;

        app.scope(async || {
            CustomStoreJob {
                id: 42,
                tag: "first".into(),
            }
            .dispatch()
            .await?;
            CustomStoreJob {
                id: 42,
                tag: "dup".into(),
            }
            .dispatch()
            .await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();

        assert_eq!(pending_count(&app).await, 1);
        work(&app).await.assert_successful();
        assert_eq!(records(&app).await, ["custom 42 (first)"]);

        // Worker released the lock from the `locks` store, so a second dispatch enqueues.
        app.scope(async || {
            CustomStoreJob {
                id: 42,
                tag: "second".into(),
            }
            .dispatch()
            .await
        })
        .await
        .unwrap();
        assert_eq!(pending_count(&app).await, 1);
        work(&app).await.assert_successful();
        assert_eq!(records(&app).await, ["custom 42 (first)", "custom 42 (second)"]);
    }

    #[derive(Queueable)]
    struct FollowUp(String);

    #[job]
    impl FollowUp {
        async fn handle(self, records: Inject<Records>) {
            records.push(format!("followup {}", self.0));
        }
    }

    #[derive(laravel::event::Event, Queueable)]
    struct StockChanged {
        sku: String,
        delta: i32,
    }

    struct SyncStock;

    #[laravel::event::listener(queued, unique, unique_for = 10.minutes())]
    impl SyncStock {
        fn unique_id(event: &StockChanged) -> &str {
            &event.sku
        }

        async fn handle(event: laravel::event::Event<StockChanged>, records: Inject<Records>) {
            records.push(format!("stock {} ({})", event.sku, event.delta));
        }
    }

    #[tokio::test]
    async fn chains_batches_and_queued_listeners_respect_unique_jobs() {
        let directory = crate::support::TempDir::new("queue-unique-chains-batches");
        let app = application(&directory).await;

        app.scope(async || {
            let connection = db::default_connection()?;
            for table in crate::queue_batches::create_batch_tables(connection.driver()) {
                connection.query(table).statement().await?;
            }
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();

        // Chains: duplicate chain starting with same unique job is dropped.
        app.scope(async || {
            queue::chain((IndexProduct::new(100, "first"), FollowUp("first".into()))).await?;
            queue::chain((IndexProduct::new(100, "dup"), FollowUp("dup".into()))).await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();

        assert_eq!(pending_count(&app).await, 1);
        work(&app).await.assert_successful();
        assert_eq!(records(&app).await, ["indexed 100 (first)", "followup first"]);
        app.resolve::<Records>().await.clear();

        // Batches: duplicate unique job in a batch is skipped cleanly so the batch finishes.
        let batch_id = app
            .scope(async || {
                queue::batch([
                    IndexProduct::new(200, "first"),
                    IndexProduct::new(200, "dup"),
                    IndexProduct::new(201, "other"),
                ])
                .await
            })
            .await
            .unwrap();

        assert_eq!(pending_count(&app).await, 2);
        work(&app).await.assert_successful();
        let batch = app
            .scope(async || queue::find_batch(batch_id).await)
            .await
            .unwrap()
            .unwrap();
        assert!(
            batch.is_finished(),
            "batch should finish even when duplicate unique jobs were skipped"
        );
        assert_eq!(batch.pending_jobs(), 0);
        assert_eq!(records(&app).await, ["indexed 200 (first)", "indexed 201 (other)"]);
        app.resolve::<Records>().await.clear();

        // Queued listener with `unique`.
        app.scope(async || {
            laravel::event::dispatch(StockChanged {
                sku: "ABC".into(),
                delta: 1,
            })
            .await?;
            laravel::event::dispatch(StockChanged {
                sku: "ABC".into(),
                delta: 2,
            })
            .await?;
            laravel::event::dispatch(StockChanged {
                sku: "XYZ".into(),
                delta: 5,
            })
            .await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();

        assert_eq!(pending_count(&app).await, 2);
        work(&app).await.assert_successful();
        assert_eq!(records(&app).await, ["stock ABC (1)", "stock XYZ (5)"]);
    }
}
