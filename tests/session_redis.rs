//! The Redis session driver, against the server in `LARAVEL_TEST_REDIS_URL`.

use laravel::Application;
use laravel::config::Env;
use laravel::config::redis::ConnectionConfig;
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
use laravel::http::Request;
use laravel::redis::{Commands, RedisManager, client};
use laravel::testing::MakesHttpRequests;
use serde_json::json;
use tokio::sync::Notify;

use crate::support::redis::{key, server};

/// Holds `/slow` requests after they've read the session, until the test releases them.
#[derive(Default)]
struct Gate {
    started: Notify,
    release: Notify,
}

fn application(prefix: &str) -> Application {
    application_under(prefix, None)
}

/// An application like [`application`]'s, whose Redis connections add `global:` to every key, and whose
/// `sessions` connection adds `sessions_prefix` instead, when there is one.
fn application_under(prefix: &str, sessions_prefix: Option<&str>) -> Application {
    let (url, prefix, sessions_prefix) = (server(), prefix.to_owned(), sessions_prefix.map(str::to_owned));

    Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.cache.prefix = prefix;
            let mut sessions = ConnectionConfig::new(url.clone()).database(14);
            if let Some(sessions_prefix) = &sessions_prefix {
                config.redis.prefix = "global:".into();
                sessions = sessions.prefix(sessions_prefix.as_str());
            }
            config
                .redis
                .add_connection("default", ConnectionConfig::new(url).database(15));
            config.redis.add_connection("sessions", sessions);
            config.session.driver = Driver::Redis;
            config.session.connection = Some("sessions".into());
        })
        .with_services(|app| {
            app.instance(Gate::default());
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                #[derive(serde::Deserialize, laravel::validation::Validate)]
                struct Remembered {
                    #[serde(default)]
                    name: String,
                }
                route.post("/remember", |request: Request| async move {
                    let session = request.session()?;
                    session.put("name", request.parse::<Remembered>()?.name);
                    Ok::<_, laravel::Error>(session.id())
                });
                route.get("/show", |request: Request| async move {
                    Ok::<_, laravel::Error>(laravel::http::Json(json!({
                        "id": request.session()?.id(),
                        "name": request.session()?.get::<String>("name"),
                    })))
                });
                route.get("/slow", |request: Request| async move {
                    let gate = laravel::resolve::<Gate>().await?;
                    gate.started.notify_one();
                    gate.release.notified().await;
                    Ok::<_, laravel::Error>(request.session()?.id())
                });
                route.post("/login", |request: Request| async move {
                    let session = request.session()?;
                    session.regenerate()?;
                    Ok::<_, laravel::Error>(session.id())
                });
                route.post("/logout", |request: Request| async move {
                    let session = request.session()?;
                    session.invalidate()?;
                    Ok::<_, laravel::Error>(session.id())
                });
            });
        })
        .create()
}

#[tokio::test]
#[ignore = "requires LARAVEL_TEST_REDIS_URL pointing to a disposable Redis server"]
async fn sessions_are_kept_on_the_session_connection_for_their_lifetime() -> laravel::Result<()> {
    let prefix = key("sessions");
    let app = application(&prefix);
    let redis = app.resolve::<RedisManager>().await;
    let (mut sessions, mut default) = (redis.connection("sessions")?, redis.connection("default")?);

    let first = app.post("/remember").json(json!({ "name": "Taylor" })).await;
    let id = first.text();
    let stored = format!("{prefix}{id}");

    app.get("/show")
        .with_cookies_from(&first)
        .await
        .assert_json(json!({ "id": id, "name": "Taylor" }));
    assert!(sessions.exists(stored.as_str()).await?);
    assert!(!default.exists(stored.as_str()).await?);
    let expires_in: i64 = client::cmd("PTTL")
        .arg(stored.as_str())
        .query_async(&mut sessions)
        .await?;
    assert!(
        (119 * 60 * 1000..=120 * 60 * 1000).contains(&expires_in),
        "{expires_in}"
    );

    let login = app.post("/login").with_cookies_from(&first).await;
    let login_id = login.text();
    assert_ne!(login_id, id);
    assert!(
        !sessions.exists(stored.as_str()).await?,
        "regenerating destroys the old ID's session"
    );
    app.get("/show")
        .with_cookies_from(&login)
        .await
        .assert_json(json!({ "id": login_id, "name": "Taylor" }));

    let gate = app.resolve::<Gate>().await;
    let (_, new_id) = tokio::join!(app.get("/slow").with_cookies_from(&login), async {
        gate.started.notified().await;
        let new_id = app.post("/logout").with_cookies_from(&login).await.text();
        gate.release.notify_one();
        new_id
    });
    assert_ne!(new_id, login_id);
    assert!(
        !sessions.exists(format!("{prefix}{login_id}").as_str()).await?,
        "a request in flight during logout doesn't store the invalidated session again"
    );
    app.get("/show")
        .with_cookies_from(&first)
        .await
        .assert_json(json!({ "id": id, "name": null }));

    Ok(())
}

#[tokio::test]
#[ignore = "requires LARAVEL_TEST_REDIS_URL pointing to a disposable Redis server"]
async fn sessions_are_kept_under_the_session_connections_own_redis_prefix() -> laravel::Result<()> {
    let (prefix, sessions_prefix) = (key("sessions"), format!("{}:", key("redis")));
    let app = application_under(&prefix, Some(&sessions_prefix));
    let mut raw = RedisManager::new(&{
        let mut config = laravel::config::redis::Redis::default();
        config.add_connection("raw", ConnectionConfig::new(server()).database(14));
        config
    })
    .connection("raw")?;

    let first = app.post("/remember").json(json!({ "name": "Taylor" })).await;
    let id = first.text();
    app.get("/show")
        .with_cookies_from(&first)
        .await
        .assert_json(json!({ "id": id, "name": "Taylor" }));

    let sessions = app.resolve::<RedisManager>().await.connection("sessions")?;
    assert_eq!(
        sessions.prefix(),
        sessions_prefix,
        "the connection's own prefix replaces the global one"
    );
    assert!(raw.exists(format!("{sessions_prefix}{prefix}{id}").as_str()).await?);
    assert!(!raw.exists(format!("global:{prefix}{id}").as_str()).await?);
    assert!(!raw.exists(format!("{prefix}{id}").as_str()).await?);

    let _logout = app.post("/logout").with_cookies_from(&first).await;
    assert!(!raw.exists(format!("{sessions_prefix}{prefix}{id}").as_str()).await?);

    Ok(())
}
