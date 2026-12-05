use std::time::Duration;

use laravel::Application;
use laravel::auth::{Authenticatable, Passwords, UserProvider};
use laravel::cache::CacheManager;
use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::hash::PasswordHash;
use laravel::prelude::*;
use laravel::testing::{MakesConsoleRequests, MakesHttpRequests};

use crate::support::on_each_database;

const TABLE: &str = "password_reset_tokens";
const EMAIL: &str = "taylor@example.com";

/// Taylor, whose ID is 7 and whose email is `taylor@example.com`, is the only user.
#[derive(Default)]
struct Users;

#[derive(Clone)]
struct User;

impl Authenticatable for User {
    type Id = u64;

    fn auth_id(&self) -> u64 {
        7
    }

    fn auth_password(&self) -> Option<&PasswordHash> {
        None
    }

    fn remember_token(&self) -> Option<&str> {
        None
    }
}

impl UserProvider for Users {
    type User = User;

    async fn find(&self, id: &u64) -> laravel::Result<Option<User>> {
        Ok((*id == 7).then_some(User))
    }

    async fn find_for_login(&self, email: &str) -> laravel::Result<Option<User>> {
        Ok((email == EMAIL).then_some(User))
    }

    async fn update_password(&self, _: &User, _: &PasswordHash) -> laravel::Result<()> {
        Ok(())
    }

    async fn update_remember_token(&self, _: &User, _: &str) -> laravel::Result<()> {
        Ok(())
    }
}

fn builder(connection: ConnectionConfig) -> laravel::foundation::ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(move |config, _| {
            config.database.default = "app".into();
            config.database.add_connection("app", connection);
        })
        .with_migrations(db::migrations!("tests/fixtures/migrations/password-reset"))
        .with_services(|app| {
            app.instance(Users);
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                // The token a link would carry, or `none` when no link is sent.
                route.post("/send", async |passwords: Passwords<User>| {
                    let mut sent = None;
                    passwords
                        .send_reset_link_with(EMAIL, async |_, token| {
                            sent = Some(token);
                            Ok(())
                        })
                        .await?;

                    Ok::<_, laravel::Error>(sent.unwrap_or_else(|| "none".to_owned()))
                });
                route.post("/send-and-fail", async |passwords: Passwords<User>| {
                    passwords
                        .send_reset_link_with(EMAIL, async |_, _| Err(laravel::abort_with(503, "The mail is down.")))
                        .await?;

                    Ok::<_, laravel::Error>("sent")
                });
                route.post(
                    "/validate/{token}",
                    async |passwords: Passwords<User>, Params(token): Params<String>| {
                        let valid = passwords.validate(EMAIL, &token).await?.is_some();

                        Ok::<_, laravel::Error>(valid.to_string())
                    },
                );
                route.post(
                    "/reset/{token}",
                    async |passwords: Passwords<User>, Params(token): Params<String>| {
                        let reset = passwords.reset(EMAIL, &token, &"new-password".into()).await.is_ok();

                        Ok::<_, laravel::Error>(reset.to_string())
                    },
                );
            });
        })
}

/// Tokens last 30 minutes and a new link waits 5, so the tests show the configuration is read.
fn app(connection: ConnectionConfig) -> Application {
    builder(connection)
        .with_auth(|auth, _| {
            auth.session::<Users>();
            auth.passwords()
                .database()
                .lifetime(Duration::from_secs(30 * 60))
                .resend_window(Duration::from_secs(5 * 60));
        })
        .create()
}

async fn migrated(app: Application) -> Application {
    app.command("migrate").await.assert_successful();

    app
}

async fn send(app: &Application) -> String {
    app.post("/send").await.text()
}

async fn valid(app: &Application, token: &str) -> bool {
    app.post(format!("/validate/{token}")).await.text() == "true"
}

async fn rows(app: &Application, table: &str) -> laravel::Result<Vec<(String, String)>> {
    app.scope(async || {
        db::table(table)
            .select(["email", "token"])
            .get::<(String, String)>()
            .await
    })
    .await
}

async fn tokens_survive_clearing_the_cache(app: Application) -> laravel::Result<()> {
    let app = migrated(app).await;
    app.freeze_time();

    let token = send(&app).await;
    assert_ne!(token, "none");
    let stored = rows(&app, TABLE).await?;
    assert_eq!(stored.len(), 1, "one row per email");
    assert_eq!(stored[0].0, EMAIL);
    assert_ne!(stored[0].1, token, "the table keeps a hash, not the token");

    app.scope(async || app.resolve::<CacheManager>().await.default_store()?.flush().await)
        .await?;

    assert!(valid(&app, &token).await, "clearing the cache keeps the token");
    assert!(!valid(&app, "another-token").await);
    assert_eq!(app.post(format!("/reset/{token}")).await.text(), "true");
    assert!(rows(&app, TABLE).await?.is_empty(), "a reset deletes the token");
    assert_eq!(
        app.post(format!("/reset/{token}")).await.text(),
        "false",
        "a token works once"
    );
    Ok(())
}

async fn a_new_link_waits_for_the_resend_window_and_replaces_the_row(app: Application) -> laravel::Result<()> {
    let app = migrated(app).await;
    app.freeze_time();

    let first = send(&app).await;
    app.travel(Duration::from_secs(4 * 60));
    assert_eq!(send(&app).await, "none", "no link within the window");

    app.travel(Duration::from_secs(90));
    let second = send(&app).await;
    assert_ne!(second, "none");
    assert_ne!(second, first);
    assert_eq!(rows(&app, TABLE).await?.len(), 1, "the new link replaces the row");
    assert!(!valid(&app, &first).await, "only the newest link works");
    assert!(valid(&app, &second).await);
    Ok(())
}

async fn links_expire_after_the_configured_lifetime(app: Application) -> laravel::Result<()> {
    let app = migrated(app).await;
    app.freeze_time();

    let token = send(&app).await;
    app.travel(Duration::from_secs(29 * 60));
    assert!(valid(&app, &token).await, "29 minutes is inside 30");

    app.travel(Duration::from_secs(2 * 60));
    assert!(!valid(&app, &token).await, "31 minutes is past 30");
    assert_eq!(app.post(format!("/reset/{token}")).await.text(), "false");

    let again = send(&app).await;
    assert_ne!(again, "none", "an expired token doesn't throttle a new link");
    assert_eq!(rows(&app, TABLE).await?.len(), 1);
    assert!(valid(&app, &again).await);
    Ok(())
}

async fn a_link_that_fails_to_send_leaves_no_row(app: Application) -> laravel::Result<()> {
    let app = migrated(app).await;
    app.freeze_time();

    app.post("/send-and-fail").await.assert_status(503);
    assert!(rows(&app, TABLE).await?.is_empty());
    assert_ne!(send(&app).await, "none", "the user can ask again right away");
    Ok(())
}

on_each_database! {
    tokens_survive_clearing_the_cache => "laravel_reset_cache_clear",
    a_new_link_waits_for_the_resend_window_and_replaces_the_row => "laravel_reset_resend",
    links_expire_after_the_configured_lifetime => "laravel_reset_lifetime",
    a_link_that_fails_to_send_leaves_no_row => "laravel_reset_unsent",
}

#[tokio::test]
async fn the_database_driver_uses_the_named_table_and_connection() -> laravel::Result<()> {
    let app = builder(ConnectionConfig::new("sqlite::memory:"))
        .with_config(|config, _| {
            let mut tokens = ConnectionConfig::new("sqlite::memory:");
            tokens.max_connections = 1;
            config.database.add_connection("tokens", tokens);
        })
        .with_auth(|auth, _| {
            auth.session::<Users>();
            auth.passwords().database().connection("tokens").table("reset_tokens");
        })
        .create();
    app.scope(async || {
        db::connection("tokens")?
            .schema()
            .create("reset_tokens", |table| {
                table.string("email").primary();
                table.string("token");
                table.timestamp("created_at").nullable();
            })
            .await
    })
    .await?;

    assert_ne!(send(&app).await, "none");

    let on_tokens = app
        .scope(async || db::connection("tokens")?.table("reset_tokens").count().await)
        .await?;
    assert_eq!(on_tokens, 1, "the row is in the named table on the named connection");
    Ok(())
}

#[tokio::test]
async fn an_unsafe_table_name_is_an_error() -> laravel::Result<()> {
    let app = builder(ConnectionConfig::new("sqlite::memory:"))
        .with_auth(|auth, _| {
            auth.session::<Users>();
            auth.passwords().database().table("tokens; DROP TABLE users");
        })
        .create();

    app.post("/send").await.assert_internal_server_error();
    Ok(())
}
