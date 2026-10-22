//! Reading the application's configuration from the environment.

use laravel::Application;
use laravel::config::Config;
use laravel::config::Env;
use laravel::crypt::{Cipher, Encrypter};
use laravel::foundation::{ApplicationBuilder, StartupError};
use laravel::http::Request;
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;

struct Billing {
    currency: String,
}

fn billing(env: Env) -> ApplicationBuilder {
    Application::configure().replace_env(env).with_config(|config, env| {
        config.set(Billing {
            currency: env.get("BILLING_CURRENCY").unwrap_or_else(|| "usd".to_owned()),
        });
    })
}

fn billing_app(env: Env) -> Application {
    billing(env).create()
}

#[test]
fn sections_are_read_from_the_given_environment() {
    let app = billing_app(Env::from_iter([
        ("APP_NAME", "Billing"),
        ("APP_URL", "https://example.com/"),
    ]));

    assert_eq!(app.config().app.name, "Billing");
    assert_eq!(app.config().app.url, "https://example.com");
}

#[test]
fn a_given_environment_replaces_the_process_environment() {
    assert_eq!(billing_app(Env::default()).config().app.name, "Laravel");
}

#[tokio::test]
async fn testing_applications_read_a_fixed_environment_with_their_own_key() {
    let configure = || {
        Application::configure()
            .for_testing("/srv/bookings")
            .with_routing(|routing, _| {
                routing.web(|route: &mut Router| {
                    route.get("/remember", |request: Request| async move {
                        request.session()?.put("name", "Taylor");
                        Ok::<_, laravel::Error>(())
                    });
                });
            })
    };
    let app = configure().create();
    let other = configure().create();

    assert!(app.config().app.debug);
    assert_eq!(app.config().app.base_path, std::path::Path::new("/srv/bookings"));
    assert_eq!(app.config().hashing.rounds, 4);
    assert_ne!(app.config().app.key, other.config().app.key);
    app.get("/remember").await.assert_ok();
}

#[test]
fn extra_variables_replace_the_environment_in_any_order() {
    let app = Application::configure()
        .with_envs([("APP_NAME", "Bookings"), ("BCRYPT_ROUNDS", "10")])
        .for_testing(".")
        .with_env("APP_DEBUG", "false")
        .create();

    assert_eq!(app.config().app.name, "Bookings");
    assert_eq!(app.config().hashing.rounds, 10);
    assert!(!app.config().app.debug);

    let error = Application::configure()
        .for_testing(".")
        .with_env("APP_DEBUG", "maybe")
        .try_create()
        .expect_err("an invalid variable stops the application");
    assert!(matches!(error, StartupError::Env(_)));
}

#[test]
fn config_files_read_the_environment() {
    let app = billing_app(Env::from_iter([("BILLING_CURRENCY", "eur")]));

    assert_eq!(app.config().section::<Billing>().currency, "eur");
}

#[tokio::test]
async fn the_configuration_is_read_from_anywhere_in_the_application() {
    fn currency() -> String {
        laravel::config().section::<Billing>().currency.clone()
    }

    let app = billing(Env::from_iter([("APP_NAME", "Billing"), ("BILLING_CURRENCY", "eur")]))
        .with_routing(|routing, _: &Config| {
            routing.routes(|route: &mut Router| {
                route.get("/", || async {
                    format!("{} in {}", laravel::config().app.name, currency())
                });
            });
        })
        .create();

    app.get("/").await.assert_see("Billing in eur");
    assert_eq!(app.scope(async { currency() }).await, "eur");
}

#[test]
#[should_panic(expected = "`laravel::config()` can only be used inside the application")]
fn the_configuration_isnt_there_outside_the_application() {
    let _ = laravel::config();
}

#[test]
fn invalid_variables_stop_the_application_listing_every_one() {
    let error = billing(Env::from_iter([
        ("APP_DEBUG", "maybe"),
        ("SESSION_LIFETIME", "forever"),
    ]))
    .try_create()
    .expect_err("creating the application should fail");

    assert!(matches!(error, StartupError::Env(_)), "{error:?}");

    let message = error.to_string();
    assert!(message.starts_with("The environment is invalid:"), "{message}");
    assert!(message.contains("`APP_DEBUG` is set to `maybe`"), "{message}");
    assert!(message.contains("`SESSION_LIFETIME` is set to `forever`"), "{message}");
}

#[test]
fn missing_required_variables_stop_the_application_with_the_invalid_ones() {
    let error = Application::configure()
        .replace_env(Env::from_iter([("APP_DEBUG", "maybe")]))
        .with_config(|config, env| {
            config.set(Billing {
                currency: env.require("BILLING_CURRENCY"),
            });
        })
        .try_create()
        .expect_err("creating the application should fail");

    let message = error.to_string();
    assert!(message.contains("`APP_DEBUG` is set to `maybe`"), "{message}");
    assert!(
        message.contains("`BILLING_CURRENCY` is required, but isn't set"),
        "{message}"
    );
}

#[tokio::test]
async fn quotes_a_container_passes_along_are_removed() {
    let key = Encrypter::generate_key(Cipher::Aes256Cbc);
    let app = Application::configure()
        .replace_env(Env::from_iter([
            ("APP_NAME", "\"My App\"".to_owned()),
            ("APP_URL", "\"https://example.com\"".to_owned()),
            ("APP_KEY", format!("\"{key}\"")),
        ]))
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/remember", |request: Request| async move {
                    request.session()?.put("name", "Taylor");
                    Ok::<_, laravel::Error>(())
                });
            });
        })
        .create();

    assert_eq!(app.config().app.name, "My App");
    assert_eq!(app.config().app.url, "https://example.com");
    assert!(app.encrypter().is_ok());

    let response = app.get("/remember").await;
    response.assert_ok();
    let session = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|cookie| cookie.to_str().ok())
        .find(|cookie| cookie.starts_with("my_app_session="))
        .expect("the session cookie is set");
    assert!(session.contains("; Secure"), "{session}");
}

#[test]
fn invalid_keys_dont_stop_the_application() {
    let app = billing(Env::from_iter([("APP_KEY", "base64:not-a-key")]))
        .try_create()
        .expect("key:generate can repair the key");

    assert!(app.encrypter().is_err());
}

#[test]
fn obsolete_timezone_settings_do_not_affect_startup() {
    billing(Env::from_iter([("APP_TIMEZONE", "Mars/Olympus_Mons")]))
        .try_create()
        .expect("APP_TIMEZONE is no longer a configuration option");
}
