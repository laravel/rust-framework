use std::sync::atomic::{AtomicUsize, Ordering};

use laravel::Application;
use laravel::config::Env;
use laravel::config::session::Driver;
use laravel::container::Registrar;
use laravel::context::Context;
use laravel::crypt::{Cipher, Encrypter};
use laravel::foundation::ServiceProvider;
use laravel::http::Json;
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use serde_json::{Value, json};

#[derive(Default)]
struct Teams {
    lookups: AtomicUsize,
}

impl Teams {
    async fn name(&self, id: u64) -> String {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        tokio::task::yield_now().await;
        format!("Team {id}")
    }
}

struct TeamsProvider;

impl ServiceProvider for TeamsProvider {
    fn register(&self, app: &mut Registrar) {
        app.instance(Teams::default());
    }
}

async fn current_team() -> String {
    laravel::once(|| async { laravel::resolve::<Teams>().await.unwrap().name(1).await }).await
}

async fn team(id: u64) -> String {
    laravel::once_for(id, |id| async move {
        laravel::resolve::<Teams>().await.unwrap().name(id).await
    })
    .await
}

async fn lookups() -> usize {
    laravel::resolve::<Teams>()
        .await
        .unwrap()
        .lookups
        .load(Ordering::SeqCst)
}

async fn teams() -> Json<Value> {
    let before = lookups().await;
    let (first, second) = tokio::join!(current_team(), current_team());
    let others = [team(2).await, team(3).await, team(2).await];

    Json(json!({
        "teams": [first, second, current_team().await],
        "others": others,
        "lookups": lookups().await - before,
    }))
}

async fn spawned() -> laravel::Result<String> {
    let context = Context::current().expect("handling a request");

    let url = tokio::spawn(context.scope(async { laravel::url::route(teams, ()) }))
        .await
        .expect("the task ran")?;

    Ok(url)
}

fn app() -> Application {
    app_with(Env::from_process())
}

fn app_with(env: Env) -> Application {
    Application::configure()
        .replace_env(env)
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_providers(|providers| {
            providers.add(TeamsProvider);
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/teams", teams);
                route.get("/spawned", spawned);
                route.get("/unscoped", || async {
                    tokio::spawn(async { laravel::url::to("/") }).await.unwrap()
                });
            });
        })
        .create()
}

#[tokio::test]
async fn once_computes_a_value_once_per_request_and_key() {
    app().get("/teams").await.assert_json(json!({
        "teams": ["Team 1", "Team 1", "Team 1"],
        "others": ["Team 2", "Team 3", "Team 2"],
        "lookups": 3,
    }));
}

#[tokio::test]
async fn once_computes_again_for_the_next_request() {
    let app = app();

    app.get("/teams").await.assert_json_path("lookups", 3);
    app.get("/teams").await.assert_json_path("lookups", 3);
}

#[tokio::test]
async fn spawned_tasks_take_the_context_along() {
    app().get("/spawned").await.assert_see("http://localhost/teams");
}

#[tokio::test]
async fn spawned_tasks_have_no_context_by_default() {
    app().get("/unscoped").await.assert_internal_server_error();
}

fn scoped_app() -> Application {
    app_with(Env::from_iter([("APP_URL", "https://example.com")]))
}

#[tokio::test]
async fn helpers_work_in_an_application_scope() {
    let (team, url) = scoped_app()
        .scope(async || (current_team().await, laravel::url::route(teams, ()).expect("a route")))
        .await;

    assert_eq!(team, "Team 1");
    assert_eq!(url, "https://example.com/teams");
}

#[tokio::test]
async fn once_computes_a_value_once_per_scope() {
    let app = scoped_app();

    let saved = app
        .scope(async || {
            let before = lookups().await;
            let (first, second) = tokio::join!(current_team(), current_team());
            assert_eq!((first.as_str(), second.as_str()), ("Team 1", "Team 1"));
            current_team().await;

            lookups().await - before
        })
        .await;
    let next = app.scope(async || (current_team().await, lookups().await)).await;

    assert_eq!(saved, 1);
    assert_eq!(next, ("Team 1".to_owned(), 2));
}

#[test]
#[should_panic(expected = "`laravel::url::to()` can only be used inside the application")]
fn helpers_need_the_application() {
    let _ = laravel::url::to("/");
}

#[tokio::test]
async fn urls_pass_through_and_lose_trailing_slashes() {
    let app = Application::configure()
        .replace_env(Env::from_iter([("APP_URL", "https://example.com")]))
        .create();

    let urls = app
        .scope(async || {
            [
                laravel::url::to("/"),
                laravel::url::to("/users/"),
                laravel::url::to("users?page=2"),
                laravel::url::to("https://laravel.com/docs"),
                laravel::url::to("mailto:taylor@laravel.com"),
                laravel::url::to("#top"),
            ]
        })
        .await;

    assert_eq!(
        urls,
        [
            "https://example.com",
            "https://example.com/users",
            "https://example.com/users?page=2",
            "https://laravel.com/docs",
            "mailto:taylor@laravel.com",
            "#top",
        ]
    );
}

#[tokio::test]
async fn detached_context_drops_request_state_values_and_once_memos() {
    let app = Application::configure()
        .replace_env(Env::from_iter([("APP_URL", "https://example.com")]))
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_providers(|providers| {
            providers.add(TeamsProvider);
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/detach", || async {
                    laravel::context::add("tenant", "acme");
                    laravel::context::add_hidden("secret", "hidden");
                    let _ = current_team().await;
                    let before_lookups = lookups().await;

                    let current = Context::current().expect("handling a request");
                    assert!(current.is_request());

                    let detached = current.detached();
                    assert!(!detached.is_request());

                    let (is_request, tenant, secret, team, after_lookups, url) = tokio::spawn(detached.scope(async {
                        let is_request = Context::current().expect("detached").is_request();
                        let tenant: Option<String> = laravel::context::get("tenant");
                        let secret: Option<String> = laravel::context::get_hidden("secret");
                        laravel::context::add("detached_only", "yes");
                        let team = current_team().await;
                        let after_lookups = lookups().await;
                        let url = laravel::url::to("/users");

                        (is_request, tenant, secret, team, after_lookups, url)
                    }))
                    .await
                    .expect("detached task ran");

                    assert_eq!(laravel::context::get::<String>("tenant").as_deref(), Some("acme"));
                    assert_eq!(laravel::context::get::<String>("detached_only"), None);

                    Json(json!({
                        "is_request": is_request,
                        "tenant": tenant,
                        "secret": secret,
                        "team": team,
                        "recomputed": after_lookups > before_lookups,
                        "url": url,
                    }))
                });
            });
        })
        .create();

    app.get("/detach").await.assert_ok().assert_json(json!({
        "is_request": false,
        "tenant": Value::Null,
        "secret": Value::Null,
        "team": "Team 1",
        "recomputed": true,
        "url": "https://example.com/users",
    }));
}

#[tokio::test]
async fn detached_context_outlives_the_request_handler() {
    use std::sync::{Arc, Mutex};
    use tokio::sync::Notify;

    let release = Arc::new(Notify::new());
    let done = Arc::new(Notify::new());
    let result = Arc::new(Mutex::new(None));

    let app = Application::configure()
        .replace_env(Env::from_iter([("APP_URL", "https://example.com")]))
        .with_providers(|providers| {
            providers.add(TeamsProvider);
        })
        .with_routing({
            let release = Arc::clone(&release);
            let done = Arc::clone(&done);
            let result = Arc::clone(&result);
            move |routing, _| {
                routing.routes(move |route: &mut Router| {
                    route.get("/outlive", move || {
                        let release = Arc::clone(&release);
                        let done = Arc::clone(&done);
                        let result = Arc::clone(&result);
                        async move {
                            let detached = Context::current().expect("handling a request").detached();
                            tokio::spawn(detached.scope(async move {
                                release.notified().await;
                                let is_request = Context::current().expect("detached").is_request();
                                let team = current_team().await;
                                let url = laravel::url::to("/after");
                                *result.lock().unwrap() = Some((is_request, team, url));
                                done.notify_one();
                            }));
                            "started"
                        }
                    });
                });
            }
        })
        .create();

    app.get("/outlive").await.assert_ok().assert_see("started");
    release.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(5), done.notified())
        .await
        .expect("detached task completed after request");

    assert_eq!(
        *result.lock().unwrap(),
        Some((false, "Team 1".to_owned(), "https://example.com/after".to_owned()))
    );
}

#[cfg(feature = "database-sqlite")]
#[tokio::test]
async fn detached_context_drops_open_database_transaction_and_default_connection() -> laravel::Result<()> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use laravel::config::database::ConnectionConfig;
    use laravel::db;

    let dir = tempfile::tempdir().unwrap();
    let primary = dir.path().join("primary.sqlite");
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.database.default = "primary".to_owned();
            config.database.add_connection(
                "primary",
                ConnectionConfig::new(format!("sqlite://{}?mode=rwc", primary.display())).max_connections(2),
            );
            config
                .database
                .add_connection("reporting", ConnectionConfig::new("sqlite::memory:"));
        })
        .create();

    app.scope(async || -> laravel::Result<()> {
        db::query!("CREATE TABLE items (id INTEGER PRIMARY KEY)")
            .statement()
            .await?;

        db::using_connection("reporting", async {
            assert_eq!(db::default_connection()?.name(), "reporting");
            let detached = Context::current().expect("in scope").detached();
            let detached_connection = detached
                .scope(async { db::default_connection().map(|connection| connection.name().to_owned()) })
                .await?;
            assert_eq!(detached_connection, "primary");
            Ok::<_, laravel::Error>(())
        })
        .await?;

        let callback_ran_immediately = Arc::new(AtomicBool::new(false));
        let rolled_back: laravel::Result<()> = db::transaction({
            let callback_ran_immediately = Arc::clone(&callback_ran_immediately);
            async move |_| {
                db::query!("INSERT INTO items (id) VALUES (1)").insert().await?;
                assert_eq!(db::query!("SELECT COUNT(*) FROM items").scalar::<i64>().await?, Some(1));

                // Even on the same task, a detached context runs outside the open transaction...
                let detached = Context::current().expect("in transaction").detached();
                let (seen_outside, ran_before_rollback) = detached
                    .scope(async {
                        let seen = db::query!("SELECT COUNT(*) FROM items").scalar::<i64>().await?;
                        let flag = Arc::clone(&callback_ran_immediately);
                        db::after_commit(move || async move {
                            flag.store(true, Ordering::SeqCst);
                            Ok(())
                        })
                        .await?;
                        Ok::<_, laravel::Error>((seen, callback_ran_immediately.load(Ordering::SeqCst)))
                    })
                    .await?;

                assert_eq!(seen_outside, Some(0));
                assert!(ran_before_rollback);

                Err(laravel::abort_with(500, "roll back outer transaction"))
            }
        })
        .await;

        assert!(rolled_back.is_err());
        assert!(callback_ran_immediately.load(Ordering::SeqCst));
        Ok(())
    })
    .await
}
