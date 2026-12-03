use laravel::Application;
use laravel::config::Env;
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
use laravel::foundation::StartupError;
use laravel::http::{Request, header};
use laravel::testing::MakesHttpRequests;
use rstest::rstest;
use serde_json::json;
use tokio::sync::Notify;

use crate::support::TempDir;

/// Holds `/slow` requests after they've read the session, until the test releases them.
#[derive(Default)]
struct Gate {
    started: Notify,
    release: Notify,
}

fn application(driver: Driver, sessions: &TempDir) -> Application {
    let sessions = sessions.to_path_buf();

    Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = driver;
            config.session.files = sessions;
        })
        .with_services(|app| {
            app.instance(Gate::default());
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.post("/login", |request: Request| async move {
                    let session = request.session()?;
                    session.put("user", 7);
                    session.regenerate()?;
                    Ok::<_, laravel::Error>(session.id())
                });
                route.get("/show", |request: Request| async move {
                    Ok::<_, laravel::Error>(laravel::http::Json(
                        json!({ "user": request.session()?.get::<u64>("user") }),
                    ))
                });
                route.get("/slow", |request: Request| async move {
                    let gate = laravel::resolve::<Gate>().await?;
                    gate.started.notify_one();
                    gate.release.notified().await;
                    Ok::<_, laravel::Error>(request.session()?.id())
                });
                route.post(
                    "/logout",
                    |request: Request| async move { request.session()?.invalidate() },
                );
            });
        })
        .create()
}

#[rstest]
#[case::file(Driver::File)]
#[case::memory(Driver::Memory)]
#[tokio::test]
async fn a_request_in_flight_during_logout_does_not_store_the_session_again(#[case] driver: Driver) {
    let sessions = TempDir::new("session-stores");
    let app = application(driver, &sessions);
    let login = app.post("/login").await;
    app.get("/show")
        .with_cookies_from(&login)
        .await
        .assert_json(json!({ "user": 7 }));

    let gate = app.resolve::<Gate>().await;
    let (slow, ()) = tokio::join!(app.get("/slow").with_cookies_from(&login), async {
        gate.started.notified().await;
        app.post("/logout").with_cookies_from(&login).await.assert_ok();
        gate.release.notify_one();
    });

    assert_eq!(slow.text(), login.text());
    app.get("/show")
        .with_cookies_from(&slow)
        .await
        .assert_json(json!({ "user": null }));
}

#[rstest]
#[case::carriage_return("app\r")]
#[case::newline("app\n")]
#[case::space("my session")]
#[case::semicolon("a;b")]
#[case::equals("a=b")]
#[case::comma("a,b")]
#[case::non_ascii("café")]
#[case::whitespace_only(" ")]
fn invalid_session_cookie_names_stop_startup(#[case] name: &str) {
    let error = Application::configure()
        .replace_env(Env::from_iter([("SESSION_COOKIE", name)]))
        .try_create()
        .unwrap_err();

    let StartupError::Session(message) = error else {
        panic!("expected StartupError::Session, got {error:?}");
    };
    assert!(message.contains("session cookie name"), "{message}");
}

#[test]
fn empty_session_cookie_name_stops_startup() {
    let error = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.session.cookie = String::new();
        })
        .try_create()
        .unwrap_err();

    let StartupError::Session(message) = error else {
        panic!("expected StartupError::Session, got {error:?}");
    };
    assert!(message.contains("session cookie name"), "{message}");
}

#[rstest]
#[case::carriage_return("/app\r")]
#[case::newline("/app\n")]
#[case::tab("/app\t")]
#[case::semicolon("/; Domain=evil.com")]
#[case::non_ascii("/café")]
#[case::whitespace_only("   ")]
fn invalid_session_cookie_paths_stop_startup(#[case] path: &str) {
    let error = Application::configure()
        .replace_env(Env::from_iter([("SESSION_PATH", path)]))
        .try_create()
        .unwrap_err();

    let StartupError::Session(message) = error else {
        panic!("expected StartupError::Session, got {error:?}");
    };
    assert!(message.contains("session cookie path"), "{message}");
}

#[test]
fn empty_session_cookie_path_stops_startup() {
    let error = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.session.path = String::new();
        })
        .try_create()
        .unwrap_err();

    let StartupError::Session(message) = error else {
        panic!("expected StartupError::Session, got {error:?}");
    };
    assert!(message.contains("session cookie path"), "{message}");
}

#[rstest]
#[case::carriage_return("example.com\r")]
#[case::newline("example.com\n")]
#[case::semicolon("example.com; Secure")]
#[case::space("example.com bad")]
#[case::non_ascii("exämple.com")]
#[case::whitespace_only("   ")]
fn invalid_session_cookie_domains_stop_startup(#[case] domain: &str) {
    let error = Application::configure()
        .replace_env(Env::from_iter([("SESSION_DOMAIN", domain)]))
        .try_create()
        .unwrap_err();

    let StartupError::Session(message) = error else {
        panic!("expected StartupError::Session, got {error:?}");
    };
    assert!(message.contains("session cookie domain"), "{message}");
}

#[test]
fn empty_session_cookie_domain_stops_startup() {
    let error = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.session.domain = Some(String::new());
        })
        .try_create()
        .unwrap_err();

    let StartupError::Session(message) = error else {
        panic!("expected StartupError::Session, got {error:?}");
    };
    assert!(message.contains("session cookie domain"), "{message}");
}

#[tokio::test]
async fn valid_session_cookie_settings_boot_and_send_set_cookie() {
    let key = Encrypter::generate_key(Cipher::Aes256Cbc);

    let custom = Application::configure()
        .replace_env(Env::from_iter([
            ("APP_KEY", key.as_str()),
            ("SESSION_DRIVER", "memory"),
            ("SESSION_COOKIE", "my_app-session"),
            ("SESSION_PATH", "/app"),
            ("SESSION_DOMAIN", ".example.com"),
        ]))
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/", || async { "ok" });
            });
        })
        .create();

    let response = custom.get("/").await;
    response.assert_ok();
    let set_cookie = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with("my_app-session="))
        .expect("the session cookie is sent");
    assert!(set_cookie.contains("; Path=/app; Domain=example.com"), "{set_cookie}");

    let blank_domain = Application::configure()
        .replace_env(Env::from_iter([
            ("APP_KEY", key.as_str()),
            ("SESSION_DRIVER", "memory"),
            ("SESSION_DOMAIN", ""),
        ]))
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/", || async { "ok" });
            });
        })
        .create();

    let response = blank_domain.get("/").await;
    response.assert_ok();
    let set_cookie = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with("laravel_session="))
        .expect("the default session cookie is sent");
    assert!(!set_cookie.contains("; Domain="), "{set_cookie}");
}
