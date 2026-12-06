use std::time::Duration;

use laravel::Application;
use laravel::cache;
use laravel::config::Env;
use laravel::container::Inject;
use laravel::queue::{IntoMiddleware, Queueable, WithoutOverlapping, job};
use laravel::testing::RunsJobs;
use laravel::time::ToSpan;
use serde::{Deserialize, Serialize};

use crate::queue::Records;

#[derive(Debug, thiserror::Error)]
#[error("the report broke")]
struct Broke;

#[derive(Clone, Copy, Serialize, Deserialize)]
enum Busy {
    Release,
    ReleaseAfter,
    DontRelease,
    Shared,
}

#[derive(Queueable)]
struct BuildReport {
    user_id: i64,
    busy: Busy,
    outcome: String,
}

impl BuildReport {
    fn new(user_id: i64, busy: Busy) -> Self {
        Self {
            user_id,
            busy,
            outcome: "ok".into(),
        }
    }
}

#[job(tries = 3)]
impl BuildReport {
    fn middleware(&self) -> impl IntoMiddleware {
        let middleware = WithoutOverlapping::new(self.user_id);
        match self.busy {
            Busy::Release => middleware,
            Busy::ReleaseAfter => middleware.release_after(30.seconds()),
            Busy::DontRelease => middleware.dont_release(),
            Busy::Shared => middleware.shared(),
        }
    }

    async fn handle(self, records: Inject<Records>) -> laravel::Result<()> {
        records.push(format!("built report {}", self.user_id));
        match self.outcome.as_str() {
            "error" => Err(Broke.into()),
            "panic" => panic!("the report panicked"),
            _ => Ok(()),
        }
    }
}

fn application() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.queue.default = "discard".into();
        })
        .with_services(|services| {
            services.instance(Records::default());
        })
        .create()
}

async fn take(app: &Application) -> Vec<String> {
    let records = app.resolve::<Records>().await;
    let all = records.all();
    records.clear();

    all
}

/// Whether the lock is free, by taking it and releasing it again.
async fn is_free(app: &Application, name: &str) -> bool {
    app.scope(async || {
        let lock = cache::lock(name, 1.minutes())?;
        let free = lock.acquire().await?;
        if free {
            lock.release().await?;
        }

        Ok::<_, laravel::Error>(free)
    })
    .await
    .unwrap()
}

/// Takes the lock for another worker's attempt, and returns its owner token.
async fn hold(app: &Application, name: &str) -> String {
    app.scope(async || {
        let lock = cache::lock(name, 1.minutes())?;
        assert!(lock.acquire().await?, "`{name}` is free");

        Ok::<_, laravel::Error>(lock.owner().to_owned())
    })
    .await
    .unwrap()
}

async fn free(app: &Application, name: &str, owner: &str) {
    app.scope(async || cache::restore_lock(name, owner)?.release().await)
        .await
        .unwrap();
}

fn lock_name(user_id: i64) -> String {
    WithoutOverlapping::new(user_id).lock_name(std::any::type_name::<BuildReport>())
}

#[test]
fn the_lock_is_named_after_the_job_and_the_key() {
    let middleware = WithoutOverlapping::new(7);
    assert_eq!(
        middleware.lock_name("app::jobs::BuildReport"),
        "laravel-queue-overlap:app::jobs::BuildReport:7"
    );
    assert_eq!(
        middleware.clone().shared().lock_name("app::jobs::BuildReport"),
        "laravel-queue-overlap:7"
    );
    assert_eq!(
        middleware.with_prefix("reports:").lock_name("BuildReport"),
        "reports:BuildReport:7"
    );
}

#[tokio::test]
async fn a_free_lock_runs_the_job_and_is_released_afterward() {
    let app = application();

    app.job(BuildReport::new(1, Busy::Release)).await.assert_succeeded();
    assert_eq!(take(&app).await, ["built report 1"]);
    assert!(is_free(&app, &lock_name(1)).await);
}

#[tokio::test]
async fn a_taken_lock_releases_the_job_without_running_it() {
    let app = application();
    let owner = hold(&app, &lock_name(1)).await;

    app.job(BuildReport::new(1, Busy::Release))
        .await
        .assert_released_after(Duration::ZERO);
    app.job(BuildReport::new(1, Busy::ReleaseAfter))
        .await
        .assert_released_after(30.seconds());
    assert_eq!(take(&app).await, Vec::<String>::new());

    app.job(BuildReport::new(2, Busy::Release)).await.assert_succeeded();
    assert_eq!(take(&app).await, ["built report 2"], "another key has its own lock");
    assert!(
        !is_free(&app, &lock_name(1)).await,
        "the attempt left the other worker's lock alone"
    );

    free(&app, &lock_name(1), &owner).await;
    app.job(BuildReport::new(1, Busy::Release)).await.assert_succeeded();
    assert_eq!(take(&app).await, ["built report 1"]);
}

#[tokio::test]
async fn dont_release_ends_the_attempt_without_running_the_job() {
    let app = application();
    hold(&app, &lock_name(1)).await;

    app.job(BuildReport::new(1, Busy::DontRelease)).await.assert_succeeded();
    assert_eq!(take(&app).await, Vec::<String>::new());
}

#[tokio::test]
async fn shared_locks_leave_out_the_jobs_name() {
    let app = application();
    hold(&app, "laravel-queue-overlap:1").await;

    app.job(BuildReport::new(1, Busy::Shared))
        .await
        .assert_released_after(Duration::ZERO);
    app.job(BuildReport::new(1, Busy::Release)).await.assert_succeeded();
    assert_eq!(take(&app).await, ["built report 1"]);
}

#[tokio::test]
async fn the_lock_is_released_when_the_job_fails_or_panics() {
    let app = application();

    let mut failing = BuildReport::new(1, Busy::Release);
    failing.outcome = "error".into();
    app.job(failing).await.assert_failed_with::<Broke>();
    assert!(is_free(&app, &lock_name(1)).await, "after an error");

    let mut panicking = BuildReport::new(1, Busy::Release);
    panicking.outcome = "panic".into();
    app.job(panicking).await.assert_failed();
    assert!(is_free(&app, &lock_name(1)).await, "after a panic");
}
