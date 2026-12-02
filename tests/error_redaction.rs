//! Errors that `Errors::redact` replaces reach the reporters and the log as the replacement, and
//! the response still renders the original.

use std::sync::{Arc, Mutex};

use laravel::Application;
use laravel::config::Env;
use laravel::crypt::{Cipher, Encrypter};
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;

fn app(reported: Arc<Mutex<Vec<String>>>) -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
        })
        .with_errors(move |errors, _| {
            errors
                .redact(|error| {
                    error
                        .downcast_ref::<std::io::Error>()
                        .map(|_| laravel::Error::msg("The database refused the connection."))
                })
                .report_all(move |error| reported.lock().unwrap().push(error.to_string()));
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/database", || async {
                    Err::<&str, _>(laravel::Error::from(std::io::Error::other(
                        "password authentication failed for user \"secret_role\"",
                    )))
                });
            });
        })
        .create()
}

#[tokio::test]
async fn reporters_receive_the_redacted_error_and_never_the_original() {
    let reported = Arc::new(Mutex::new(Vec::new()));
    let app = app(Arc::clone(&reported));

    app.get("/database").await.assert_status(500);

    let reported = reported.lock().unwrap();
    assert_eq!(*reported, ["The database refused the connection."]);
    assert!(!reported.iter().any(|line| line.contains("secret_role")));
}

#[tokio::test]
async fn unredacted_errors_are_reported_as_they_are() {
    let reported = Arc::new(Mutex::new(Vec::new()));
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
        })
        .with_errors({
            let reported = Arc::clone(&reported);
            move |errors, _| {
                errors.report_all(move |error| reported.lock().unwrap().push(error.to_string()));
            }
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/plain", || async { Err::<&str, _>(laravel::Error::msg("Plain failure")) });
            });
        })
        .create();

    app.get("/plain").await.assert_status(500);

    assert_eq!(*reported.lock().unwrap(), ["Plain failure"]);
}
