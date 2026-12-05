use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
use laravel::routing::Route;
use laravel::session::{Identity, MemoryStore, Session, SessionStore, Write};
use laravel::testing::{MakesHttpRequests, TestResponse};
use laravel::time::ToSpan;
use rstest::rstest;
use tokio::sync::Notify;

/// Holds `/slow` requests after they've read the session, until the test releases them.
#[derive(Default)]
struct Gate {
    started: Notify,
    release: Notify,
}

/// A memory store that can't write a session holding `broken`.
#[derive(Default)]
struct BreakableStore(MemoryStore);

impl SessionStore for BreakableStore {
    async fn read(&self, id: &str, lifetime: Duration) -> laravel::Result<Option<String>> {
        self.0.read(id, lifetime).await
    }

    async fn write(
        &self,
        id: &str,
        payload: String,
        lifetime: Duration,
        identity: &Identity,
        write: Write,
    ) -> laravel::Result<()> {
        if payload.contains("broken") {
            return Err(laravel::Error::msg("the session store is down"));
        }

        self.0.write(id, payload, lifetime, identity, write).await
    }

    async fn destroy(&self, id: &str) -> laravel::Result<()> {
        self.0.destroy(id).await
    }
}

#[derive(Clone, Copy)]
enum Blocking {
    /// No route blocks its session.
    None,
    /// The routes call `block` with this wait, in seconds.
    Routes(i64),
    /// `SESSION_BLOCK` blocks every route.
    Everywhere,
}

fn application(driver: Driver, blocking: Blocking) -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = driver;
            config.session.block = matches!(blocking, Blocking::Everywhere);
        })
        .with_services(|app| {
            app.instance(Gate::default());
            app.sessions()
                .extend("breakable", |_| async { Ok(BreakableStore::default()) });
        })
        .with_routing(move |routing, _| {
            routing.web(move |route| {
                let block = |route: &mut Route| {
                    if let Blocking::Routes(wait) = blocking {
                        route.block(10.seconds(), wait.seconds());
                    }
                };

                block(route.get("/slow", |session: Session| async move {
                    let gate = laravel::resolve::<Gate>().await?;
                    gate.started.notify_one();
                    gate.release.notified().await;
                    Ok::<_, laravel::Error>(session.id())
                }));
                block(route.get("/save", |session: Session| async move {
                    session.flash("status", "Saved");
                }));
                block(route.get("/break", |session: Session| async move {
                    session.put("broken", true);
                }));
                route.get("/status", |session: Session| async move {
                    format!("{:?}", session.get::<String>("status"))
                });
            });
        })
        .create()
}

fn breakable() -> Driver {
    Driver::Custom("breakable".to_owned())
}

/// Send `/save` while `/slow` holds the session, and say whether `/save` finished before `/slow`
/// let go of it.
async fn save_during_slow(app: &Application, visit: &TestResponse) -> (TestResponse, bool) {
    let gate = app.resolve::<Gate>().await;
    let (slow, (save, finished_first)) = tokio::join!(app.get("/slow").with_cookies_from(visit), async {
        gate.started.notified().await;
        let mut save = app.get("/save").with_cookies_from(visit).into_future();
        let early = tokio::time::timeout(Duration::from_millis(500), &mut save).await.ok();
        gate.release.notify_one();

        match early {
            Some(save) => (save, true),
            None => (save.await, false),
        }
    });
    slow.assert_ok();

    (save, finished_first)
}

#[rstest]
#[case::blocked_routes(Blocking::Routes(10))]
#[case::session_block(Blocking::Everywhere)]
#[tokio::test]
async fn blocked_requests_of_one_session_run_one_at_a_time(#[case] blocking: Blocking) {
    let app = application(breakable(), blocking);
    let visit = app.get("/status").await;

    let (save, finished_first) = save_during_slow(&app, &visit).await;

    assert!(!finished_first, "`/save` waits until `/slow` saves the session");
    save.assert_ok();
    app.get("/status")
        .with_cookies_from(&visit)
        .await
        .assert_see(r#"Some("Saved")"#);
}

#[rstest]
#[case::unblocked_routes(breakable(), Blocking::None)]
#[case::cookie_sessions(Driver::Cookie, Blocking::Routes(10))]
#[tokio::test]
async fn other_requests_of_one_session_run_at_the_same_time(#[case] driver: Driver, #[case] blocking: Blocking) {
    let app = application(driver, blocking);
    let visit = app.get("/status").await;

    let (save, finished_first) = save_during_slow(&app, &visit).await;

    assert!(finished_first, "`/save` doesn't wait for `/slow`");
    save.assert_ok();
}

#[tokio::test]
async fn a_request_that_waits_too_long_for_its_session_is_locked() {
    let app = application(breakable(), Blocking::Routes(0));
    let visit = app.get("/status").await;

    let (save, finished_first) = save_during_slow(&app, &visit).await;

    assert!(finished_first);
    save.assert_status(423);
    app.get("/status").with_cookies_from(&visit).await.assert_see("None");
}

#[tokio::test]
async fn a_request_that_fails_to_save_its_session_releases_the_lock() {
    let app = application(breakable(), Blocking::Routes(0));
    let visit = app.get("/status").await;

    app.get("/break").with_cookies_from(&visit).await.assert_server_error();

    // Without waiting, `/save` gets the lock only if `/break` released it...
    app.get("/save").with_cookies_from(&visit).await.assert_ok();
}
