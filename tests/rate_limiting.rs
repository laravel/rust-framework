//! The rate limiter, named limiters and the `Throttle` middleware.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use laravel::Application;
use laravel::cache::{self, CacheManager, MemoryStore, Store};
use laravel::config::cache::StoreConfig;
use laravel::config::{Config, Env};
use laravel::container::Inject;
use laravel::container::Registrar;
use laravel::foundation::{ApplicationBuilder, ServiceProvider, StartupError};
use laravel::http::StatusCode;
use laravel::http::middleware::Throttle;
use laravel::queue::{IntoMiddleware, RateLimited, job};
use laravel::rate_limiter::{self, Limit, RateLimiter};
use laravel::routing::Router;
use laravel::testing::{MakesHttpRequests, RunsJobs, TestResponse};
use serde::{Deserialize, Serialize};

use crate::queue::Records;

const SECOND: Duration = Duration::from_secs(1);
const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(60 * 60);

const FIRST_CLIENT: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 1));
const SECOND_CLIENT: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 2));

/// The rate limiter's contract for a store. Stores whose expiry follows the application's clock
/// travel past the window. Others wait for a short window to pass.
pub(crate) async fn limiter_contract(
    app: &Application,
    limiter: &RateLimiter,
    follows_clock: bool,
) -> laravel::Result<()> {
    let key = unique("sign-in");

    assert_eq!(limiter.attempts(&key).await?, 0);
    assert_eq!(limiter.available_in(&key).await?, Duration::ZERO);
    assert!(!limiter.too_many_attempts(&key, 1).await?);

    assert_eq!(limiter.hit(&key, MINUTE).await?, 1);
    assert_eq!(limiter.hit(&key, HOUR).await?, 2, "the first hit sets the window");
    assert_eq!(limiter.attempts(&key).await?, 2);
    assert!(limiter.too_many_attempts(&key, 2).await?);
    assert!(!limiter.too_many_attempts(&key, 3).await?);
    assert_eq!(limiter.remaining(&key, 5).await?, 3);
    assert_eq!(limiter.remaining(&key, 1).await?, 0);
    let available_in = limiter.available_in(&key).await?;
    assert!(
        (MINUTE - 2 * SECOND..=MINUTE + SECOND).contains(&available_in),
        "{available_in:?}"
    );

    limiter.clear(&key).await?;
    assert_eq!(limiter.attempts(&key).await?, 0);
    assert_eq!(limiter.hit(&key, MINUTE).await?, 1, "a cleared key starts a new window");

    let batch = unique("batch");
    assert_eq!(limiter.increment(&batch, MINUTE, 5).await?, 5);
    assert_eq!(limiter.increment(&batch, MINUTE, 2).await?, 7);
    assert_eq!(limiter.decrement(&batch, MINUTE, 3).await?, 4);
    assert_eq!(limiter.attempts(&batch).await?, 4);
    assert!(limiter.available_in(&batch).await? > MINUTE - 2 * SECOND);
    limiter.reset_attempts(&batch).await?;
    assert_eq!(limiter.attempts(&batch).await?, 0);

    let reminder = unique("reminder");
    let mut sent = Vec::new();
    for _ in 0..3 {
        sent.push(limiter.attempt(&reminder, 2, MINUTE, || async { "sent" }).await?);
    }
    assert_eq!(sent, [Some("sent"), Some("sent"), None]);

    let window = unique("window");
    if follows_clock {
        app.freeze_time();
        limiter.hit(&window, MINUTE).await?;
        limiter.hit(&window, MINUTE).await?;
        app.travel(30 * SECOND);
        assert_eq!(limiter.attempts(&window).await?, 2);
        let available_in = limiter.available_in(&window).await?;
        assert!((29 * SECOND..=31 * SECOND).contains(&available_in), "{available_in:?}");
        app.travel(31 * SECOND);
    } else {
        limiter.hit(&window, Duration::from_millis(300)).await?;
        limiter.hit(&window, Duration::from_millis(300)).await?;
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    assert_eq!(limiter.attempts(&window).await?, 0, "the window has passed");
    assert_eq!(limiter.available_in(&window).await?, Duration::ZERO);
    assert_eq!(limiter.hit(&window, MINUTE).await?, 1, "the count starts over");
    app.travel_back();

    Ok(())
}

/// Concurrent hits are each counted once: every hit sees a different count.
pub(crate) async fn concurrency_contract(limiter: &RateLimiter) -> laravel::Result<()> {
    let key = unique("concurrent");
    let tasks: Vec<_> = (0..40)
        .map(|_| {
            let (limiter, key) = (limiter.clone(), key.clone());
            laravel::task::spawn(async move { limiter.hit(&key, MINUTE).await })
        })
        .collect();

    let mut counts = BTreeSet::new();
    for task in tasks {
        counts.insert(task.await.expect("the task doesn't panic")?);
    }

    assert_eq!(counts, (1..=40).collect::<BTreeSet<u64>>());
    assert_eq!(limiter.attempts(&key).await?, 40);
    Ok(())
}

fn unique(name: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);

    format!("rate-limiting:{name}:{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// A store with only the required methods, so it counts hits with the trait's defaults.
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

fn configure() -> ApplicationBuilder {
    Application::configure().replace_env(Env::default())
}

fn routes(routes: impl FnOnce(&mut Router) + 'static) -> ApplicationBuilder {
    configure().with_routing(|routing, _| {
        routing.routes(routes);
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_memory_store_counts_hits_in_windows() -> laravel::Result<()> {
    let app = configure().create();

    app.scope(async {
        let limiter = rate_limiter::store("memory")?;
        limiter_contract(&app, &limiter, true).await?;
        concurrency_contract(&limiter).await
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stores_without_their_own_hits_count_with_the_defaults() -> laravel::Result<()> {
    let app = configure()
        .booted(|app| async move {
            app.resolve::<CacheManager>()
                .await?
                .add_store("plain", PlainStore::default());
            Ok(())
        })
        .create();
    app.boot().await?;

    app.scope(async {
        let limiter = rate_limiter::store("plain")?;
        limiter_contract(&app, &limiter, true).await?;
        concurrency_contract(&limiter).await
    })
    .await
}

#[tokio::test]
async fn the_discard_store_never_limits() -> laravel::Result<()> {
    let app = configure().create();

    app.scope(async {
        let limiter = rate_limiter::store("discard")?;
        assert_eq!(limiter.hit("key", MINUTE).await?, 1);
        assert_eq!(limiter.hit("key", MINUTE).await?, 1);
        assert_eq!(limiter.attempts("key").await?, 0);
        assert!(!limiter.too_many_attempts("key", 1).await?);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn helpers_count_in_the_default_store_or_the_limiter_store() -> laravel::Result<()> {
    let app = configure().create();
    app.scope(async {
        assert_eq!(rate_limiter::hit("downloads", MINUTE).await?, 1);
        assert_eq!(rate_limiter::attempts("downloads").await?, 1);
        assert_eq!(cache::get::<i64>("downloads").await?, Some(1));
        assert_eq!(rate_limiter::remaining("downloads", 3).await?, 2);
        assert!(rate_limiter::too_many_attempts("downloads", 1).await?);
        assert!(rate_limiter::available_in("downloads").await? > Duration::ZERO);
        assert_eq!(rate_limiter::attempt("downloads", 1, MINUTE, || async {}).await?, None);
        rate_limiter::clear("downloads").await?;
        assert_eq!(rate_limiter::attempts("downloads").await?, 0);
        Ok::<_, laravel::Error>(())
    })
    .await?;

    let app = Application::configure()
        .replace_env(Env::from_iter([("CACHE_LIMITER", "limits")]))
        .with_config(|config, _| {
            config.cache.add_store("limits", StoreConfig::Memory);
        })
        .create();
    app.scope(async {
        rate_limiter::hit("downloads", MINUTE).await?;
        assert_eq!(cache::store("limits")?.get::<i64>("downloads").await?, Some(1));
        assert_eq!(cache::get::<i64>("downloads").await?, None);
        Ok(())
    })
    .await
}

fn assert_limited(response: &TestResponse, limit: &str, retry_after: &str) {
    response
        .assert_status(StatusCode::TOO_MANY_REQUESTS)
        .assert_header("x-ratelimit-limit", limit)
        .assert_header("x-ratelimit-remaining", "0")
        .assert_header("retry-after", retry_after);
}

#[tokio::test]
async fn inline_throttles_count_each_client_and_report_their_limit() {
    let app = routes(|route| {
        route.get("/", || async { "Hello" }).middleware(Throttle::per_minute(2));
    })
    .create();
    app.freeze_time();
    let now = app.scope(async { laravel::now().timestamp().as_second() }).await;

    app.get("/")
        .with_ip(FIRST_CLIENT)
        .await
        .assert_ok()
        .assert_header("x-ratelimit-limit", "2")
        .assert_header("x-ratelimit-remaining", "1")
        .assert_header_missing("retry-after");
    app.get("/")
        .with_ip(FIRST_CLIENT)
        .await
        .assert_ok()
        .assert_header("x-ratelimit-remaining", "0");

    let limited = app.get("/").with_ip(FIRST_CLIENT).await;
    assert_limited(&limited, "2", "60");
    limited
        .assert_header("x-ratelimit-reset", &(now + 60).to_string())
        .assert_dont_see("Hello");

    app.get("/")
        .with_ip(SECOND_CLIENT)
        .await
        .assert_ok()
        .assert_header("x-ratelimit-remaining", "1");

    app.travel(30 * SECOND);
    assert_limited(&app.get("/").with_ip(FIRST_CLIENT).await, "2", "30");

    app.travel(30 * SECOND);
    app.get("/")
        .with_ip(FIRST_CLIENT)
        .await
        .assert_ok()
        .assert_header("x-ratelimit-remaining", "1");
}

#[tokio::test]
async fn api_routes_get_json_and_nested_throttles_report_the_tightest_limit() {
    let app = configure()
        .with_routing(|routing, _| {
            routing.api(|route| {
                route.middleware(Throttle::per_minute(5)).group(|route| {
                    route
                        .get("/podcasts", || async { "Podcasts" })
                        .middleware(Throttle::new(2, MINUTE));
                });
            });
        })
        .create();

    app.get("/api/podcasts")
        .await
        .assert_ok()
        .assert_header("x-ratelimit-limit", "2")
        .assert_header("x-ratelimit-remaining", "1");
    app.get("/api/podcasts").await.assert_ok();

    let limited = app.get("/api/podcasts").await;
    assert_limited(&limited, "2", "60");
    assert_eq!(limited.json()["message"], "Too Many Attempts.");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_requests_get_exactly_the_limit() {
    let app = routes(|route| {
        route.get("/", || async { "Hello" }).middleware(Throttle::per_minute(3));
    })
    .create();

    let requests = (0..12).map(|_| {
        let app = app.clone();
        tokio::spawn(async move { app.get("/").await.status() })
    });
    let mut statuses = Vec::new();
    for request in requests {
        statuses.push(request.await.unwrap());
    }

    assert_eq!(statuses.iter().filter(|status| status.is_success()).count(), 3);
    assert_eq!(
        statuses
            .iter()
            .filter(|status| **status == StatusCode::TOO_MANY_REQUESTS)
            .count(),
        9
    );
}

#[tokio::test]
async fn named_limiters_check_every_limit_they_return() {
    let app = routes(|route| {
        route
            .post("/uploads", || async { "Uploaded" })
            .middleware(Throttle::using("uploads"));
    })
    .with_rate_limiters(|limiters, _| {
        limiters.define("uploads", |_request| {
            [Limit::per_minute(2), Limit::per_day(3).by("everyone")]
        });
    })
    .create();

    app.post("/uploads")
        .with_ip(FIRST_CLIENT)
        .await
        .assert_ok()
        .assert_header("x-ratelimit-limit", "2")
        .assert_header("x-ratelimit-remaining", "1");
    app.post("/uploads").with_ip(FIRST_CLIENT).await.assert_ok();
    assert_limited(&app.post("/uploads").with_ip(FIRST_CLIENT).await, "2", "60");

    // The turned-away request counted against the shared daily limit too...
    assert_limited(&app.post("/uploads").with_ip(SECOND_CLIENT).await, "3", "86400");
}

#[tokio::test]
async fn named_limits_can_be_lifted_and_answer_with_their_own_response() {
    let app = routes(|route| {
        route
            .get("/feed", || async { "Feed" })
            .middleware(Throttle::using("feed"));
    })
    .with_rate_limiters(|limiters, _| {
        limiters.define("feed", |request| match request.header("x-internal") {
            Some(_) => Limit::none(),
            None => Limit::per_minute(1).response(|request, headers| {
                let seconds = headers["retry-after"].to_str().unwrap_or_default();
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    format!("{} must wait {seconds} seconds", request.path()),
                )
            }),
        });
    })
    .create();

    app.get("/feed").await.assert_ok();
    let limited = app.get("/feed").await;
    assert_limited(&limited, "1", "60");
    limited.assert_see("/feed must wait 60 seconds");

    for _ in 0..3 {
        app.get("/feed")
            .header("x-internal", "yes")
            .await
            .assert_ok()
            .assert_header_missing("x-ratelimit-limit");
    }
}

struct PackageLimiters;

impl ServiceProvider for PackageLimiters {
    fn register(&self, app: &mut Registrar) {
        app.rate_limiters()
            .define("api", |_request| Limit::per_minute(1))
            .define("webhooks", |_request| Limit::per_minute(1));
    }
}

#[tokio::test]
async fn application_limiters_replace_a_providers() {
    let app = routes(|route| {
        route.get("/api", || async { "API" }).middleware(Throttle::using("api"));
        route
            .get("/webhooks", || async { "Webhooks" })
            .middleware(Throttle::using("webhooks"));
    })
    .with_providers(|providers| {
        providers.add(PackageLimiters);
    })
    .with_rate_limiters(|limiters, config: &Config| {
        assert!(config.cache.limiter.is_none());
        limiters.define("api", |_request| Limit::per_minute(2));
    })
    .create();

    app.get("/api")
        .await
        .assert_ok()
        .assert_header("x-ratelimit-limit", "2");
    app.get("/api").await.assert_ok();
    app.get("/api").await.assert_status(StatusCode::TOO_MANY_REQUESTS);

    app.get("/webhooks")
        .await
        .assert_ok()
        .assert_header("x-ratelimit-limit", "1");
    app.get("/webhooks").await.assert_status(StatusCode::TOO_MANY_REQUESTS);
}

#[test]
fn undefined_named_limiters_stop_the_application_from_starting() {
    let error = routes(|route| {
        route
            .get("/feed", || async { "Feed" })
            .middleware(Throttle::using("feed"));
    })
    .with_middleware(|middleware, _| {
        middleware.api(|api| {
            api.append(Throttle::using("api"));
        });
    })
    .try_create()
    .unwrap_err();

    let StartupError::Routes(problems) = error else {
        panic!("{error}");
    };
    assert_eq!(
        problems,
        [
            "Rate limiter [api] is used by `Throttle::using` but isn't defined",
            "Rate limiter [feed] is used by `Throttle::using` but isn't defined",
        ]
    );
}

#[tokio::test]
async fn an_undefined_limiter_store_stops_the_application_from_booting() {
    let app = Application::configure()
        .replace_env(Env::from_iter([("CACHE_LIMITER", "limits")]))
        .create();

    let error = app.boot().await.unwrap_err();
    assert!(
        format!("{error:#}").contains("Rate limiter cache store [limits] is not defined."),
        "{error:#}"
    );
}

#[tokio::test]
async fn limits_counted_after_the_response_count_only_the_responses_they_choose() {
    let app = routes(|route| {
        route
            .post("/login", |request: laravel::http::Request| async move {
                match request.header("x-password") {
                    Some("secret") => StatusCode::OK,
                    _ => StatusCode::UNAUTHORIZED,
                }
            })
            .middleware(Throttle::using("login"));
    })
    .with_rate_limiters(|limiters, _| {
        limiters.define("login", |_request| {
            Limit::per_minute(2).after(|response| response.status() == StatusCode::UNAUTHORIZED)
        });
    })
    .create();

    for _ in 0..3 {
        app.post("/login")
            .header("x-password", "secret")
            .await
            .assert_ok()
            .assert_header("x-ratelimit-remaining", "2");
    }

    app.post("/login")
        .await
        .assert_unauthorized()
        .assert_header("x-ratelimit-remaining", "1");
    app.post("/login")
        .await
        .assert_unauthorized()
        .assert_header("x-ratelimit-remaining", "0");

    let limited = app.post("/login").header("x-password", "secret").await;
    assert_limited(&limited, "2", "60");
}

#[derive(Serialize, Deserialize)]
struct Backup {
    user_id: u64,
    release: bool,
}

#[job]
impl Backup {
    fn middleware(&self) -> impl IntoMiddleware {
        let limited = RateLimited::using("backups", self);
        if self.release { limited } else { limited.dont_release() }
    }

    async fn handle(self, records: Inject<Records>) {
        records.push(format!("backed up {}", self.user_id));
    }
}

#[derive(Serialize, Deserialize)]
struct Report;

#[job]
impl Report {
    fn middleware(&self) -> impl IntoMiddleware {
        RateLimited::new([Limit::per_minute(5), Limit::per_hour(1)])
    }

    async fn handle(self, records: Inject<Records>) {
        records.push("reported");
    }
}

fn jobs() -> Application {
    configure()
        .with_services(|services| {
            services.instance(Records::default());
        })
        .with_rate_limiters(|limiters, _| {
            limiters.define_job("backups", |backup: &Backup| Limit::per_hour(1).by(backup.user_id));
        })
        .create()
}

#[tokio::test]
async fn rate_limited_jobs_are_released_until_their_window_passes() {
    let app = jobs();
    app.freeze_time();

    app.job(Backup {
        user_id: 1,
        release: true,
    })
    .await
    .assert_succeeded();
    app.job(Backup {
        user_id: 1,
        release: true,
    })
    .await
    .assert_released_after(HOUR);
    app.job(Backup {
        user_id: 2,
        release: true,
    })
    .await
    .assert_succeeded();

    app.travel(30 * MINUTE);
    app.job(Backup {
        user_id: 1,
        release: true,
    })
    .await
    .assert_released_after(30 * MINUTE);

    app.travel(30 * MINUTE);
    app.job(Backup {
        user_id: 1,
        release: true,
    })
    .await
    .assert_succeeded();

    let records = app.resolve::<Records>().await;
    assert_eq!(records.all(), ["backed up 1", "backed up 2", "backed up 1"]);
}

#[tokio::test]
async fn jobs_that_dont_release_are_skipped_over_their_limit() {
    let app = jobs();

    app.job(Backup {
        user_id: 1,
        release: false,
    })
    .await
    .assert_succeeded();
    app.job(Backup {
        user_id: 1,
        release: false,
    })
    .await
    .assert_succeeded();

    let records = app.resolve::<Records>().await;
    assert_eq!(records.all(), ["backed up 1"], "the second job didn't run");
}

#[tokio::test]
async fn inline_job_limits_wait_for_the_longest_window() {
    let app = jobs();
    app.freeze_time();

    app.job(Report).await.assert_succeeded();
    app.job(Report).await.assert_released_after(HOUR);

    let records = app.resolve::<Records>().await;
    assert_eq!(records.all(), ["reported"]);
}

#[derive(Serialize, Deserialize)]
struct Unlimited;

#[job]
impl Unlimited {
    fn middleware(&self) -> impl IntoMiddleware {
        RateLimited::using("undefined", self)
    }

    async fn handle(self) {}
}

#[tokio::test]
async fn an_undefined_job_limiter_fails_the_attempt() {
    let app = jobs();

    let result = app.job(Unlimited).await;
    result.assert_failed();
    assert!(
        result
            .error()
            .unwrap()
            .to_string()
            .contains("Job rate limiter [undefined] is not defined."),
        "{:?}",
        result.error()
    );
}
