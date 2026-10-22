//! The Redis session driver, against the server in `OMEGA_TEST_REDIS_URL`.

use laravel::Application;
use laravel::config::Env;
use laravel::config::redis::ConnectionConfig;
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
use laravel::http::Request;
use laravel::redis::{Commands, RedisManager, client};
use laravel::testing::MakesHttpRequests;
use serde_json::json;

use crate::redis::{key, server};

/// An application keeping sessions on the `sessions` connection, database 14, under a cache prefix of its own.
/// Its default connection is database 15, so only the configured connection works.
fn application(prefix: &str) -> Application {
    let (url, prefix) = (server(), prefix.to_owned());

    Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.cache.prefix = prefix;
            config
                .redis
                .add_connection("default", ConnectionConfig::new(url.clone()).database(15));
            config
                .redis
                .add_connection("sessions", ConnectionConfig::new(url).database(14));
            config.session.driver = Driver::Redis;
            config.session.connection = Some("sessions".into());
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.post("/remember", |request: Request| async move {
                    let session = request.session()?;
                    session.put("name", request.string("name").unwrap_or_default());
                    Ok::<_, laravel::Error>(session.id())
                });
                route.get("/show", |request: Request| async move {
                    Ok::<_, laravel::Error>(laravel::http::Json(json!({
                        "id": request.session()?.id(),
                        "name": request.session()?.get::<String>("name"),
                    })))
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
#[ignore = "requires OMEGA_TEST_REDIS_URL pointing to a disposable Redis server"]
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

    let new_id = app.post("/logout").with_cookies_from(&login).await.text();
    assert_ne!(new_id, login_id);
    assert!(
        !sessions.exists(format!("{prefix}{login_id}").as_str()).await?,
        "invalidating destroys the session"
    );
    app.get("/show")
        .with_cookies_from(&first)
        .await
        .assert_json(json!({ "id": id, "name": null }));

    Ok(())
}
