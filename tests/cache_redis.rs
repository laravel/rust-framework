//! The `redis` cache store, rate limiter, `Throttle` and session driver,
//! against a live Redis or Valkey server.
//!
//! The tests run when `REDIS_URL` is set, and skip otherwise. Redis expires
//! keys on its own clock, so these use short real TTLs rather than time travel.
//!
//! To run them over TLS, point `REDIS_URL` at a `rediss://` server and trust
//! its CA, as in `SSL_CERT_FILE=ca.crt REDIS_URL=rediss://localhost:6380`.
//!
//! The tests choose their databases with `REDIS_DB` and `REDIS_CACHE_DB`, so
//! a `REDIS_URL` that selects one, such as `redis://127.0.0.1:6390/2` or a
//! socket's `?db=2`, is refused rather than shared by every test.
//!
//! Each application's keys share a prefix, and are deleted from every
//! database it used when the test ends, pass or fail.

#![cfg(feature = "redis")]

mod support;

use std::ops::Deref;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use laravel::cache;
use laravel::config::Env;
use laravel::crypt::{Cipher, Encrypter};
use laravel::foundation::ApplicationBuilder;
use laravel::http::middleware::Throttle;
use laravel::rate_limiter;
use laravel::redis::aio::ConnectionManager;
use laravel::redis::{AsyncCommands, IntoConnectionInfo};
use laravel::routing::Router;
use laravel::testing::{MakesConsoleRequests, MakesHttpRequests};
use laravel::time::ToSpan;
use laravel::{Application, Request};
use support::cache::MINUTE;

/// The databases a test's cache values and locks live in.
///
/// `flush` and `cache:clear` run `FLUSHDB`, which would clear the keys of
/// tests running alongside. Each test that flushes has databases of its own,
/// and its locks live apart from its values, so flushing can leave them.
#[derive(Clone, Copy)]
struct Databases {
    cache: u8,
    locks: u8,
}

const SHARED: Databases = Databases { cache: 1, locks: 0 };
const FLUSHING_LEAVES_LOCKS: Databases = Databases { cache: 2, locks: 3 };
const FLUSHING_CLEARS_THE_DATABASE: Databases = Databases { cache: 4, locks: 5 };
const CLEARING_WITH_THE_COMMAND: Databases = Databases { cache: 6, locks: 7 };

/// An application on the Redis store, with keys under a prefix of its own,
/// deleted when it's dropped.
struct Redis {
    app: Application,
    prefix: String,
    _keys: DeleteKeys,
}

impl Redis {
    /// The key a cache key is stored at.
    fn key(&self, key: &str) -> String {
        format!("{}{key}", self.prefix)
    }

    /// The key a lock is stored at.
    fn lock_key(&self, name: &str) -> String {
        format!("{}lock:{name}", self.prefix)
    }

    async fn connection(&self, name: &str) -> laravel::redis::Handle {
        self.app.scope(laravel::redis::connection(name)).await.unwrap()
    }

    /// The milliseconds left on a key: -1 for none, -2 when it's missing.
    async fn pttl(&self, connection: &str, key: &str) -> i64 {
        self.connection(connection).await.pttl(key).await.unwrap()
    }
}

impl Deref for Redis {
    type Target = Application;

    fn deref(&self) -> &Application {
        &self.app
    }
}

fn redis_url() -> Option<String> {
    let Some(url) = std::env::var("REDIS_URL").ok().filter(|url| !url.is_empty()) else {
        eprintln!("skipped: set REDIS_URL to run the Redis tests");
        return None;
    };

    let parsed = laravel::redis::parse_redis_url(&url).expect("REDIS_URL should be a Redis URL");
    let selects_database = match parsed.scheme() {
        "unix" | "redis+unix" | "valkey+unix" => parsed.query_pairs().any(|(key, _)| key == "db"),
        _ => !parsed.path().trim_start_matches('/').is_empty(),
    };
    assert!(
        !selects_database,
        "REDIS_URL selects a database, which would put every test's values and locks in it. \
         Remove the database from the URL: the tests choose their own."
    );

    Some(url)
}

/// An application on the Redis store, configured further by `configure`.
fn redis_with(
    databases: Databases,
    env: &[(&str, &str)],
    configure: impl FnOnce(ApplicationBuilder) -> ApplicationBuilder,
) -> Option<Redis> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);

    let url = redis_url()?;
    let prefix = format!(
        "omega-test-{}-{}-",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let (cache_db, locks_db) = (databases.cache.to_string(), databases.locks.to_string());
    let mut vars = vec![
        ("CACHE_STORE", "redis"),
        ("REDIS_URL", url.as_str()),
        ("REDIS_CACHE_DB", cache_db.as_str()),
        ("REDIS_DB", locks_db.as_str()),
        ("CACHE_PREFIX", prefix.as_str()),
    ];
    // Sessions are kept under the app name's slug, so this puts them under the prefix too.
    let name = prefix.trim_end_matches('-').to_owned();
    vars.push(("APP_NAME", name.as_str()));
    vars.extend_from_slice(env);
    let app = configure(Application::configure().with_env(Env::from_iter(vars))).create();
    let keys = DeleteKeys {
        url,
        prefix: prefix.clone(),
        databases: vec![databases.cache, databases.locks],
    };

    Some(Redis {
        app,
        prefix,
        _keys: keys,
    })
}

fn redis_on(databases: Databases) -> Option<Redis> {
    redis_with(databases, &[], |builder| builder)
}

fn redis() -> Option<Redis> {
    redis_on(SHARED)
}

cache_contract!(redis);

#[tokio::test]
async fn keys_are_laid_out_as_in_laravel() {
    let Some(app) = redis() else { return };
    let guard = app
        .scope(async {
            cache::put("greeting", "Hello", MINUTE).await.unwrap();
            cache::lock("report", MINUTE).acquire().await.unwrap().unwrap()
        })
        .await;

    let mut values = app.connection("cache").await;
    let value: Option<String> = values.get(app.key("greeting")).await.unwrap();
    assert_eq!(value.as_deref(), Some("\"Hello\""));
    let lock: Option<String> = values.get(app.lock_key("report")).await.unwrap();
    assert_eq!(lock, None, "locks aren't on the cache connection");

    let mut locks = app.connection("default").await;
    let owner: Option<String> = locks.get(app.lock_key("report")).await.unwrap();
    assert_eq!(owner.as_deref(), Some(guard.owner()));
}

#[tokio::test]
async fn values_expire_on_the_servers_clock() {
    let Some(app) = redis() else { return };
    app.scope(async {
        cache::put("short", &1, Duration::from_secs(1)).await.unwrap();
        assert_eq!(cache::get::<i32>("short").await.unwrap(), Some(1));

        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(cache::get::<i32>("short").await.unwrap(), None);
    })
    .await;
}

#[tokio::test]
async fn travelling_in_time_doesnt_expire_values() {
    let Some(app) = redis() else { return };
    app.freeze_time();

    app.scope(cache::put("short", &1, MINUTE)).await.unwrap();
    app.travel(2.minutes());

    assert_eq!(app.scope(cache::get::<i32>("short")).await.unwrap(), Some(1));
}

#[tokio::test]
async fn expired_values_can_be_added_again() {
    let Some(app) = redis() else { return };
    app.scope(async {
        assert!(cache::add("slot", &1, Duration::from_secs(1)).await.unwrap());
        assert!(!cache::add("slot", &2, MINUTE).await.unwrap());

        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(cache::add("slot", &2, MINUTE).await.unwrap());
    })
    .await;
}

#[tokio::test]
async fn ttls_are_kept_to_the_millisecond() {
    let Some(app) = redis() else { return };
    app.scope(async {
        cache::put("short", &1, Duration::from_millis(2500)).await.unwrap();
        cache::put("partial", &1, Duration::from_micros(2_000_500))
            .await
            .unwrap();
        cache::put("long", &1, Duration::MAX).await.unwrap();
    })
    .await;

    let short = app.pttl("cache", &app.key("short")).await;
    assert!((1500..=2500).contains(&short), "{short}ms left");
    let partial = app.pttl("cache", &app.key("partial")).await;
    assert!((1000..=2001).contains(&partial), "{partial}ms left");
    assert_eq!(app.pttl("cache", &app.key("long")).await, -1, "kept forever");
}

#[tokio::test]
async fn counters_keep_their_expiry() {
    let Some(app) = redis() else { return };
    app.scope(async {
        cache::put("expiring", &10, Duration::from_secs(1)).await.unwrap();
        assert_eq!(cache::increment("expiring", 1).await.unwrap(), 11);
        cache::increment("fresh", 1).await.unwrap();
    })
    .await;

    assert!(app.pttl("cache", &app.key("expiring")).await > 0);
    assert_eq!(
        app.pttl("cache", &app.key("fresh")).await,
        -1,
        "new counters never expire"
    );

    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(app.scope(cache::get::<i64>("expiring")).await.unwrap(), None);
}

#[tokio::test]
async fn touch_extends_a_values_time() {
    let Some(app) = redis() else { return };
    app.scope(async {
        cache::put("session", &1, Duration::from_secs(1)).await.unwrap();
        assert!(cache::touch("session", MINUTE).await.unwrap());
        assert!(!cache::touch("missing", MINUTE).await.unwrap());
        assert!(cache::missing("missing").await.unwrap(), "touch doesn't create keys");

        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(cache::get::<i32>("session").await.unwrap(), Some(1));
    })
    .await;
}

#[tokio::test]
async fn concurrent_pulls_take_the_value_once() {
    let Some(app) = redis() else { return };
    app.scope(async {
        cache::forever("once", &1).await.unwrap();

        let pulled = futures_util::future::join_all((0..20).map(|_| cache::pull::<i32>("once"))).await;

        let taken: Vec<_> = pulled.into_iter().filter_map(Result::unwrap).collect();
        assert_eq!(taken, [1]);
    })
    .await;
}

#[tokio::test]
async fn pulling_a_value_as_another_type_still_takes_it() {
    let Some(app) = redis() else { return };
    app.scope(async {
        cache::forever("count", &1).await.unwrap();

        assert!(cache::pull::<String>("count").await.is_err());
        assert!(cache::missing("count").await.unwrap());
    })
    .await;
}

#[tokio::test]
async fn locks_expire() {
    let Some(app) = redis() else { return };
    app.scope(async {
        cache::lock("report", Duration::from_secs(1))
            .acquire()
            .await
            .unwrap()
            .unwrap()
            .keep();
        assert!(cache::lock("report", MINUTE).acquire().await.unwrap().is_none());

        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(cache::lock("report", MINUTE).acquire().await.unwrap().is_some());
    })
    .await;
}

#[tokio::test]
async fn locks_without_a_ttl_never_expire() {
    let Some(app) = redis() else { return };
    let lock = app
        .scope(async { cache::lock("report", None).acquire().await.unwrap().unwrap().keep() })
        .await;

    assert_eq!(app.pttl("default", &app.lock_key("report")).await, -1);
    assert!(app.scope(lock.is_owned()).await.unwrap());
}

#[tokio::test]
async fn locks_are_refreshed_by_their_owner() {
    let Some(app) = redis() else { return };
    let guard = app
        .scope(async {
            cache::lock("report", Duration::from_secs(3))
                .acquire()
                .await
                .unwrap()
                .unwrap()
        })
        .await;

    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(app.scope(guard.refresh()).await.unwrap());
    tokio::time::sleep(Duration::from_secs(2)).await;

    let lock = guard.keep();
    assert!(
        app.scope(lock.is_owned()).await.unwrap(),
        "held past its first lifetime"
    );
}

#[tokio::test]
async fn refreshing_a_restored_lock_keeps_it_forever() {
    let Some(app) = redis() else { return };
    app.scope(async {
        let lock = cache::lock("report", MINUTE).acquire().await.unwrap().unwrap().keep();

        assert!(cache::restore_lock("report", lock.owner()).refresh().await.unwrap());
    })
    .await;

    assert_eq!(app.pttl("default", &app.lock_key("report")).await, -1);
}

#[tokio::test]
async fn flushing_leaves_locks() {
    let Some(app) = redis_on(FLUSHING_LEAVES_LOCKS) else {
        return;
    };
    app.scope(async {
        let _guard = cache::lock("report", MINUTE).acquire().await.unwrap().unwrap();
        cache::forever("flushed", &1).await.unwrap();

        assert!(cache::flush().await.unwrap());

        assert!(cache::missing("flushed").await.unwrap());
        assert!(cache::lock("report", MINUTE).acquire().await.unwrap().is_none());
    })
    .await;
}

#[tokio::test]
async fn flushing_clears_the_whole_cache_database() {
    let Some(first) = redis_on(FLUSHING_CLEARS_THE_DATABASE) else {
        return;
    };
    let Some(second) = redis_on(FLUSHING_CLEARS_THE_DATABASE) else {
        return;
    };
    second.scope(cache::forever("theirs", &1)).await.unwrap();

    first.scope(cache::flush()).await.unwrap();

    assert!(
        second.scope(cache::missing("theirs")).await.unwrap(),
        "prefixes don't scope it"
    );
}

#[tokio::test]
async fn clearing_the_redis_store_leaves_locks() {
    let Some(app) = redis_on(CLEARING_WITH_THE_COMMAND) else {
        return;
    };
    let _guard = app
        .scope(async {
            cache::put("greeting", "Hello", MINUTE).await.unwrap();
            cache::lock("report", MINUTE).acquire().await.unwrap().unwrap()
        })
        .await;

    app.command("cache:clear redis")
        .await
        .assert_successful()
        .assert_output_contains("Application cache cleared successfully.");

    app.scope(async {
        assert!(cache::missing("greeting").await.unwrap());
        assert!(cache::lock("report", MINUTE).acquire().await.unwrap().is_none());
    })
    .await;
}

#[tokio::test]
async fn forgetting_with_the_command_removes_one_key() {
    let Some(app) = redis() else { return };
    app.scope(async {
        cache::put("gone", &1, MINUTE).await.unwrap();
        cache::put("kept", &1, MINUTE).await.unwrap();
    })
    .await;

    app.command("cache:forget gone redis").await.assert_successful();

    app.scope(async {
        assert!(cache::missing("gone").await.unwrap());
        assert!(cache::has("kept").await.unwrap());
    })
    .await;
}

#[tokio::test]
async fn huge_windows_and_ttls_are_kept() {
    let Some(app) = redis() else { return };
    app.scope(async {
        assert_eq!(rate_limiter::hit("wide", Duration::MAX).await.unwrap(), 1);
        assert_eq!(rate_limiter::hit("wide", Duration::MAX).await.unwrap(), 2);

        let almost = Duration::from_millis(i64::MAX as u64 - 1000);
        assert!(cache::put("far", &1, almost).await.unwrap());
        assert_eq!(cache::get::<i32>("far").await.unwrap(), Some(1));
    })
    .await;
}

/// One connect cycle is four tries at the 2s timeout, plus backoff: under
/// 14s. Two cycles, or four run one after another, take longer.
const ONE_CONNECT_CYCLE: Duration = Duration::from_secs(14);

#[tokio::test]
async fn concurrent_first_reads_share_one_connect() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            held.push(socket);
        }
    });

    let url = format!("redis://127.0.0.1:{port}");
    let app = Application::configure()
        .with_env(Env::from_iter([
            ("CACHE_STORE", "redis"),
            ("REDIS_URL", url.as_str()),
            ("REDIS_CACHE_DB", "1"),
            ("REDIS_DB", "1"),
            ("CACHE_PREFIX", "many-"),
        ]))
        .try_create()
        .expect("the app boots without connecting");

    let started = Instant::now();
    let many = tokio::time::timeout(
        ONE_CONNECT_CYCLE + Duration::from_secs(2),
        futures_util::future::join_all((0..4).map(|_| app.scope(cache::get::<i32>("many")))),
    )
    .await
    .expect("concurrent gets ran one after another");
    assert!(many.iter().all(Result::is_err));
    assert!(
        started.elapsed() < ONE_CONNECT_CYCLE,
        "four gets took {:?}, not one shared cycle",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_subscription_on_its_own_client_doesnt_block_locks() {
    let Some(app) = redis() else { return };

    let _pubsub = app
        .scope(async {
            let client = laravel::redis::client("default")?;
            let mut pubsub = client.get_async_pubsub().await?;
            pubsub.subscribe(format!("omega-orders-{}", std::process::id())).await?;
            Ok::<_, laravel::Error>(pubsub)
        })
        .await
        .expect("subscribe on a dedicated client");

    let guard = app
        .scope(async { cache::lock("report", MINUTE).acquire().await })
        .await
        .unwrap();
    assert!(guard.is_some(), "the shared lock connection is still usable");
}

#[tokio::test]
async fn a_blocking_pop_on_a_dedicated_connection_returns_none() {
    let Some(app) = redis() else { return };

    let popped = app
        .scope(async {
            let client = laravel::redis::client("default")?;
            let mut jobs = client
                .get_multiplexed_async_connection_with_config(
                    &laravel::redis::AsyncConnectionConfig::new().set_response_timeout(None),
                )
                .await?;
            let key = format!("omega-blpop-{}", std::process::id());
            let popped: Option<(String, String)> = laravel::redis::cmd("BLPOP")
                .arg(&key)
                .arg(1.5)
                .query_async(&mut jobs)
                .await?;
            Ok::<_, laravel::Error>(popped)
        })
        .await
        .expect("BLPOP waited out its timeout");

    assert_eq!(popped, None);
}

#[tokio::test]
async fn an_authentication_failure_recovers_once_the_user_is_restored() {
    authentication_failure_recovers("").await;
}

#[tokio::test]
async fn an_authentication_failure_recovers_on_resp3_once_the_user_is_restored() {
    authentication_failure_recovers("resp3").await;
}

async fn authentication_failure_recovers(protocol: &str) {
    let Some(url) = redis_url() else { return };

    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let user = format!("omega{}{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    let password = "omegaauth";
    let _cleanup = DeleteUser {
        url: url.clone(),
        user: user.clone(),
    };

    let mut admin = admin_connection(&url).await;
    set_user(&mut admin, &user, password).await;

    let user_url = with_protocol(url_with_user(&url, &user, password), protocol);
    let prefix = format!("omega-test-auth-{user}-");
    let _keys = DeleteKeys {
        url: url.clone(),
        prefix: prefix.clone(),
        databases: vec![1, 0],
    };
    let app = Application::configure()
        .with_env(Env::from_iter([
            ("CACHE_STORE", "redis"),
            ("REDIS_URL", user_url.as_str()),
            ("REDIS_CACHE_DB", "1"),
            ("REDIS_DB", "0"),
            ("CACHE_PREFIX", prefix.as_str()),
        ]))
        .try_create()
        .expect("the app boots without connecting");

    app.scope(cache::put("kept", &1, MINUTE))
        .await
        .expect("the user can write");

    // Kill while the user still exists. `CLIENT KILL USER` errors after `DELUSER`.
    // The next command is what reconnects, so delete the user before that get.
    let killed: i64 = laravel::redis::cmd("CLIENT")
        .arg("KILL")
        .arg("USER")
        .arg(&user)
        .query_async(&mut admin)
        .await
        .expect("kill the user's connections");
    assert!(killed >= 1, "killed {killed} connections");
    acl(&mut admin, &["DELUSER", user.as_str()]).await;

    let mut failed_auth = false;
    for _ in 0..4 {
        match app.scope(cache::get::<i32>("kept")).await {
            Err(error) if authentication_failed(&error) => {
                failed_auth = true;
                break;
            }
            Err(_) => {}
            Ok(value) => panic!("a deleted user still read the key: {value:?}"),
        }
    }
    assert!(failed_auth, "the reconnect should fail authentication");

    set_user(&mut admin, &user, password).await;
    assert_eq!(app.scope(cache::get::<i32>("kept")).await.unwrap(), Some(1));
}

#[tokio::test]
async fn an_unreachable_server_fails_quickly_and_the_app_still_boots() {
    let app = Application::configure()
        .with_env(Env::from_iter([
            ("CACHE_STORE", "redis"),
            ("REDIS_URL", "redis://127.0.0.1:1"),
        ]))
        .try_create()
        .expect("the app boots without connecting");

    let started = Instant::now();
    let result = tokio::time::timeout(Duration::from_secs(10), app.scope(cache::get::<i32>("key")))
        .await
        .expect("the attempt gives up");

    assert!(result.is_err());
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "took {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn an_unknown_connection_is_an_error_naming_it() {
    let app = Application::configure()
        .with_env(Env::from_iter([
            ("CACHE_STORE", "redis"),
            ("REDIS_URL", "redis://127.0.0.1:1"),
            ("REDIS_CACHE_CONNECTION", "missing"),
        ]))
        .create();

    let error = app.scope(cache::get::<i32>("key")).await.unwrap_err().to_string();
    assert!(error.contains("missing"), "{error}");
    assert!(error.contains("REDIS_CACHE_CONNECTION"), "{error}");

    assert!(app.scope(laravel::redis::connection("missing")).await.is_err());
}

#[tokio::test]
async fn rate_limiter_hits_are_counted_exactly_at_once() {
    let Some(app) = redis() else { return };
    app.scope(async {
        let hits = futures_util::future::join_all((0..50).map(|_| rate_limiter::hit("k", MINUTE))).await;

        let mut counts: Vec<u64> = hits.into_iter().map(Result::unwrap).collect();
        counts.sort_unstable();
        assert_eq!(counts, (1..=50).collect::<Vec<u64>>());
        assert_eq!(rate_limiter::attempts("k").await.unwrap(), 50);
    })
    .await;
}

#[tokio::test]
async fn rate_limiter_attempts_run_at_most_max_times_at_once() {
    let Some(app) = redis() else { return };
    app.scope(async {
        let ran = futures_util::future::join_all(
            (0..20).map(|_| rate_limiter::attempt("k", 3, MINUTE, || async { tokio::task::yield_now().await })),
        )
        .await;

        assert_eq!(ran.into_iter().filter(|ran| matches!(ran, Ok(Some(())))).count(), 3);
    })
    .await;
}

#[tokio::test]
async fn rate_limiter_hits_are_kept_as_the_value_at_the_key() {
    let Some(app) = redis() else { return };
    app.scope(async {
        rate_limiter::hit("k", MINUTE).await.unwrap();
        rate_limiter::hit("k", MINUTE).await.unwrap();

        assert_eq!(cache::get::<u64>("k").await.unwrap(), Some(2));
    })
    .await;
}

#[tokio::test]
async fn rate_limiter_attempts_start_over_when_the_decay_time_passes() {
    let Some(app) = redis() else { return };
    let decay = Duration::from_secs(1);
    app.scope(async {
        rate_limiter::hit("k", decay).await.unwrap();
        rate_limiter::hit("k", decay).await.unwrap();
        assert!(rate_limiter::too_many_attempts("k", 2).await.unwrap());
        let available_in = rate_limiter::available_in("k").await.unwrap();
        assert!(
            available_in > Duration::ZERO && available_in <= decay,
            "{available_in:?}"
        );

        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(rate_limiter::available_in("k").await.unwrap(), Duration::ZERO);
        assert_eq!(rate_limiter::attempts("k").await.unwrap(), 0);
        assert_eq!(rate_limiter::hit("k", decay).await.unwrap(), 1);
    })
    .await;
}

#[tokio::test]
async fn rate_limiter_decay_time_starts_with_the_first_hit() {
    let Some(app) = redis() else { return };
    app.scope(async {
        rate_limiter::hit("k", Duration::from_secs(2)).await.unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        rate_limiter::hit("k", Duration::from_secs(2)).await.unwrap();

        let available_in = rate_limiter::available_in("k").await.unwrap();
        assert!(available_in <= Duration::from_secs(1), "{available_in:?}");
    })
    .await;
}

#[tokio::test]
async fn rate_limiter_hits_on_a_counter_without_expiry_give_it_one() {
    let Some(app) = redis() else { return };
    app.scope(async {
        cache::increment("k", 1).await.unwrap();

        assert_eq!(rate_limiter::hit("k", MINUTE).await.unwrap(), 2);
        assert!(rate_limiter::available_in("k").await.unwrap() > Duration::ZERO);
    })
    .await;

    assert!(app.pttl("cache", &app.key("k")).await > 0);
}

fn throttled() -> Option<Redis> {
    redis_with(SHARED, &[], |builder| {
        builder.with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route
                    .get("/one", || async { "one" })
                    .middleware(Throttle::per_minute(2));
            });
        })
    })
}

#[tokio::test]
async fn throttled_requests_at_once_are_counted_exactly() {
    let Some(app) = throttled() else { return };

    let responses = futures_util::future::join_all((0..10).map(|_| app.get("/api/one").send())).await;

    let ok = responses.iter().filter(|response| response.status() == 200).count();
    assert_eq!(ok, 2);
}

#[tokio::test]
async fn throttled_requests_over_the_limit_are_told_when_to_retry() {
    let Some(app) = throttled() else { return };
    app.get("/api/one")
        .await
        .assert_ok()
        .assert_header("x-ratelimit-remaining", "1");
    app.get("/api/one").await.assert_ok();

    app.get("/api/one")
        .await
        .assert_status(429)
        .assert_header("retry-after", "60")
        .assert_header("x-ratelimit-remaining", "0");
}

fn with_sessions() -> Option<Redis> {
    let key = Encrypter::generate_key(Cipher::Aes256Cbc);
    redis_with(SHARED, &[("APP_KEY", &key), ("SESSION_DRIVER", "redis")], |builder| {
        builder.with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/remember", |request: Request| async move {
                    request.session()?.put("name", "Taylor");
                    Ok::<_, laravel::Error>("remembered")
                });
                route.get("/show", |request: Request| async move {
                    let session = request.session()?;
                    Ok::<_, laravel::Error>(format!(
                        "{}|{}",
                        session.id(),
                        session.get::<String>("name").unwrap_or_default()
                    ))
                });
                route.get("/logout", |request: Request| async move {
                    request.session()?.invalidate()?;
                    Ok::<_, laravel::Error>("logged out")
                });
            });
        })
    })
}

#[tokio::test]
async fn sessions_are_kept_in_redis() {
    let Some(app) = with_sessions() else { return };
    let remembered = app.get("/remember").await;
    remembered.assert_ok();

    let shown = app.get("/show").with_cookies_from(&remembered).await;
    let body = shown.assert_ok().text();
    let (id, name) = body.split_once('|').unwrap();
    assert_eq!(name, "Taylor");

    let key = format!("{}session:{id}", app.prefix);
    let lifetime = app.pttl("default", &key).await;
    assert!(
        lifetime > 119 * 60 * 1000 && lifetime <= 120 * 60 * 1000,
        "{lifetime}ms left"
    );

    app.get("/logout").with_cookies_from(&shown).await.assert_ok();
    assert_eq!(app.pttl("default", &key).await, -2, "invalidating destroys it");
}

fn with_protocol(url: String, protocol: &str) -> String {
    if protocol.is_empty() {
        return url;
    }

    let mut parsed = laravel::redis::parse_redis_url(&url).expect("user url");
    parsed.query_pairs_mut().append_pair("protocol", protocol);
    parsed.to_string()
}

fn url_with_user(url: &str, user: &str, password: &str) -> String {
    let mut parsed = laravel::redis::parse_redis_url(url).expect("REDIS_URL");
    if matches!(parsed.scheme(), "unix" | "redis+unix" | "valkey+unix") {
        parsed
            .query_pairs_mut()
            .append_pair("user", user)
            .append_pair("pass", password);
    } else {
        parsed.set_username(user).expect("username");
        parsed.set_password(Some(password)).expect("password");
    }
    parsed.to_string()
}

async fn admin_connection(url: &str) -> ConnectionManager {
    let client = laravel::redis::Client::open(url).expect("admin client");
    ConnectionManager::new(client).await.expect("admin connection")
}

async fn set_user(connection: &mut ConnectionManager, user: &str, password: &str) {
    laravel::redis::cmd("ACL")
        .arg("SETUSER")
        .arg(user)
        .arg("reset")
        .arg("on")
        .arg(format!(">{password}"))
        .arg("~*")
        .arg("&*")
        .arg("+@all")
        .query_async::<()>(connection)
        .await
        .expect("ACL SETUSER");
}

async fn acl(connection: &mut ConnectionManager, args: &[&str]) {
    let mut command = laravel::redis::cmd("ACL");
    for arg in args {
        command.arg(*arg);
    }
    command
        .query_async::<laravel::redis::Value>(connection)
        .await
        .expect("ACL");
}

fn authentication_failed(error: &laravel::Error) -> bool {
    error.downcast_ref::<laravel::redis::RedisError>().is_some_and(|error| {
        error.kind() == laravel::redis::ErrorKind::AuthenticationFailed
            || matches!(error.code(), Some("WRONGPASS" | "NOAUTH"))
    })
}

/// Removes the ACL user when the test ends, including after a panic.
struct DeleteUser {
    url: String,
    user: String,
}

impl Drop for DeleteUser {
    fn drop(&mut self) {
        let url = std::mem::take(&mut self.url);
        let user = std::mem::take(&mut self.user);
        if url.is_empty() {
            return;
        }

        on_another_thread(async move {
            let Ok(client) = laravel::redis::Client::open(url) else {
                return;
            };
            let Ok(mut connection) = ConnectionManager::new(client).await else {
                return;
            };
            let _: laravel::redis::RedisResult<laravel::redis::Value> = laravel::redis::cmd("ACL")
                .arg("DELUSER")
                .arg(user)
                .query_async(&mut connection)
                .await;
        });
    }
}

/// Deletes every key under `prefix` from `databases` when dropped.
struct DeleteKeys {
    url: String,
    prefix: String,
    databases: Vec<u8>,
}

impl Drop for DeleteKeys {
    fn drop(&mut self) {
        let url = std::mem::take(&mut self.url);
        let pattern = format!("{}*", glob_escape(&self.prefix));
        let databases = std::mem::take(&mut self.databases);

        on_another_thread(async move {
            for database in databases {
                let Ok(info) = url.as_str().into_connection_info() else {
                    return;
                };
                let settings = info.redis_settings().clone().set_db(database.into());
                let Ok(client) = laravel::redis::Client::open(info.set_redis_settings(settings)) else {
                    return;
                };
                let Ok(mut connection) = client.get_multiplexed_async_connection().await else {
                    return;
                };
                let mut cursor = 0_u64;
                loop {
                    let Ok((next, keys)): laravel::redis::RedisResult<(u64, Vec<String>)> = laravel::redis::cmd("SCAN")
                        .arg(cursor)
                        .arg("MATCH")
                        .arg(&pattern)
                        .arg("COUNT")
                        .arg(1000)
                        .query_async(&mut connection)
                        .await
                    else {
                        break;
                    };
                    if !keys.is_empty() {
                        let _: laravel::redis::RedisResult<i64> = connection.del(keys).await;
                    }
                    if next == 0 {
                        break;
                    }
                    cursor = next;
                }
            }
        });
    }
}

/// `prefix` with `SCAN`'s glob characters escaped, so it matches only itself.
fn glob_escape(prefix: &str) -> String {
    let mut escaped = String::with_capacity(prefix.len());
    for character in prefix.chars() {
        if matches!(character, '*' | '?' | '[' | ']' | '\\') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// Run cleanup from `Drop`, which can't await, on a runtime of its own.
fn on_another_thread(cleanup: impl Future<Output = ()> + Send + 'static) {
    let _ = std::thread::spawn(move || {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
            return;
        };
        runtime.block_on(cleanup);
    })
    .join();
}

#[test]
fn prefixes_are_escaped_for_scan() {
    assert_eq!(glob_escape("omega-test-1-2-"), "omega-test-1-2-");
    assert_eq!(glob_escape(r"a*b?[c]\d"), r"a\*b\?\[c\]\\d");
}
