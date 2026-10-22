//! The database session driver, on SQLite, and on PostgreSQL and MySQL when they're available.

use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::config::database::ConnectionConfig;
use laravel::config::session::{Driver, Lottery};
use laravel::crypt::{Cipher, Encrypter};
use laravel::db::{self, AnyConnection, DatabaseManager};
use laravel::http::Request;
use laravel::testing::MakesHttpRequests;
use serde_json::json;

use crate::support::TempDir;

const TABLE: &str = "omega_sessions";

fn create_table(connection: &AnyConnection) -> String {
    let payload = match connection.driver() {
        db::Driver::MySql => "MEDIUMTEXT",
        _ => "TEXT",
    };

    format!(
        "CREATE TABLE {TABLE} (id VARCHAR(255) NOT NULL PRIMARY KEY, user_id BIGINT NULL, \
         ip_address VARCHAR(45) NULL, user_agent TEXT NULL, payload {payload} NOT NULL, \
         last_activity BIGINT NOT NULL)"
    )
}

/// An application keeping sessions in the `sessions` connection's `omega_sessions` table, with a fresh
/// table. Its default connection is an empty in-memory database, so only the configured connection works.
async fn application(connection: ConnectionConfig, lottery: Lottery) -> laravel::Result<Application> {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.database.default = "app".into();
            config
                .database
                .add_connection("app", ConnectionConfig::new("sqlite::memory:"));
            config.database.add_connection("sessions", connection);
            config.session.driver = Driver::Database;
            config.session.connection = Some("sessions".into());
            config.session.table = TABLE.into();
            config.session.lottery = lottery;
        })
        .with_middleware(|middleware, _| {
            middleware.trust_proxies(["10.0.0.0/8"]);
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
        .create();

    let connection = sessions(&app).await?;
    connection
        .query(db::sqlx::AssertSqlSafe(format!("DROP TABLE IF EXISTS {TABLE}")))
        .statement()
        .await?;
    connection
        .query(db::sqlx::AssertSqlSafe(create_table(&connection)))
        .statement()
        .await?;

    Ok(app)
}

async fn sessions(app: &Application) -> laravel::Result<AnyConnection> {
    app.resolve::<DatabaseManager>().await.connection("sessions")
}

fn sqlite(directory: &TempDir) -> ConnectionConfig {
    ConnectionConfig::new(format!(
        "sqlite://{}?mode=rwc",
        directory.join("sessions.sqlite").display()
    ))
}

const NEVER: Lottery = Lottery { wins: 0, out_of: 1 };
const ALWAYS: Lottery = Lottery { wins: 1, out_of: 1 };

/// The stored rows' IDs and last activity, by ID.
async fn rows(app: &Application) -> laravel::Result<Vec<(String, i64)>> {
    let rows = sessions(app)
        .await?
        .query(db::sqlx::AssertSqlSafe(format!(
            "SELECT id, last_activity FROM {TABLE} ORDER BY id"
        )))
        .select()
        .await?;

    rows.iter()
        .map(|row| Ok((row.try_get(0_usize)?, row.try_get(1_usize)?)))
        .collect()
}

/// The stored session's user ID, IP address and user agent.
async fn identity(app: &Application, id: &str) -> laravel::Result<(Option<i64>, Option<String>, Option<String>)> {
    let connection = sessions(app).await?;
    let placeholder = match connection.driver() {
        db::Driver::Postgres => "$1",
        _ => "?",
    };
    let row = connection
        .query(db::sqlx::AssertSqlSafe(format!(
            "SELECT user_id, ip_address, user_agent FROM {TABLE} WHERE id = {placeholder}"
        )))
        .bind(id)
        .select_one()
        .await?
        .expect("the session is stored");

    Ok((row.try_get(0_usize)?, row.try_get(1_usize)?, row.try_get(2_usize)?))
}

/// Each write keeps the latest request's client, as a trusted proxy reports it, and leaves the user alone.
async fn identity_contract(app: &Application) -> laravel::Result<()> {
    let first = app
        .post("/remember")
        .with_ip([10, 0, 0, 1])
        .header("x-forwarded-for", "203.0.113.7")
        .header("user-agent", "Mozilla/5.0 (Macintosh)")
        .json(json!({ "name": "Taylor" }))
        .await;
    let id = first.text();
    assert_eq!(
        identity(app, &id).await?,
        (None, Some("203.0.113.7".into()), Some("Mozilla/5.0 (Macintosh)".into()))
    );

    app.get("/show")
        .with_cookies_from(&first)
        .header("user-agent", &"é".repeat(600))
        .await;
    assert_eq!(
        identity(app, &id).await?,
        (None, Some("127.0.0.1".into()), Some("é".repeat(500)))
    );

    app.get("/show").with_cookies_from(&first).await;
    assert_eq!(identity(app, &id).await?, (None, Some("127.0.0.1".into()), None));
    Ok(())
}

/// The behavior every database the driver supports shares.
async fn session_contract(app: &Application) -> laravel::Result<()> {
    app.freeze_time();
    let first = app.post("/remember").json(json!({ "name": "Taylor" })).await;
    let id = first.text();

    app.get("/show")
        .with_cookies_from(&first)
        .await
        .assert_json(json!({ "id": id, "name": "Taylor" }));

    app.travel(Duration::from_secs(100 * 60));
    let second = app
        .post("/remember")
        .with_cookies_from(&first)
        .json(json!({ "name": "Abigail" }))
        .await;
    assert_eq!(second.text(), id, "the session keeps its ID");
    assert_eq!(rows(app).await?.len(), 1, "a session is updated in place");

    app.travel(Duration::from_secs(120 * 60));
    app.get("/show")
        .with_cookies_from(&second)
        .await
        .assert_json(json!({ "id": id, "name": "Abigail" }));

    app.travel(Duration::from_secs(120 * 60 + 1));
    app.get("/show")
        .with_cookies_from(&second)
        .await
        .assert_json(json!({ "id": id, "name": null }));

    let third = app
        .post("/remember")
        .with_cookies_from(&second)
        .json(json!({ "name": "Jess" }))
        .await;
    let login = app.post("/login").with_cookies_from(&third).await;
    let login_id = login.text();
    assert_ne!(login_id, id);
    assert_eq!(
        rows(app).await?.into_iter().map(|(id, _)| id).collect::<Vec<_>>(),
        std::slice::from_ref(&login_id),
        "regenerating destroys the old ID's session"
    );
    app.get("/show")
        .with_cookies_from(&login)
        .await
        .assert_json(json!({ "id": login_id, "name": "Jess" }));

    let new_id = app.post("/logout").with_cookies_from(&login).await.text();
    assert_ne!(new_id, login_id);
    assert_eq!(
        rows(app).await?.into_iter().map(|(id, _)| id).collect::<Vec<_>>(),
        [new_id]
    );
    app.get("/show")
        .with_cookies_from(&third)
        .await
        .assert_json(json!({ "id": id, "name": null }));

    identity_contract(app).await
}

#[tokio::test]
async fn sqlite_keeps_sessions_in_the_table() -> laravel::Result<()> {
    let directory = TempDir::new("session-sqlite");
    let app = application(sqlite(&directory), NEVER).await?;

    session_contract(&app).await
}

#[tokio::test]
async fn rows_hold_the_session_json_and_unix_last_activity() -> laravel::Result<()> {
    let directory = TempDir::new("session-sqlite-rows");
    let app = application(sqlite(&directory), NEVER).await?;
    app.travel_to("2026-10-12T12:00:00Z".parse::<laravel::time::Timestamp>()?);

    let id = app.post("/remember").json(json!({ "name": "Taylor" })).await.text();

    let row = sessions(&app)
        .await?
        .query(db::sqlx::AssertSqlSafe(format!(
            "SELECT id, payload, last_activity FROM {TABLE}"
        )))
        .select_one()
        .await?
        .expect("the session is stored");
    let payload: serde_json::Value = serde_json::from_str(&row.try_get::<String>(1_usize)?)?;

    assert_eq!(row.try_get::<String>(0_usize)?, id);
    assert_eq!(payload["name"], "Taylor");
    assert_eq!(row.try_get::<i64>(2_usize)?, 1_791_806_400);
    Ok(())
}

#[tokio::test]
async fn garbage_collection_deletes_only_expired_sessions() -> laravel::Result<()> {
    let directory = TempDir::new("session-sqlite-gc");
    let app = application(sqlite(&directory), ALWAYS).await?;
    app.freeze_time();

    app.post("/remember").json(json!({ "name": "Expired" })).await;
    app.travel(Duration::from_secs(60 * 60));
    let kept = app.post("/remember").json(json!({ "name": "Kept" })).await.text();
    app.travel(Duration::from_secs(60 * 60 + 1));

    let new = app.post("/remember").json(json!({ "name": "New" })).await.text();

    let mut expected = vec![kept, new];
    expected.sort();
    assert_eq!(
        rows(&app).await?.into_iter().map(|(id, _)| id).collect::<Vec<_>>(),
        expected
    );
    Ok(())
}

#[tokio::test]
async fn invalid_table_names_stop_startup_and_missing_tables_fail_requests() -> laravel::Result<()> {
    let directory = TempDir::new("session-sqlite-invalid");
    let connection = sqlite(&directory);
    let invalid = Application::configure()
        .replace_env(Env::from_iter([
            ("SESSION_DRIVER", "database"),
            ("SESSION_TABLE", "sessions; DROP TABLE users"),
        ]))
        .try_create()
        .unwrap_err();
    assert!(invalid.to_string().contains("must be letters, digits and underscores"));

    let app = Application::configure()
        .replace_env(Env::from_iter([("SESSION_DRIVER", "database")]))
        .with_config(move |config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.database.add_connection("sqlite", connection);
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/", || async { "home" });
            });
        })
        .create();

    app.get("/").await.assert_status(500);
    Ok(())
}

#[cfg(feature = "database-postgres")]
#[tokio::test]
#[ignore = "requires OMEGA_TEST_POSTGRES_URL pointing to a disposable database"]
async fn postgres_keeps_sessions_in_the_table() -> laravel::Result<()> {
    let url = std::env::var("OMEGA_TEST_POSTGRES_URL")?;
    let app = application(ConnectionConfig::new(url), NEVER).await?;

    session_contract(&app).await
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires OMEGA_TEST_MYSQL_URL pointing to a disposable database"]
async fn mysql_keeps_sessions_in_the_table() -> laravel::Result<()> {
    let url = std::env::var("OMEGA_TEST_MYSQL_URL")?;
    let app = application(ConnectionConfig::new(url), NEVER).await?;

    session_contract(&app).await
}
