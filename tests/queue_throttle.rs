use std::sync::{Arc, Mutex};
use std::time::Duration;

use laravel::Application;
use laravel::cache::{MemoryStore, Store};
use laravel::config::Env;
use laravel::config::cache::StoreConfig;
use laravel::container::Inject;
use laravel::queue::{IntoMiddleware, Queueable, ThrottlesExceptions, job};
use laravel::testing::RunsJobs;
use laravel::time::ToSpan;
use serde::{Deserialize, Serialize};

use crate::queue::Records;
use crate::queue_middleware::record;

#[derive(Debug, thiserror::Error)]
#[error("the mail service is down")]
struct Down;

#[derive(Debug, thiserror::Error)]
#[error("the address is invalid")]
struct Invalid;

#[derive(Debug, thiserror::Error)]
#[error("the mailbox is gone")]
struct Gone;

#[derive(Debug, thiserror::Error)]
#[error("the cache is unavailable")]
struct Unavailable;

#[derive(Clone, Serialize, Deserialize)]
enum Throttle {
    /// Two errors every ten minutes.
    Twice,
    /// One error every ten minutes, so a counted error throttles the next attempt.
    Once,
    Backoff,
    WhenDown,
    Sorted,
    Report,
    ReportWhenDown,
    By(String),
    ByJob,
    Prefix(String),
}

impl Throttle {
    fn middleware(&self) -> ThrottlesExceptions {
        let once = ThrottlesExceptions::new(1, 10.minutes());
        match self {
            Self::Twice => ThrottlesExceptions::new(2, 10.minutes()),
            Self::Once => once,
            Self::Backoff => ThrottlesExceptions::new(2, 10.minutes()).backoff(5.minutes()),
            Self::WhenDown => once.when(|error| error.is::<Down>()),
            Self::Sorted => once
                .delete_when(|error| error.is::<Invalid>())
                .fail_when(|error| error.is::<Invalid>() || error.is::<Gone>()),
            Self::Report => ThrottlesExceptions::new(5, 10.minutes())
                .report()
                .delete_when(|error| error.is::<Invalid>())
                .fail_when(|error| error.is::<Gone>()),
            Self::ReportWhenDown => ThrottlesExceptions::new(5, 10.minutes()).report_when(|error| error.is::<Down>()),
            Self::By(key) => once.by(key),
            Self::ByJob => once.by_job(),
            Self::Prefix(prefix) => once.with_prefix(prefix.as_str()),
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
enum Ends {
    Sent,
    Down,
    Invalid,
    Gone,
    Panics,
}

impl Ends {
    fn result(self) -> laravel::Result<()> {
        match self {
            Self::Sent => Ok(()),
            Self::Down => Err(Down.into()),
            Self::Invalid => Err(Invalid.into()),
            Self::Gone => Err(Gone.into()),
            Self::Panics => panic!("the mailer panicked"),
        }
    }
}

#[derive(Queueable)]
struct SendMail(Throttle, Ends);

#[job(name = "send-mail", tries = 5)]
impl SendMail {
    fn middleware(&self) -> impl IntoMiddleware {
        (record("outer"), self.0.middleware())
    }

    async fn handle(self, records: Inject<Records>) -> laravel::Result<()> {
        records.push("mail handled");
        self.1.result()
    }
}

#[derive(Queueable)]
struct SyncInventory(Throttle, Ends);

#[job(name = "sync-inventory", tries = 5)]
impl SyncInventory {
    fn middleware(&self) -> impl IntoMiddleware {
        self.0.middleware()
    }

    async fn handle(self, records: Inject<Records>) -> laravel::Result<()> {
        records.push("inventory handled");
        self.1.result()
    }
}

#[derive(Clone, Default)]
struct Reported(Arc<Mutex<Vec<String>>>);

impl Reported {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

/// A store that can be switched to fail its reads or its writes.
#[derive(Clone, Default)]
struct Switched {
    store: Arc<MemoryStore>,
    failing: Arc<Mutex<Option<Access>>>,
}

/// What a [`Switched`] store can be told to fail.
#[derive(Clone, Copy, PartialEq)]
enum Access {
    Reads,
    Writes,
}

impl Switched {
    fn fail(&self, access: Access) {
        *self.failing.lock().unwrap() = Some(access);
    }

    fn check(&self, access: Access) -> laravel::Result<()> {
        if *self.failing.lock().unwrap() == Some(access) {
            return Err(Unavailable.into());
        }

        Ok(())
    }
}

impl Store for Switched {
    async fn get(&self, key: &str) -> laravel::Result<Option<String>> {
        self.check(Access::Reads)?;
        self.store.get(key).await
    }
    async fn put(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<()> {
        self.check(Access::Writes)?;
        self.store.put(key, value, ttl).await
    }
    async fn add(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<bool> {
        self.check(Access::Writes)?;
        self.store.add(key, value, ttl).await
    }
    async fn increment(&self, key: &str, by: i64) -> laravel::Result<Option<i64>> {
        self.check(Access::Writes)?;
        self.store.increment(key, by).await
    }
    async fn forget(&self, key: &str) -> laravel::Result<bool> {
        self.check(Access::Writes)?;
        self.store.forget(key).await
    }
    async fn flush(&self) -> laravel::Result<()> {
        self.check(Access::Writes)?;
        self.store.flush().await
    }
    async fn compare_and_swap(
        &self,
        key: &str,
        current: Option<&str>,
        new: String,
        ttl: Duration,
    ) -> laravel::Result<bool> {
        self.check(Access::Writes)?;
        self.store.compare_and_swap(key, current, new, ttl).await
    }
}

fn application() -> (Application, Reported) {
    let (app, reported, _) = application_with_store();

    (app, reported)
}

fn application_with_store() -> (Application, Reported, Switched) {
    let reported = Reported::default();
    let store = Switched::default();
    let app = Application::configure()
        .replace_env(Env::from_iter([("CACHE_STORE", "switched")]))
        .with_config(|config, _| {
            config.queue.default = "discard".into();
            config.cache.add_store("switched", StoreConfig::custom("switched"));
        })
        .with_services({
            let store = store.clone();
            move |services| {
                services.instance(Records::default());
                services.cache().extend("switched", move |_app, _definition| {
                    let store = store.clone();
                    async move { Ok(store) }
                });
            }
        })
        .with_errors({
            let reported = reported.clone();
            move |errors, _| {
                errors.report_all(move |error| reported.0.lock().unwrap().push(error.to_string()));
            }
        })
        .create();
    app.freeze_time();

    (app, reported, store)
}

/// What the attempts since the last call recorded.
async fn take(app: &Application) -> Vec<String> {
    let records = app.resolve::<Records>().await;
    let all = records.all();
    records.clear();

    all
}

const HANDLED: [&str; 3] = ["outer before", "mail handled", "outer after"];
const THROTTLED: [&str; 2] = ["outer before", "outer after"];

#[tokio::test]
async fn an_error_releases_the_attempt_after_the_backoff() {
    let (app, _) = application();

    app.job(SendMail(Throttle::Twice, Ends::Down))
        .await
        .assert_released_after(0.seconds());
    assert_eq!(take(&app).await, HANDLED);
    app.job(SendMail(Throttle::Twice, Ends::Panics))
        .await
        .assert_released_after(0.seconds());

    let (app, _) = application();
    app.job(SendMail(Throttle::Backoff, Ends::Down))
        .await
        .assert_released_after(5.minutes());
}

#[tokio::test]
async fn attempts_past_the_limit_are_released_without_running_the_job() {
    let (app, _) = application();
    for _ in 0..2 {
        app.job(SendMail(Throttle::Twice, Ends::Down))
            .await
            .assert_released_after(0.seconds());
    }
    take(&app).await;

    app.job(SendMail(Throttle::Twice, Ends::Sent))
        .await
        .assert_released_after(303.seconds());
    assert_eq!(take(&app).await, THROTTLED, "`handle` didn't run");

    let (app, _) = application();
    for _ in 0..2 {
        app.job(SendMail(Throttle::Twice, Ends::Down)).await.assert_released();
    }
    app.travel(500.milliseconds());
    app.job(SendMail(Throttle::Twice, Ends::Sent))
        .await
        .assert_released_after(303.seconds());
}

#[tokio::test]
async fn an_attempt_that_succeeds_clears_the_count() {
    let (app, _) = application();

    app.job(SendMail(Throttle::Twice, Ends::Down)).await.assert_released();
    app.job(SendMail(Throttle::Twice, Ends::Sent)).await.assert_succeeded();
    app.job(SendMail(Throttle::Twice, Ends::Down)).await.assert_released();
    take(&app).await;

    app.job(SendMail(Throttle::Twice, Ends::Sent)).await.assert_succeeded();
    assert_eq!(take(&app).await, HANDLED);
}

#[tokio::test]
async fn when_decides_which_errors_are_throttled() {
    let (app, _) = application();

    app.job(SendMail(Throttle::WhenDown, Ends::Invalid))
        .await
        .assert_failed_with::<Invalid>();
    assert_eq!(
        take(&app).await,
        ["outer before", "mail handled", "outer after: the address is invalid"],
        "the error passes through"
    );
    app.job(SendMail(Throttle::WhenDown, Ends::Sent))
        .await
        .assert_succeeded();
    assert_eq!(take(&app).await, HANDLED, "the error wasn't counted");

    app.job(SendMail(Throttle::WhenDown, Ends::Down))
        .await
        .assert_released_after(0.seconds());
    take(&app).await;
    app.job(SendMail(Throttle::WhenDown, Ends::Sent))
        .await
        .assert_released();
    assert_eq!(take(&app).await, THROTTLED, "that one was");
}

#[tokio::test]
async fn matching_errors_delete_or_fail_the_job_without_counting() {
    let (app, _) = application();

    app.job(SendMail(Throttle::Sorted, Ends::Invalid))
        .await
        .assert_deleted();
    take(&app).await;
    app.job(SendMail(Throttle::Sorted, Ends::Gone))
        .await
        .assert_failed_with::<Gone>();
    assert_eq!(
        take(&app).await,
        HANDLED,
        "the middleware failed the job through the attempt, which isn't retried, and returned `Ok`"
    );

    app.job(SendMail(Throttle::Sorted, Ends::Sent)).await.assert_succeeded();
    assert_eq!(take(&app).await, HANDLED, "neither error was counted");
}

#[tokio::test]
async fn throttled_errors_are_reported_when_asked() {
    let (app, reported) = application();

    app.job(SendMail(Throttle::Twice, Ends::Down)).await.assert_released();
    assert!(reported.take().is_empty());

    app.job(SendMail(Throttle::Report, Ends::Down)).await.assert_released();
    assert_eq!(reported.take(), ["the mail service is down"]);
    app.job(SendMail(Throttle::Report, Ends::Invalid))
        .await
        .assert_deleted();
    assert_eq!(reported.take(), ["the address is invalid"]);
    app.job(SendMail(Throttle::Report, Ends::Gone))
        .await
        .assert_failed_with::<Gone>();
    assert!(
        reported.take().is_empty(),
        "the worker reports a job that fails for good"
    );

    let (app, reported) = application();
    app.job(SendMail(Throttle::ReportWhenDown, Ends::Invalid))
        .await
        .assert_released();
    assert!(reported.take().is_empty());
    app.job(SendMail(Throttle::ReportWhenDown, Ends::Down))
        .await
        .assert_released();
    assert_eq!(reported.take(), ["the mail service is down"]);
}

#[tokio::test]
async fn the_count_is_kept_per_job_name_by_default() {
    let (app, _) = application();

    app.job(SendMail(Throttle::Once, Ends::Down)).await.assert_released();
    app.job(SendMail(Throttle::Once, Ends::Sent)).await.assert_released();
    app.job(SyncInventory(Throttle::Once, Ends::Sent))
        .await
        .assert_succeeded();
}

#[tokio::test]
async fn jobs_that_give_the_same_key_share_a_count() {
    let (app, _) = application();
    let billing = || Throttle::By("billing".into());

    app.job(SendMail(billing(), Ends::Down)).await.assert_released();
    app.job(SyncInventory(billing(), Ends::Sent)).await.assert_released();
    app.job(SyncInventory(Throttle::By("shipping".into()), Ends::Sent))
        .await
        .assert_succeeded();
}

#[tokio::test]
async fn a_key_named_after_a_job_doesnt_share_that_jobs_count() {
    let (app, _) = application();

    app.job(SendMail(Throttle::By("sync-inventory".into()), Ends::Down))
        .await
        .assert_released();
    app.job(SyncInventory(Throttle::Once, Ends::Sent))
        .await
        .assert_succeeded();
}

#[tokio::test]
async fn each_queued_job_has_its_own_count_with_by_job() {
    let (app, _) = application();

    app.job(SendMail(Throttle::ByJob, Ends::Down)).await.assert_released();
    app.job(SendMail(Throttle::ByJob, Ends::Sent)).await.assert_succeeded();
}

#[tokio::test]
async fn two_prefixes_dont_share_a_count() {
    let (app, _) = application();
    let prefix = |prefix: &str| Throttle::Prefix(prefix.into());

    app.job(SendMail(prefix("tenant-1:"), Ends::Down))
        .await
        .assert_released();
    app.job(SendMail(prefix("tenant-2:"), Ends::Sent))
        .await
        .assert_succeeded();
    app.job(SendMail(prefix("tenant-1:"), Ends::Sent))
        .await
        .assert_released();
}

#[tokio::test]
async fn a_failing_cache_store_never_hides_how_the_job_ended() {
    let (app, reported, store) = application_with_store();

    store.fail(Access::Reads);
    app.job(SendMail(Throttle::Twice, Ends::Sent))
        .await
        .assert_failed_with::<Unavailable>();
    assert_eq!(
        take(&app).await,
        ["outer before", "outer after: the cache is unavailable"],
        "`handle` didn't run"
    );
    assert!(reported.take().is_empty());

    store.fail(Access::Writes);
    app.job(SendMail(Throttle::Twice, Ends::Sent)).await.assert_succeeded();
    assert_eq!(take(&app).await, HANDLED);
    assert_eq!(reported.take(), ["the cache is unavailable"]);

    app.job(SendMail(Throttle::Twice, Ends::Down))
        .await
        .assert_failed_with::<Down>();
    assert_eq!(
        take(&app).await,
        ["outer before", "mail handled", "outer after: the mail service is down"]
    );
    assert_eq!(reported.take(), ["the cache is unavailable"]);

    app.job(SendMail(Throttle::Report, Ends::Down))
        .await
        .assert_failed_with::<Down>();
    assert_eq!(
        reported.take(),
        ["the cache is unavailable"],
        "the job's error is left for the worker to report"
    );
}
