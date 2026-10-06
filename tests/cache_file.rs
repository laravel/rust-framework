//! The `file` cache store.

use std::path::{Path, PathBuf};
use std::time::Duration;

use laravel::Application;
use laravel::cache::{self, NotAnInteger};
use laravel::config::Env;
use laravel::context::Context;
use laravel::time::ToSpan;

const MINUTE: Duration = Duration::from_secs(60);

fn app(base: &Path) -> Application {
    Application::configure()
        .with_env(Env::from_iter([
            ("APP_BASE_PATH", base.to_str().unwrap()),
            ("CACHE_STORE", "file"),
        ]))
        .create()
}

fn cache_files(base: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut dirs = vec![base.join("storage/framework/cache/data")];

    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name == "locks" || name.starts_with('.') {
                continue;
            }
            if path.is_dir() {
                dirs.push(path);
            } else {
                files.push(path);
            }
        }
    }

    files
}

#[tokio::test]
async fn values_round_trip_in_laravel_file_layout() {
    let base = tempfile::tempdir().unwrap();
    let app = app(base.path());

    app.scope(async {
        assert_eq!(cache::get::<String>("missing").await.unwrap(), None);

        assert!(cache::put("greeting", "Hello", MINUTE).await.unwrap());
        assert_eq!(
            cache::get::<String>("greeting").await.unwrap().as_deref(),
            Some("Hello")
        );

        assert!(cache::forever("kept", "Always").await.unwrap());
        assert_eq!(cache::get::<String>("kept").await.unwrap().as_deref(), Some("Always"));
    })
    .await;

    let files = cache_files(base.path());
    let forever = files
        .iter()
        .map(|path| std::fs::read_to_string(path).unwrap())
        .find(|contents| contents.starts_with("9999999999"))
        .unwrap();
    assert_eq!(&forever[10..], "\"Always\"");
}

#[tokio::test]
async fn values_expire_with_the_applications_clock() {
    let base = tempfile::tempdir().unwrap();
    let app = app(base.path());
    app.freeze_time();

    app.scope(async { cache::put("short", &1, MINUTE).await.unwrap() })
        .await;
    assert_eq!(cache_files(base.path()).len(), 1);

    app.travel(2.minutes());
    assert_eq!(app.scope(cache::get::<i32>("short")).await.unwrap(), None);
    assert!(cache_files(base.path()).is_empty());
}

#[tokio::test]
async fn add_only_keeps_a_missing_value() {
    let base = tempfile::tempdir().unwrap();
    let app = app(base.path());
    app.freeze_time();

    app.scope(async {
        assert!(cache::add("slot", &1, MINUTE).await.unwrap());
        assert!(!cache::add("slot", &2, MINUTE).await.unwrap());
        assert_eq!(cache::get::<i32>("slot").await.unwrap(), Some(1));
    })
    .await;

    app.travel(2.minutes());
    assert!(app.scope(cache::add("slot", &2, MINUTE)).await.unwrap());
    assert_eq!(app.scope(cache::get::<i32>("slot")).await.unwrap(), Some(2));
}

#[tokio::test]
async fn counters_keep_their_expiry() {
    let base = tempfile::tempdir().unwrap();
    let app = app(base.path());
    app.freeze_time();

    app.scope(async {
        cache::put("expiring", &10, MINUTE).await.unwrap();
        let before = std::fs::read_to_string(&cache_files(base.path())[0]).unwrap();

        assert_eq!(cache::increment("expiring", 1).await.unwrap(), 11);
        let after = std::fs::read_to_string(&cache_files(base.path())[0]).unwrap();
        assert_eq!(&before[..10], &after[..10]);
        assert_eq!(&after[10..], "11");

        cache::forever("name", "Taylor").await.unwrap();
        assert!(cache::increment("name", 1).await.unwrap_err().is::<NotAnInteger>());
    })
    .await;

    app.travel(50.seconds());
    assert_eq!(app.scope(cache::increment("expiring", 1)).await.unwrap(), 12);
    app.travel(15.seconds());
    assert_eq!(app.scope(cache::get::<i64>("expiring")).await.unwrap(), None);
}

#[tokio::test]
async fn touch_extends_only_a_value_thats_kept() {
    let base = tempfile::tempdir().unwrap();
    let app = app(base.path());
    app.freeze_time();

    app.scope(async {
        cache::put("session", &1, MINUTE).await.unwrap();
        assert!(cache::touch("session", 10.minutes()).await.unwrap());
        assert!(!cache::touch("missing", MINUTE).await.unwrap());
    })
    .await;

    app.travel(2.minutes());
    assert_eq!(app.scope(cache::get::<i32>("session")).await.unwrap(), Some(1));
}

#[tokio::test]
async fn locks_are_exclusive_until_released_or_expired() {
    let base = tempfile::tempdir().unwrap();
    let app = app(base.path());
    app.freeze_time();

    app.scope(async {
        let lock = cache::lock("report", MINUTE);
        let guard = lock.acquire().await.unwrap().unwrap();
        assert!(cache::lock("report", MINUTE).acquire().await.unwrap().is_none());
        assert!(guard.release().await.unwrap());
        assert!(!lock.release().await.unwrap());

        let held = cache::lock("report", MINUTE).acquire().await.unwrap().unwrap().keep();
        assert!(held.refresh().await.unwrap());
        held.force_release().await.unwrap();
        assert!(!held.is_owned().await.unwrap());

        cache::lock("short", MINUTE).acquire().await.unwrap().unwrap().keep();
    })
    .await;

    app.travel(2.minutes());
    let acquired = app
        .scope(async {
            cache::lock("short", MINUTE)
                .acquire()
                .await
                .unwrap()
                .map(|guard| guard.keep())
        })
        .await;
    assert!(acquired.is_some());
}

#[tokio::test]
async fn flush_clears_the_directory() {
    let base = tempfile::tempdir().unwrap();
    let app = app(base.path());

    app.scope(async {
        cache::forever("kept", &1).await.unwrap();
        let _guard = cache::lock("report", MINUTE).acquire().await.unwrap().unwrap();

        assert!(cache::flush().await.unwrap());
        assert!(cache::missing("kept").await.unwrap());
        assert!(
            cache::lock("report", MINUTE).acquire().await.unwrap().is_none(),
            "locks aren't values"
        );
    })
    .await;

    assert!(cache_files(base.path()).is_empty());
}

#[tokio::test]
async fn flush_leaves_dotfiles() {
    let base = tempfile::tempdir().unwrap();
    let data = base.path().join("storage/framework/cache/data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join(".gitignore"), "*\n").unwrap();
    let app = app(base.path());

    app.scope(async {
        cache::forever("kept", &1).await.unwrap();
        cache::flush().await.unwrap();
    })
    .await;

    assert!(data.join(".gitignore").exists());
}

#[tokio::test]
async fn values_last_their_whole_ttl_from_partway_through_a_second() {
    let base = tempfile::tempdir().unwrap();
    let app = app(base.path());
    app.travel_to(
        "2026-01-01T00:00:00.900Z"
            .parse::<laravel::time::Timestamp>()
            .unwrap()
            .to_zoned(laravel::time::tz::TimeZone::UTC),
    );

    app.scope(async { cache::put("second", &1, Duration::from_secs(1)).await.unwrap() })
        .await;
    app.travel(Duration::from_millis(950));
    assert_eq!(app.scope(cache::get::<i32>("second")).await.unwrap(), Some(1));

    app.travel(Duration::from_millis(1100));
    assert_eq!(app.scope(cache::get::<i32>("second")).await.unwrap(), None);
}

#[tokio::test]
async fn concurrent_add_keeps_one_value() {
    let base = tempfile::tempdir().unwrap();
    let app = app(base.path());

    app.scope(async {
        let context = Context::current().expect("scope");
        let mut tasks = tokio::task::JoinSet::new();
        for value in 0..8 {
            let context = context.clone();
            tasks.spawn(context.scope(async move { cache::add("slot", &value, MINUTE).await.unwrap() }));
        }

        let mut wins = 0;
        while let Some(joined) = tasks.join_next().await {
            wins += usize::from(joined.unwrap());
        }
        assert_eq!(wins, 1);
        assert!(cache::get::<i32>("slot").await.unwrap().is_some());
    })
    .await;
}

#[tokio::test]
async fn concurrent_increments_add_up() {
    let base = tempfile::tempdir().unwrap();
    let app = app(base.path());

    app.scope(async {
        let context = Context::current().expect("scope");
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..8 {
            let context = context.clone();
            tasks.spawn(context.scope(async move { cache::increment("visits", 1).await.unwrap() }));
        }
        while let Some(joined) = tasks.join_next().await {
            joined.unwrap();
        }
        assert_eq!(cache::get::<i64>("visits").await.unwrap(), Some(8));
    })
    .await;
}

#[tokio::test]
async fn sub_second_ttls_last_at_least_their_ttl() {
    let base = tempfile::tempdir().unwrap();
    let app = app(base.path());
    app.freeze_time();

    app.scope(async { cache::put("brief", &1, Duration::from_millis(500)).await.unwrap() })
        .await;

    assert_eq!(app.scope(cache::get::<i32>("brief")).await.unwrap(), Some(1));
}

/// Two stores on one directory race as two processes would: each has its
/// own queue, so only the directory's file lock keeps them apart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stores_sharing_a_directory_take_turns() {
    let base = tempfile::tempdir().unwrap();
    let stores = [
        laravel::cache::Cache::new(laravel::cache::FileStore::new(base.path())),
        laravel::cache::Cache::new(laravel::cache::FileStore::new(base.path())),
    ];
    let mut tasks = tokio::task::JoinSet::new();

    for task in 0..16 {
        let cache = stores[task % 2].clone();
        tasks.spawn(async move {
            let mut won = (0, 0);
            for round in 0..20 {
                cache.increment("visits", 1).await.unwrap();
                won.0 += usize::from(cache.add(&format!("slot:{round}"), &task, MINUTE).await.unwrap());
                won.1 += usize::from(
                    cache
                        .lock(&format!("lock:{round}"), MINUTE)
                        .acquire()
                        .await
                        .unwrap()
                        .map(|guard| guard.keep())
                        .is_some(),
                );
            }
            won
        });
    }

    let (mut adds, mut locks) = (0, 0);
    while let Some(won) = tasks.join_next().await {
        let won = won.unwrap();
        adds += won.0;
        locks += won.1;
    }
    assert_eq!(stores[0].get::<i64>("visits").await.unwrap(), Some(16 * 20));
    assert_eq!(adds, 20, "one add wins each round");
    assert_eq!(locks, 20, "one owner holds each lock");
}

/// Run by `processes_sharing_a_directory_take_turns`, in processes of its own.
#[tokio::test]
#[ignore = "a worker for processes_sharing_a_directory_take_turns"]
async fn increment_in_a_child_process() {
    let Some(directory) = std::env::var_os("CACHE_FILE_TEST_DIRECTORY") else {
        return;
    };
    let cache = laravel::cache::Cache::new(laravel::cache::FileStore::new(directory));

    for _ in 0..100 {
        cache.increment("visits", 1).await.unwrap();
    }
}

#[test]
fn processes_sharing_a_directory_take_turns() {
    let base = tempfile::tempdir().unwrap();
    let children: Vec<_> = (0..4)
        .map(|_| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "increment_in_a_child_process", "--ignored", "--quiet"])
                .env("CACHE_FILE_TEST_DIRECTORY", base.path())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    for mut child in children {
        assert!(child.wait().unwrap().success());
    }

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let cache = laravel::cache::Cache::new(laravel::cache::FileStore::new(base.path()));
    assert_eq!(runtime.block_on(cache.get::<i64>("visits")).unwrap(), Some(400));
}

#[tokio::test]
async fn stores_keep_bytes_as_they_are() {
    use laravel::cache::{ArrayStore, FileStore, Store};

    let base = tempfile::tempdir().unwrap();
    let bytes = vec![0xff, 0x00, b'\n', 0xfe];

    let file = FileStore::new(base.path());
    file.forever("binary", bytes.clone()).await.unwrap();
    assert_eq!(file.get("binary").await.unwrap(), Some(bytes.clone()));

    let array = ArrayStore::default();
    array.forever("binary", bytes.clone()).await.unwrap();
    assert_eq!(array.get("binary").await.unwrap(), Some(bytes));
}

#[tokio::test]
async fn hits_count_in_a_window_across_stores() {
    use laravel::cache::{FileStore, Store};

    let base = tempfile::tempdir().unwrap();
    let stores = [FileStore::new(base.path()), FileStore::new(base.path())];

    let hits = futures_util::future::join_all((0..20).map(|n| stores[n % 2].hit("k", MINUTE))).await;
    let mut counts: Vec<u64> = hits.into_iter().map(|hits| hits.unwrap().count).collect();
    counts.sort_unstable();
    assert_eq!(counts, (1..=20).collect::<Vec<u64>>());

    let hits = stores[0].hits("k").await.unwrap().unwrap();
    assert_eq!(hits.count, 20);
    assert!(hits.resets_in <= MINUTE + Duration::from_secs(1) && hits.resets_in > MINUTE - Duration::from_secs(1));
}

#[tokio::test]
async fn hits_start_over_once_the_window_ends() {
    let base = tempfile::tempdir().unwrap();
    let app = app(base.path());
    app.freeze_time();

    app.scope(async {
        laravel::rate_limiter::hit("k", MINUTE).await.unwrap();
        laravel::rate_limiter::hit("k", MINUTE).await.unwrap();
    })
    .await;
    app.travel(61.seconds());

    assert_eq!(app.scope(laravel::rate_limiter::hit("k", MINUTE)).await.unwrap(), 1);
}

/// Wait for the background sweep to bring the cache's files down to `count`.
async fn sweeps_down_to(base: &Path, count: usize) -> usize {
    for _ in 0..500 {
        if cache_files(base).len() <= count {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    cache_files(base).len()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expired_files_that_are_never_read_are_swept() {
    let base = tempfile::tempdir().unwrap();
    let app = app(base.path());
    app.freeze_time();

    app.scope(async {
        for client in 0..1200 {
            cache::put(&format!("client:{client}"), &1, MINUTE).await.unwrap();
        }
        cache::forever("kept", &1).await.unwrap();
    })
    .await;
    app.travel(2.minutes());

    // Enough changes, to other keys, for the store to sweep in the background.
    app.scope(async {
        for _ in 0..1300 {
            cache::forever("busy", &1).await.unwrap();
        }
    })
    .await;

    assert_eq!(sweeps_down_to(base.path(), 2).await, 2, "only kept and busy remain");
    assert_eq!(app.scope(cache::get::<i32>("kept")).await.unwrap(), Some(1));
}
