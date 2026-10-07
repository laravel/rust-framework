//! The cache's commands: `cache:clear` and `cache:forget`.

use std::path::Path;
use std::time::Duration;

use laravel::Application;
use laravel::cache;
use laravel::config::Env;
use laravel::config::cache::Driver;
use laravel::testing::MakesConsoleRequests;

const MINUTE: Duration = Duration::from_secs(60);

fn app(base: &Path) -> Application {
    Application::configure()
        .with_env(Env::from_iter([
            ("APP_BASE_PATH", base.to_str().unwrap()),
            ("CACHE_STORE", "file"),
        ]))
        .create()
}

#[tokio::test]
async fn clearing_the_cache_flushes_the_default_store() {
    let base = tempfile::tempdir().unwrap();
    let app = app(base.path());
    app.scope(cache::put("greeting", "Hello", MINUTE)).await.unwrap();

    app.command("cache:clear")
        .await
        .assert_successful()
        .assert_error_output_contains("Application cache cleared successfully.");

    assert!(app.scope(cache::missing("greeting")).await.unwrap());
}

#[tokio::test]
async fn clearing_reaches_the_store_another_process_shares() {
    let base = tempfile::tempdir().unwrap();
    app(base.path())
        .scope(cache::put("greeting", "Hello", MINUTE))
        .await
        .unwrap();

    // A second application on the same directory, as `cargo run -- cache:clear` is.
    app(base.path()).command("cache:clear").await.assert_successful();

    assert!(app(base.path()).scope(cache::missing("greeting")).await.unwrap());
}

#[tokio::test]
async fn clearing_a_named_store_leaves_the_default() {
    let base = tempfile::tempdir().unwrap();
    let app = app(base.path());
    app.scope(async {
        cache::put("kept", &1, MINUTE).await.unwrap();
        cache::store(Driver::Array).put("cleared", &1, MINUTE).await.unwrap();
    })
    .await;

    app.command("cache:clear array").await.assert_successful();

    app.scope(async {
        assert!(cache::has("kept").await.unwrap());
        assert!(cache::store(Driver::Array).missing("cleared").await.unwrap());
    })
    .await;
}

#[tokio::test]
async fn unknown_stores_are_errors() {
    let base = tempfile::tempdir().unwrap();

    app(base.path())
        .command("cache:clear memcached")
        .await
        .assert_failed()
        .assert_error_output_contains(if cfg!(feature = "redis") {
            "`memcached` isn't one of: array, file, null, redis"
        } else {
            "`memcached` isn't one of: array, file, null"
        });
}

#[tokio::test]
async fn forgetting_removes_one_key() {
    let base = tempfile::tempdir().unwrap();
    let app = app(base.path());
    app.scope(async {
        cache::put("gone", &1, MINUTE).await.unwrap();
        cache::put("kept", &1, MINUTE).await.unwrap();
    })
    .await;

    app.command("cache:forget gone")
        .await
        .assert_successful()
        .assert_error_output_contains("The [gone] key has been removed from the cache.");

    app.scope(async {
        assert!(cache::missing("gone").await.unwrap());
        assert!(cache::has("kept").await.unwrap());
    })
    .await;
}

#[tokio::test]
async fn the_commands_are_listed() {
    let base = tempfile::tempdir().unwrap();

    app(base.path())
        .command("list")
        .await
        .assert_successful()
        .assert_output_contains("cache:clear")
        .assert_output_contains("cache:forget");
}
