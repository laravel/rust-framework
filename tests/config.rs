//! Reading the application's configuration from the environment.

use laravel::config::Env;
use laravel::foundation::{ApplicationBuilder, StartupError};
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::{Application, Config};

struct Billing {
    currency: String,
}

fn billing(env: Env) -> ApplicationBuilder {
    Application::configure().with_env(env).with_config(|config, env| {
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
fn timezones_are_checked_when_the_application_starts() {
    let config = |timezone: &str| Config::from_env(&Env::from_iter([("APP_TIMEZONE", timezone)]));

    assert_eq!(Config::default().app.timezone.name(), "UTC");
    assert_eq!(config("America/Chicago").app.timezone.name(), "America/Chicago");

    let error = billing(Env::from_iter([("APP_TIMEZONE", "Mars/Olympus_Mons")]))
        .try_create()
        .expect_err("an unknown timezone should stop the application");
    assert!(
        error
            .to_string()
            .contains("`APP_TIMEZONE` is set to `Mars/Olympus_Mons`"),
        "{error}"
    );
}
