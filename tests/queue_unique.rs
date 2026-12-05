use std::time::Duration;

use laravel::Application;
use laravel::cache::{MemoryStore, Store};
use laravel::config::Env;
use laravel::config::cache::StoreConfig;
use laravel::container::Inject;
use laravel::queue::Queueable;
use laravel::queue::{self, Attempt, UniqueDispatched, job};
use laravel::time::ToSpan;

use crate::queue::Records;

#[derive(Queueable)]
struct GenerateInvoice {
    order: u32,
}

#[job(unique_for = 1.hours())]
impl GenerateInvoice {
    fn unique_id(&self) -> u32 {
        self.order
    }

    async fn handle(self, records: Inject<Records>) {
        records.push(format!("invoiced {}", self.order));
    }
}

#[derive(Queueable)]
struct RebuildSitemap(u32);

#[job(unique_for = 1.hours())]
impl RebuildSitemap {
    async fn handle(self, records: Inject<Records>) {
        records.push(format!("sitemap {}", self.0));
    }
}

#[derive(Queueable)]
struct Charge {
    order: u32,
    failures: u32,
}

#[job(unique_for = 1.hours(), tries = 2, backoff = 10.seconds())]
impl Charge {
    fn unique_id(&self) -> u32 {
        self.order
    }

    async fn handle(self, records: Inject<Records>, attempt: &Attempt) -> laravel::Result<()> {
        records.push(format!("charge {} ran as attempt {}", self.order, attempt.number()));
        if attempt.number() <= self.failures {
            return Err(laravel::abort_with(500, format!("charge {} was declined", self.order)));
        }

        Ok(())
    }

    async fn failed(self, records: Inject<Records>) -> laravel::Result<()> {
        let again = Charge {
            order: self.order,
            failures: 0,
        }
        .dispatch()
        .await?;
        records.push(format!("charge {} failed, and another was {}", self.order, name(again)));

        Ok(())
    }
}

#[derive(Queueable)]
struct Reconcile {
    account: u32,
    again: bool,
}

#[job(unique_for = 1.hours())]
impl Reconcile {
    fn unique_id(&self) -> u32 {
        self.account
    }

    async fn handle(self, records: Inject<Records>) -> laravel::Result<()> {
        if !self.again {
            records.push(format!("reconciled {}", self.account));
            return Ok(());
        }
        let again = Reconcile {
            account: self.account,
            again: false,
        }
        .dispatch()
        .await?;
        records.push(format!("reconciled {}, and another was {}", self.account, name(again)));

        Ok(())
    }
}

fn name(dispatched: UniqueDispatched) -> &'static str {
    match dispatched {
        UniqueDispatched::New(_) => "new",
        UniqueDispatched::Existing => "existing",
        UniqueDispatched::Pending(_) => "pending",
        _ => "unknown",
    }
}

#[derive(Default)]
struct PlainStore(MemoryStore);

impl Store for PlainStore {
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

#[derive(Default)]
struct SharedStore(MemoryStore);

impl Store for SharedStore {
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
    async fn acquire_lock(&self, name: &str, owner: &str, ttl: Duration) -> laravel::Result<bool> {
        tokio::task::yield_now().await;
        self.0.acquire_lock(name, owner, ttl).await
    }
}

fn custom_store(name: &'static str) -> laravel::foundation::ApplicationBuilder {
    Application::configure()
        .replace_env(Env::from_iter([("CACHE_STORE", name)]))
        .with_config(move |config, _| {
            config.cache.add_store(name, StoreConfig::custom(name));
        })
}

#[tokio::test]
async fn a_held_key_skips_the_dispatch_and_tells_the_caller() {
    let app = Application::configure().replace_env(Env::default()).create();

    app.scope(async || {
        let queue = queue::fake();
        let first = GenerateInvoice { order: 1 }.dispatch().await?;
        assert!(matches!(first, UniqueDispatched::New(_)), "{first:?}");
        assert_eq!(
            GenerateInvoice { order: 1 }.dispatch().await?,
            UniqueDispatched::Existing
        );
        let other = GenerateInvoice { order: 2 }.dispatch().await?;
        assert!(matches!(other, UniqueDispatched::New(_)), "{other:?}");
        let sitemap = RebuildSitemap(1).dispatch().await?;
        assert!(matches!(sitemap, UniqueDispatched::New(_)), "{sitemap:?}");
        assert_eq!(
            RebuildSitemap(2).dispatch().await?,
            UniqueDispatched::Existing,
            "a job without a `unique_id` shares one key"
        );
        queue.assert_pushed_times::<GenerateInvoice>(2);
        queue.assert_pushed_times::<RebuildSitemap>(1);

        queue::dispatch(GenerateInvoice { order: 1 }).await?;
        let ids = queue::bulk([
            GenerateInvoice { order: 1 },
            GenerateInvoice { order: 3 },
            GenerateInvoice { order: 3 },
        ])
        .await?;
        assert_eq!(ids.len(), 3);
        queue.assert_pushed_times::<GenerateInvoice>(3);

        app.travel(59.minutes());
        assert_eq!(
            GenerateInvoice { order: 1 }.dispatch().await?,
            UniqueDispatched::Existing
        );
        app.travel(2.minutes());
        let expired = GenerateInvoice { order: 1 }.dispatch().await?;
        assert!(
            matches!(expired, UniqueDispatched::New(_)),
            "the key expires once `unique_for` has passed"
        );
        queue.assert_pushed_times::<GenerateInvoice>(4);
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn concurrent_dispatches_of_one_key_push_one_job() {
    let app = custom_store("shared")
        .with_services(|services| {
            services
                .cache()
                .extend("shared", |_app, _definition| async { Ok(SharedStore::default()) });
        })
        .create();

    app.scope(async || {
        let queue = queue::fake();
        let (first, second) = tokio::join!(
            biased;
            GenerateInvoice { order: 1 }.dispatch(),
            GenerateInvoice { order: 1 }.dispatch()
        );
        let first = first?;
        assert!(matches!(first, UniqueDispatched::New(_)), "{first:?}");
        assert_eq!(second?, UniqueDispatched::Existing);
        queue.assert_pushed_times::<GenerateInvoice>(1);
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_cache_store_without_locks_fails_the_dispatch() {
    let app = custom_store("plain")
        .with_services(|services| {
            services
                .cache()
                .extend("plain", |_app, _definition| async { Ok(PlainStore::default()) });
        })
        .create();

    app.scope(async || {
        let queue = queue::fake();
        let unsupported = GenerateInvoice { order: 1 }.dispatch().await.unwrap_err();
        assert!(
            unsupported.to_string().contains("doesn't support locks"),
            "{unsupported}"
        );
        queue.assert_nothing_pushed();
    })
    .await;
}

#[tokio::test]
async fn the_discard_cache_store_holds_no_key() {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| config.cache.default = "discard".into())
        .create();

    app.scope(async || {
        let queue = queue::fake();
        for _ in 0..2 {
            let dispatched = GenerateInvoice { order: 1 }.dispatch().await?;
            assert!(matches!(dispatched, UniqueDispatched::New(_)), "{dispatched:?}");
        }
        queue.assert_pushed_times::<GenerateInvoice>(2);
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn the_sync_connection_holds_the_key_while_the_job_runs() {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| config.queue.default = "sync".into())
        .with_services(|services| {
            services.instance(Records::default());
        })
        .create();

    app.scope(async || {
        for _ in 0..2 {
            let dispatched = Reconcile {
                account: 1,
                again: true,
            }
            .dispatch()
            .await?;
            assert!(matches!(dispatched, UniqueDispatched::New(_)), "{dispatched:?}");
        }
        for _ in 0..2 {
            let declined = Charge { order: 1, failures: 1 }.dispatch().await;
            assert_eq!(declined.unwrap_err().to_string(), "charge 1 was declined");
        }
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();

    assert_eq!(
        app.resolve::<Records>().await.all(),
        [
            "reconciled 1, and another was existing",
            "reconciled 1, and another was existing",
            "charge 1 ran as attempt 1",
            "charge 1 failed, and another was existing",
            "charge 1 ran as attempt 1",
            "charge 1 failed, and another was existing",
        ]
    );
}

#[cfg(feature = "database-sqlite")]
mod database {
    use laravel::config::Config;
    use laravel::config::database::ConnectionConfig;
    use laravel::config::queue::{DatabaseQueue, FailedJobs};
    use laravel::db;
    use laravel::testing::{MakesConsoleRequests, TestCommandResult};

    use super::*;
    use crate::queue::database::{create_failed_table, create_table};
    use crate::queue_batches::create_batch_tables;

    #[derive(Queueable)]
    struct Note(String);

    #[job]
    impl Note {
        async fn handle(self, records: Inject<Records>) {
            records.push(self.0);
        }
    }

    #[derive(Queueable)]
    struct Wait(u32);

    #[job(unique_for = 1.hours(), tries = 2)]
    impl Wait {
        fn unique_id(&self) -> u32 {
            self.0
        }

        async fn handle(self, records: Inject<Records>, attempt: &Attempt) {
            records.push(format!("wait {} ran as attempt {}", self.0, attempt.number()));
            if attempt.number() == 1 {
                attempt.release(1.minutes());
            }
        }
    }

    #[derive(Queueable)]
    struct Withdraw(u32);

    #[job(unique_for = 1.hours())]
    impl Withdraw {
        fn unique_id(&self) -> u32 {
            self.0
        }

        async fn handle(self, records: Inject<Records>, attempt: &Attempt) {
            records.push(format!("withdrew {}", self.0));
            attempt.delete();
        }
    }

    #[derive(Queueable)]
    struct SyncFeed {
        feed: u32,
        again: bool,
    }

    #[job(unique_for = 1.hours(), unique_until_processing)]
    impl SyncFeed {
        fn unique_id(&self) -> u32 {
            self.feed
        }

        async fn handle(self, records: Inject<Records>) -> laravel::Result<()> {
            if !self.again {
                records.push(format!("synced {}", self.feed));
                return Ok(());
            }
            let again = SyncFeed {
                feed: self.feed,
                again: false,
            }
            .dispatch()
            .await?;
            records.push(format!("synced {}, and another was {}", self.feed, name(again)));

            Ok(())
        }
    }

    #[derive(Queueable)]
    struct Reclaimed(u32);

    #[job(unique_for = 1.hours())]
    impl Reclaimed {
        fn unique_id(&self) -> u32 {
            self.0
        }

        async fn handle(self, records: Inject<Records>) -> laravel::Result<()> {
            db::default_connection()?
                .query("UPDATE jobs SET attempts = attempts + 1")
                .statement()
                .await?;
            records.push(format!("reclaimed {}", self.0));

            Ok(())
        }
    }

    async fn application(directory: &crate::support::TempDir) -> Application {
        application_with(directory, |_| {}).await
    }

    async fn application_with(
        directory: &crate::support::TempDir,
        configure: impl FnOnce(&mut Config) + Send + 'static,
    ) -> Application {
        let url = format!("sqlite://{}?mode=rwc", directory.join("queue.sqlite").display());
        let app = Application::configure()
            .replace_env(Env::default())
            .with_config(move |config, _| {
                config.queue.default = "database".into();
                config.queue.failed = FailedJobs::Discard;
                config
                    .queue
                    .add_connection("broken", DatabaseQueue::new().table("missing_jobs"));
                config.database.default = "primary".into();
                config
                    .database
                    .connections
                    .insert("primary".into(), ConnectionConfig::new(url));
                configure(config);
            })
            .with_services(|services| {
                services.instance(Records::default());
            })
            .create();
        app.scope(async || {
            let connection = db::default_connection()?;
            let driver = connection.driver();
            for sql in std::iter::once(create_table(driver)).chain(create_batch_tables(driver)) {
                connection.query(sql).statement().await?;
            }
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();

        app
    }

    async fn work(app: &Application, options: &str) -> TestCommandResult {
        tokio::time::timeout(
            Duration::from_secs(30),
            app.command(&format!("queue:work --stop-when-empty {options}")),
        )
        .await
        .expect("the worker should stop once no job is available")
    }

    async fn invoice(app: &Application, order: u32) -> UniqueDispatched {
        app.scope(async || GenerateInvoice { order }.dispatch().await)
            .await
            .unwrap()
    }

    async fn queued(app: &Application) -> i64 {
        app.scope(async || {
            db::default_connection()?
                .query("SELECT COUNT(*) FROM jobs")
                .scalar::<i64>()
                .await
        })
        .await
        .unwrap()
        .unwrap()
    }

    async fn records(app: &Application) -> Vec<String> {
        app.resolve::<Records>().await.all()
    }

    #[tokio::test]
    async fn the_key_is_held_until_the_worker_finishes_the_job() {
        let directory = crate::support::TempDir::new("queue-unique-worker");
        let app = application(&directory).await;

        assert!(matches!(invoice(&app, 1).await, UniqueDispatched::New(_)));
        assert_eq!(invoice(&app, 1).await, UniqueDispatched::Existing);
        assert!(matches!(invoice(&app, 2).await, UniqueDispatched::New(_)));
        assert_eq!(queued(&app).await, 2);

        app.scope(async || GenerateInvoice { order: 1 }.dispatch_sync().await)
            .await
            .unwrap();
        assert_eq!(records(&app).await, ["invoiced 1"]);
        assert_eq!(
            invoice(&app, 1).await,
            UniqueDispatched::Existing,
            "`dispatch_sync` neither checks the key nor frees it"
        );

        work(&app, "").await.assert_successful();
        assert_eq!(records(&app).await, ["invoiced 1", "invoiced 1", "invoiced 2"]);
        assert!(matches!(invoice(&app, 1).await, UniqueDispatched::New(_)));
        assert_eq!(queued(&app).await, 1);
    }

    #[tokio::test]
    async fn a_job_that_deletes_itself_frees_the_key() {
        let directory = crate::support::TempDir::new("queue-unique-deletes");
        let app = application(&directory).await;
        let withdraw = || app.scope(async || Withdraw(1).dispatch().await);

        assert!(matches!(withdraw().await.unwrap(), UniqueDispatched::New(_)));
        assert_eq!(withdraw().await.unwrap(), UniqueDispatched::Existing);
        work(&app, "").await.assert_successful();
        assert_eq!(records(&app).await, ["withdrew 1"]);
        assert!(matches!(withdraw().await.unwrap(), UniqueDispatched::New(_)));
    }

    #[tokio::test]
    async fn the_key_is_kept_while_the_job_will_run_again() {
        let directory = crate::support::TempDir::new("queue-unique-retries");
        let app = application(&directory).await;
        let charge = |failures| app.scope(async move || Charge { order: 1, failures }.dispatch().await);
        let wait = || app.scope(async || Wait(1).dispatch().await);

        assert!(matches!(charge(2).await.unwrap(), UniqueDispatched::New(_)));
        work(&app, "").await.assert_error_output_contains(" retrying  ");
        assert_eq!(charge(0).await.unwrap(), UniqueDispatched::Existing);
        app.travel(10.seconds());
        work(&app, "").await.assert_error_output_contains(" failed  ");
        assert_eq!(
            records(&app).await,
            [
                "charge 1 ran as attempt 1",
                "charge 1 ran as attempt 2",
                "charge 1 failed, and another was existing",
            ]
        );
        assert!(matches!(charge(0).await.unwrap(), UniqueDispatched::New(_)));

        assert!(matches!(wait().await.unwrap(), UniqueDispatched::New(_)));
        work(&app, "").await.assert_error_output_contains(" released  ");
        assert_eq!(wait().await.unwrap(), UniqueDispatched::Existing);
        app.travel(1.minutes());
        work(&app, "").await.assert_successful();
        assert!(matches!(wait().await.unwrap(), UniqueDispatched::New(_)));
    }

    #[tokio::test]
    async fn unique_until_processing_frees_the_key_when_the_job_starts() {
        let directory = crate::support::TempDir::new("queue-unique-until-processing");
        let app = application(&directory).await;
        let sync = || app.scope(async || SyncFeed { feed: 1, again: true }.dispatch().await);

        assert!(matches!(sync().await.unwrap(), UniqueDispatched::New(_)));
        assert_eq!(sync().await.unwrap(), UniqueDispatched::Existing);

        work(&app, "").await.assert_successful();
        assert_eq!(records(&app).await, ["synced 1, and another was new", "synced 1"]);
        assert!(matches!(sync().await.unwrap(), UniqueDispatched::New(_)));
    }

    #[tokio::test]
    async fn a_transaction_checks_the_key_when_it_commits() {
        let directory = crate::support::TempDir::new("queue-unique-transactions");
        let app = application(&directory).await;

        let (dispatched, during) = app
            .scope(async || {
                db::default_connection()?
                    .transaction(async |tx| {
                        let dispatched = GenerateInvoice { order: 1 }.dispatch().await?;
                        let during = tx.query("SELECT COUNT(*) FROM jobs").scalar::<i64>().await?;
                        Ok::<_, laravel::Error>((dispatched, during))
                    })
                    .await
            })
            .await
            .unwrap();
        assert!(matches!(dispatched, UniqueDispatched::Pending(_)), "{dispatched:?}");
        assert_eq!(during, Some(0));
        assert_eq!(queued(&app).await, 1);
        assert_eq!(invoice(&app, 1).await, UniqueDispatched::Existing);

        let held = app
            .scope(async || {
                db::default_connection()?
                    .transaction(async |_| GenerateInvoice { order: 1 }.dispatch().await)
                    .await
            })
            .await
            .unwrap();
        assert!(matches!(held, UniqueDispatched::Pending(_)), "{held:?}");
        assert_eq!(
            queued(&app).await,
            1,
            "the key was held at commit, so nothing was pushed"
        );

        let rolled_back = app
            .scope(async || {
                db::default_connection()?
                    .transaction(async |_| {
                        GenerateInvoice { order: 2 }.dispatch().await?;
                        Err::<(), _>(laravel::abort_with(500, "rolled back"))
                    })
                    .await
            })
            .await;
        assert!(rolled_back.is_err());
        assert!(
            matches!(invoice(&app, 2).await, UniqueDispatched::New(_)),
            "a rollback takes no key"
        );
        assert_eq!(queued(&app).await, 2);
    }

    #[tokio::test]
    async fn a_refused_push_frees_the_key() {
        let directory = crate::support::TempDir::new("queue-unique-refused");
        let app = application(&directory).await;

        let refused = app
            .scope(async || GenerateInvoice { order: 1 }.dispatch().on_connection("broken").await)
            .await;
        assert!(refused.is_err());
        assert!(matches!(invoice(&app, 1).await, UniqueDispatched::New(_)));
        assert_eq!(queued(&app).await, 1);
    }

    #[tokio::test]
    async fn a_job_that_outlived_its_key_leaves_the_next_holders_key_alone() {
        let directory = crate::support::TempDir::new("queue-unique-expired");
        let app = application(&directory).await;

        assert!(matches!(invoice(&app, 2).await, UniqueDispatched::New(_)));
        app.travel(61.minutes());
        assert!(matches!(invoice(&app, 2).await, UniqueDispatched::New(_)));
        work(&app, "--max-jobs=1").await.assert_successful();
        assert_eq!(invoice(&app, 2).await, UniqueDispatched::Existing);
        work(&app, "").await.assert_successful();
        assert!(matches!(invoice(&app, 2).await, UniqueDispatched::New(_)));
        assert_eq!(queued(&app).await, 1);
    }

    #[tokio::test]
    async fn a_worker_that_lost_its_reservation_leaves_the_key_held() {
        let directory = crate::support::TempDir::new("queue-unique-reclaimed");
        let app = application(&directory).await;
        let reclaim = || app.scope(async || Reclaimed(1).dispatch().await);

        let first = reclaim().await.unwrap();
        assert!(matches!(first, UniqueDispatched::New(_)), "{first:?}");
        work(&app, "").await.assert_successful();
        assert_eq!(records(&app).await, ["reclaimed 1"]);
        assert_eq!(queued(&app).await, 1);
        assert_eq!(reclaim().await.unwrap(), UniqueDispatched::Existing);
    }

    #[tokio::test]
    async fn a_job_that_never_runs_holds_its_key_until_it_expires() {
        let directory = crate::support::TempDir::new("queue-unique-never-run");
        let app = application(&directory).await;
        let discard = || app.scope(async || GenerateInvoice { order: 2 }.dispatch().on_connection("discard").await);

        assert!(matches!(invoice(&app, 1).await, UniqueDispatched::New(_)));
        app.command("queue:clear").await.assert_successful();
        assert_eq!(queued(&app).await, 0);
        assert_eq!(invoice(&app, 1).await, UniqueDispatched::Existing);

        let discarded = discard().await.unwrap();
        assert!(matches!(discarded, UniqueDispatched::New(_)), "{discarded:?}");
        assert_eq!(discard().await.unwrap(), UniqueDispatched::Existing);

        app.travel(61.minutes());
        assert!(matches!(invoice(&app, 1).await, UniqueDispatched::New(_)));
        assert!(matches!(invoice(&app, 2).await, UniqueDispatched::New(_)));
    }

    #[tokio::test]
    async fn queue_retry_pushes_a_failed_job_without_taking_its_key() {
        let directory = crate::support::TempDir::new("queue-unique-retry");
        let app = application_with(&directory, |config| config.queue.failed = FailedJobs::default()).await;
        let charge = |failures| app.scope(async move || Charge { order: 1, failures }.dispatch().await);
        app.scope(async || {
            let connection = db::default_connection()?;
            connection
                .query(create_failed_table(connection.driver()))
                .statement()
                .await
        })
        .await
        .unwrap();

        let first = charge(2).await.unwrap();
        assert!(matches!(first, UniqueDispatched::New(_)), "{first:?}");
        work(&app, "").await.assert_error_output_contains(" retrying  ");
        app.travel(10.seconds());
        work(&app, "").await.assert_error_output_contains(" failed  ");

        app.command("queue:retry all").await.assert_successful();
        assert_eq!(queued(&app).await, 1);
        let next = charge(0).await.unwrap();
        assert!(matches!(next, UniqueDispatched::New(_)), "{next:?}");
        assert_eq!(queued(&app).await, 2);
    }

    #[tokio::test]
    async fn the_database_cache_store_holds_the_key_until_the_job_finishes() {
        let directory = crate::support::TempDir::new("queue-unique-database-cache");
        let app = application_with(&directory, |config| config.cache.default = "database".into()).await;
        app.scope(async || {
            db::default_connection()?
                .query(
                    "CREATE TABLE cache_locks (key TEXT PRIMARY KEY, owner TEXT NOT NULL, expiration TIMESTAMP(6) NOT \
                     NULL)",
                )
                .statement()
                .await
        })
        .await
        .unwrap();

        assert!(matches!(invoice(&app, 1).await, UniqueDispatched::New(_)));
        assert_eq!(invoice(&app, 1).await, UniqueDispatched::Existing);
        work(&app, "").await.assert_successful();
        assert_eq!(records(&app).await, ["invoiced 1"]);
        assert!(matches!(invoice(&app, 1).await, UniqueDispatched::New(_)));
    }

    #[tokio::test]
    async fn a_chain_stops_at_a_held_key() {
        let directory = crate::support::TempDir::new("queue-unique-chains");
        let app = application(&directory).await;

        app.scope(async || {
            GenerateInvoice { order: 1 }.dispatch().delay(30.minutes()).await?;
            queue::chain(GenerateInvoice { order: 1 })
                .then(Note("after a held first job".into()))
                .await?;
            queue::chain(Note("first link".into()))
                .then(GenerateInvoice { order: 1 })
                .then(Note("after a held link".into()))
                .await?;
            queue::chain(GenerateInvoice { order: 2 })
                .then(GenerateInvoice { order: 2 })
                .then(Note("after its own key".into()))
                .await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
        assert_eq!(queued(&app).await, 3);
        work(&app, "").await.assert_successful();
        assert_eq!(records(&app).await, ["first link", "invoiced 2"]);
        assert_eq!(queued(&app).await, 1);
        assert!(matches!(invoice(&app, 2).await, UniqueDispatched::New(_)));
    }

    #[tokio::test]
    async fn jobs_in_a_batch_take_no_key() {
        let directory = crate::support::TempDir::new("queue-unique-batches");
        let app = application(&directory).await;

        assert!(matches!(invoice(&app, 2).await, UniqueDispatched::New(_)));
        app.scope(async || queue::batch([GenerateInvoice { order: 2 }, GenerateInvoice { order: 3 }]).await)
            .await
            .unwrap();
        assert!(matches!(invoice(&app, 3).await, UniqueDispatched::New(_)));
        work(&app, "").await.assert_successful();
        let mut invoiced = records(&app).await;
        invoiced.sort();
        assert_eq!(invoiced, ["invoiced 2", "invoiced 2", "invoiced 3", "invoiced 3"]);
    }
}
